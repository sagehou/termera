// SPDX-License-Identifier: GPL-3.0-only

use std::sync::{Arc, Mutex};

use russh_sftp::{
    protocol::{
        Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Packet, SftpHandle, SftpString,
        Status, StatusCode, Version,
    },
    server::Handler,
};

use super::{SFTP_FILE_SIZE, sftp_file_range};

pub(super) type Published = Arc<Mutex<Option<Vec<u8>>>>;

#[derive(Default)]
pub(super) struct Directory {
    sent: bool,
    published: Option<Published>,
    stage: Option<(SftpString, Vec<u8>)>,
}

impl Directory {
    pub(super) fn writable(files: Published) -> Self {
        Self {
            published: Some(files),
            ..Self::default()
        }
    }
}

fn sample_attrs() -> FileAttributes {
    FileAttributes {
        permissions: Some(0o100600),
        size: Some(SFTP_FILE_SIZE as u64),
        ..Default::default()
    }
}

impl Handler for Directory {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn init(
        &mut self,
        _: u32,
        _: std::collections::HashMap<String, String>,
    ) -> Result<Version, Self::Error> {
        let mut version = Version::new();
        if self.published.is_some() {
            version
                .extensions
                .insert("hardlink@openssh.com".into(), "1".into());
        }
        Ok(version)
    }

    async fn lstat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
        if path == "./uploaded"
            && let Some(files) = &self.published
            && files.lock().unwrap().is_some()
        {
            return Ok(Attrs {
                id,
                attrs: sample_attrs(),
            });
        }
        Err(StatusCode::NoSuchFile)
    }

    async fn opendir(&mut self, id: u32, path: SftpString) -> Result<Handle, Self::Error> {
        if path != "." {
            return Err(StatusCode::NoSuchFile);
        }
        Ok(Handle {
            id,
            handle: SftpHandle::from(b"directory"),
        })
    }

    async fn readdir(&mut self, id: u32, _: SftpHandle) -> Result<Name, Self::Error> {
        if self.sent {
            return Err(StatusCode::Eof);
        }
        self.sent = true;
        let mut files = vec![File::dummy("."), File::dummy("..")];
        files.extend((0..150).map(|index| File {
            filename: format!("entry-{index}").into(),
            longname: String::new(),
            attrs: sample_attrs(),
        }));
        Ok(Name { id, files })
    }

    async fn stat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
        if path != "./entry-0" {
            return Err(StatusCode::NoSuchFile);
        }
        Ok(Attrs {
            id,
            attrs: sample_attrs(),
        })
    }

    async fn fstat(&mut self, id: u32, _: SftpHandle) -> Result<Attrs, Self::Error> {
        Ok(Attrs {
            id,
            attrs: sample_attrs(),
        })
    }

    async fn open(
        &mut self,
        id: u32,
        filename: SftpString,
        flags: OpenFlags,
        _: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        if self.published.is_some()
            && filename.as_bytes().starts_with(b"./.termera-upload-")
            && flags.contains(OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE)
        {
            self.stage = Some((filename, Vec::new()));
            return Ok(Handle {
                id,
                handle: SftpHandle::from(b"upload"),
            });
        }
        if filename != "./entry-0" || flags.bits() != OpenFlags::READ.bits() {
            return Err(StatusCode::PermissionDenied);
        }
        Ok(Handle {
            id,
            handle: SftpHandle::from(b"file"),
        })
    }

    async fn read(
        &mut self,
        id: u32,
        _: SftpHandle,
        offset: u64,
        len: u32,
    ) -> Result<Data, Self::Error> {
        let index = usize::try_from(offset).map_err(|_| StatusCode::Eof)?;
        let data = sftp_file_range(index, len as usize);
        if data.is_empty() {
            return Err(StatusCode::Eof);
        }
        Ok(Data { id, data })
    }

    async fn write(
        &mut self,
        id: u32,
        _: SftpHandle,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, Self::Error> {
        let (_, bytes) = self.stage.as_mut().ok_or(StatusCode::Failure)?;
        if offset != bytes.len() as u64 || bytes.len() + data.len() > SFTP_FILE_SIZE {
            return Err(StatusCode::Failure);
        }
        bytes.extend(data);
        Ok(success(id))
    }

    async fn extended(
        &mut self,
        id: u32,
        request: String,
        data: Vec<u8>,
    ) -> Result<Packet, Self::Error> {
        let (stage, bytes) = self.stage.as_ref().ok_or(StatusCode::Failure)?;
        let mut expected = Vec::new();
        for path in [stage.as_bytes(), b"./uploaded"] {
            expected.extend((path.len() as u32).to_be_bytes());
            expected.extend(path);
        }
        if request != "hardlink@openssh.com" || data != expected {
            return Err(StatusCode::OpUnsupported);
        }
        let files = self
            .published
            .as_ref()
            .ok_or(StatusCode::PermissionDenied)?;
        let mut destination = files.lock().unwrap();
        if destination.is_some() {
            return Err(StatusCode::Failure);
        }
        *destination = Some(bytes.clone());
        Ok(Packet::Status(success(id)))
    }

    async fn remove(&mut self, id: u32, path: SftpString) -> Result<Status, Self::Error> {
        if self.stage.as_ref().is_some_and(|(name, _)| *name == path) {
            self.stage = None;
            return Ok(success(id));
        }
        Err(StatusCode::NoSuchFile)
    }

    async fn close(&mut self, id: u32, _: SftpHandle) -> Result<Status, Self::Error> {
        Ok(success(id))
    }
}

fn success(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: String::new(),
        language_tag: String::new(),
    }
}
