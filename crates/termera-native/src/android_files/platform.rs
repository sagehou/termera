// SPDX-License-Identifier: GPL-3.0-only

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicI64, Ordering},
    },
    time::Duration,
};

use jni::{
    Env, EnvUnowned, JavaVM, Outcome,
    errors::Result as JniResult,
    jni_sig, jni_str,
    objects::{JByteArray, JClass, JObject, JObjectArray, JString, JValue},
    refs::Global,
    sys::jobject,
};
use slint::android::AndroidApp;
use tokio::sync::{Semaphore, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::domain::Error;

use super::model::{MAX_PREVIEW, PAGE_ROWS, Page};

const PROVIDER_TIMEOUT: Duration = Duration::from_secs(15);
static NEXT_REQUEST: AtomicI64 = AtomicI64::new(1);
static PICK: Mutex<Option<PendingPick>> = Mutex::new(None);
struct JavaObject(Global<JObject<'static>>);

struct ProviderJob<T> {
    task: JoinHandle<Result<T, Error>>,
    cancel: Arc<JavaObject>,
}

// An outer request deadline can drop finish_job while Java is still in a
// provider call. Signal it on that exit path too. The worker keeps its slot.
struct PendingSignal(Option<Arc<JavaObject>>);

impl Drop for PendingSignal {
    fn drop(&mut self) {
        if let Some(cancel) = self.0.take() {
            tokio::task::spawn_blocking(move || {
                let _ = attach(|env| {
                    env.call_method(&cancel.0, jni_str!("cancel"), jni_sig!("()V"), &[])?
                        .v()
                });
            });
        }
    }
}

struct PendingPick {
    request: i64,
    complete: oneshot::Sender<Result<String, Error>>,
}

struct PickGuard(i64);

impl Drop for PickGuard {
    fn drop(&mut self) {
        if let Ok(mut pending) = PICK.lock()
            && pending.as_ref().is_some_and(|pick| pick.request == self.0)
        {
            *pending = None;
        }
    }
}

#[unsafe(no_mangle)]
extern "system" fn Java_org_termera_app_TermeraActivity_nativeFolderPicked(
    mut env: EnvUnowned<'_>,
    _class: JClass<'_>,
    request: i64,
    uri: JString<'_>,
    status: i32,
) {
    let complete = {
        let Ok(mut pending) = PICK.lock() else {
            return;
        };
        if pending.as_ref().is_none_or(|pick| pick.request != request) {
            return;
        }
        pending.take().expect("matching pending request").complete
    };
    let result = match status {
        0 => match env.with_env(|env| uri.try_to_string(env)).into_outcome() {
            Outcome::Ok(uri) if uri.starts_with("content://") && uri.len() <= 16 * 1024 => Ok(uri),
            _ => Err(Error::InvalidInput),
        },
        1 => Err(Error::Cancelled),
        3 => Err(Error::PermissionDenied),
        _ => Err(Error::Unavailable),
    };
    let _ = complete.send(result);
}

pub(super) struct Platform {
    activity: Arc<JavaObject>,
    slots: Arc<Semaphore>,
    shutdown: CancellationToken,
}

impl Platform {
    pub(super) fn new(app: &AndroidApp) -> Result<Self, Error> {
        let activity = attach(|env| {
            let raw: jobject = app.activity_as_ptr().cast();
            // SAFETY: AndroidApp keeps this global reference alive through the copy.
            let activity = unsafe { env.as_cast_raw::<Global<JObject>>(&raw)? };
            env.new_global_ref(activity).map(JavaObject)
        })?;
        Ok(Self {
            activity: Arc::new(activity),
            slots: Arc::new(Semaphore::new(2)),
            shutdown: CancellationToken::new(),
        })
    }

    pub(super) fn shutdown(&self) {
        self.shutdown.cancel();
    }

    pub(super) async fn pick(&self, initial_uri: Option<&str>) -> Result<String, Error> {
        let request = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
        let (complete, result) = oneshot::channel();
        let _guard = {
            let mut pending = PICK.lock().map_err(|_| Error::Internal)?;
            if pending.is_some() {
                return Err(Error::ResourceExhausted);
            }
            *pending = Some(PendingPick { request, complete });
            PickGuard(request)
        };
        attach(|env| {
            let initial = initial_uri
                .map(|uri| env.new_string(uri))
                .transpose()?
                .unwrap_or_default();
            env.call_method(
                &self.activity.0,
                jni_str!("pickFolder"),
                jni_sig!("(JLjava/lang/String;)V"),
                &[JValue::Long(request), JValue::Object(initial.as_ref())],
            )?
            .v()
        })?;
        self.shutdown
            .run_until_cancelled(result)
            .await
            .ok_or(Error::Cancelled)?
            .map_err(|_| Error::Cancelled)?
    }

    pub(super) async fn page(
        &self,
        tree: String,
        parent: Option<String>,
        offset: i32,
    ) -> Result<Page, Error> {
        let job = self.start_job(move |env, activity, cancel| {
                let tree = env.new_string(tree)?;
                let parent = parent
                    .map(|parent| env.new_string(parent))
                    .transpose()?
                    .unwrap_or_default();
                let array = env
                    .call_method(
                        &activity.0,
                        jni_str!("readFolderPage"),
                        jni_sig!("(Ljava/lang/String;Ljava/lang/String;ILandroid/os/CancellationSignal;)[Ljava/lang/String;"),
                        &[
                            JValue::Object(tree.as_ref()),
                            JValue::Object(parent.as_ref()),
                            JValue::Int(offset),
                            JValue::Object(cancel.0.as_ref()),
                        ],
                    )?
                    .l()?;
                let array = JObjectArray::<JString>::cast_local(env, array)?;
                let length = array.len(env)?;
                if length == 0 || length > 1 + PAGE_ROWS * 4 {
                    return Ok(Vec::new());
                }
                (0..length)
                    .map(|index| {
                        env.with_local_frame(4, |env| {
                            array.get_element(env, index)?.try_to_string(env)
                        })
                    })
                    .collect()
            })?;
        let fields = self.finish_job(job, &self.shutdown).await?;
        Page::decode(offset, &fields)
    }

    pub(super) async fn preview(&self, tree: String, document: String) -> Result<Vec<u8>, Error> {
        self.read_document(tree, document, MAX_PREVIEW, &self.shutdown)
            .await
    }

    pub(super) async fn read_document(
        &self,
        tree: String,
        document: String,
        limit: usize,
        stop: &CancellationToken,
    ) -> Result<Vec<u8>, Error> {
        let job = self.start_job(move |env, activity, cancel| {
            let tree = env.new_string(tree)?;
            let document = env.new_string(document)?;
            let bytes = env
                .call_method(
                    &activity.0,
                    jni_str!("readDocument"),
                    jni_sig!(
                        "(Ljava/lang/String;Ljava/lang/String;ILandroid/os/CancellationSignal;)[B"
                    ),
                    &[
                        JValue::Object(tree.as_ref()),
                        JValue::Object(document.as_ref()),
                        JValue::Int((limit + 1) as i32),
                        JValue::Object(cancel.0.as_ref()),
                    ],
                )?
                .l()?;
            let array = JByteArray::cast_local(env, bytes)?;
            if array.len(env)? > limit + 1 {
                return Ok(vec![0; limit + 1]);
            }
            env.convert_byte_array(&array)
        })?;
        self.finish_job(job, stop).await
    }

    pub(super) async fn save_download(
        &self,
        tree: String,
        parent: Option<String>,
        name: String,
        data: Vec<u8>,
        stop: &CancellationToken,
    ) -> Result<(), Error> {
        let job = self.start_job(move |env, activity, cancel| {
            let tree = env.new_string(tree)?;
            let parent = parent
                .map(|id| env.new_string(id))
                .transpose()?
                .unwrap_or_default();
            let name = env.new_string(name)?;
            let bytes = env.byte_array_from_slice(&data)?;
            env.call_method(
                &activity.0,
                jni_str!("saveDownload"),
                jni_sig!("(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;[BLandroid/os/CancellationSignal;)V"),
                &[
                    JValue::Object(tree.as_ref()),
                    JValue::Object(parent.as_ref()),
                    JValue::Object(name.as_ref()),
                    JValue::Object(bytes.as_ref()),
                    JValue::Object(cancel.0.as_ref()),
                ],
            )?.v()
        })?;
        self.finish_job(job, stop).await
    }

    fn start_job<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Env<'_>, &JavaObject, &JavaObject) -> JniResult<T> + Send + 'static,
    ) -> Result<ProviderJob<T>, Error> {
        if self.shutdown.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let permit = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::ResourceExhausted)?;
        let cancel: Arc<JavaObject> = Arc::new(attach(|env| {
            let signal = env.new_object(
                jni_str!("android/os/CancellationSignal"),
                jni_sig!("()V"),
                &[],
            )?;
            env.new_global_ref(signal).map(JavaObject)
        })?);
        let activity = self.activity.clone();
        let signal = cancel.clone();
        let task = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            attach(|env| work(env, &activity, &signal))
        });
        Ok(ProviderJob { task, cancel })
    }

    async fn finish_job<T>(
        &self,
        ProviderJob { task, cancel }: ProviderJob<T>,
        stop: &CancellationToken,
    ) -> Result<T, Error> {
        let mut signal = PendingSignal(Some(cancel));
        tokio::select! {
            biased;
            result = task => {
                signal.0 = None;
                result.map_err(|_| Error::Internal)?
            }
            _ = self.shutdown.cancelled() => Err(Error::Cancelled),
            _ = stop.cancelled() => Err(Error::Cancelled),
            _ = tokio::time::sleep(PROVIDER_TIMEOUT) => Err(Error::DeadlineExceeded),
        }
    }
}

#[cfg(feature = "android-files-smoke")]
impl Platform {
    #[cfg(feature = "terminal")]
    pub(super) fn smoke_pin(&self, name: &str) -> Option<String> {
        attach(|env| {
            let intent = env
                .call_method(
                    &self.activity.0,
                    jni_str!("getIntent"),
                    jni_sig!("()Landroid/content/Intent;"),
                    &[],
                )?
                .l()?;
            let extra = env.new_string(name)?;
            let pin = env
                .call_method(
                    intent,
                    jni_str!("getStringExtra"),
                    jni_sig!("(Ljava/lang/String;)Ljava/lang/String;"),
                    &[JValue::Object(extra.as_ref())],
                )?
                .l()?;
            JString::cast_local(env, pin)?.try_to_string(env)
        })
        .ok()
    }

    pub(super) fn smoke_requested(&self) -> bool {
        attach(|env| {
            let intent = env
                .call_method(
                    &self.activity.0,
                    jni_str!("getIntent"),
                    jni_sig!("()Landroid/content/Intent;"),
                    &[],
                )?
                .l()?;
            let extra = env.new_string("org.termera.app.files_smoke")?;
            env.call_method(
                intent,
                jni_str!("getBooleanExtra"),
                jni_sig!("(Ljava/lang/String;Z)Z"),
                &[JValue::Object(extra.as_ref()), JValue::Bool(false)],
            )?
            .z()
        })
        .unwrap_or(false)
    }
}

#[cfg(feature = "android-files-smoke")]
pub(super) fn smoke_log(message: &str) {
    let _ = attach(|env| {
        let tag = env.new_string("TermeraFilesSmoke")?;
        let message = env.new_string(message)?;
        env.call_static_method(
            jni_str!("android/util/Log"),
            jni_str!("i"),
            jni_sig!("(Ljava/lang/String;Ljava/lang/String;)I"),
            &[
                JValue::Object(tag.as_ref()),
                JValue::Object(message.as_ref()),
            ],
        )
        .map(|_| ())
    });
}

fn attach<T>(work: impl FnOnce(&mut Env<'_>) -> JniResult<T>) -> Result<T, Error> {
    JavaVM::singleton()
        .and_then(|vm| {
            vm.attach_current_thread(|env| {
                Ok::<_, jni::errors::Error>(work(env).map_err(|_| exception(env)))
            })
        })
        .unwrap_or(Err(Error::Unavailable))
}

fn exception(env: &mut Env<'_>) -> Error {
    let Some(exception) = env.exception_occurred() else {
        return Error::Unavailable;
    };
    env.exception_clear();
    for (class, error) in [
        (
            jni_str!("java/lang/SecurityException"),
            Error::PermissionDenied,
        ),
        (jni_str!("java/io/FileNotFoundException"), Error::NotFound),
        (
            jni_str!("android/os/OperationCanceledException"),
            Error::Cancelled,
        ),
    ] {
        if env.is_instance_of(&exception, class).unwrap_or(false) {
            return error;
        }
    }
    Error::Unavailable
}
