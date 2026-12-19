// SPDX-License-Identifier: GPL-3.0-only

//! Text-only desktop AI. The binding is UI identity, never provider context.
//! Neither this adapter nor a reply has access to the terminal input channel.
use std::{collections::BTreeMap, rc::Rc, sync::Arc, time::Duration};

use super::{
    AiLine, AiTab, Capability, ConnectionTarget, Error, Gui, Owner, SessionId, SessionState, Shell,
    ShellWindow, WINDOW_WORKSPACE, model,
};
use slint::ComponentHandle;
use termera_ai::{
    CallScope, Cancellation, ContextItem, ContextPolicy, Conversation, ConversationId,
    MAX_MESSAGE_CHARS, Role, SecretText, UNTRUSTED_END, UNTRUSTED_NOTICE, contains_secret,
    provider::{ChatEvent, FinishReason, HttpTransport, Provider, ProviderKind, ProviderProfile},
};

#[path = "ai_gateway.rs"]
mod gateway;

const MAX_EXCERPT: usize = 2048;

#[cfg(any(test, feature = "terminal"))]
fn recent_rows(screen: &str) -> String {
    let mut lines = screen.trim_end().lines().rev().take(6).collect::<Vec<_>>();
    lines.reverse();
    lines.join("\n")
}

const MAX_CHATS: usize = 12;
const MAX_MODELS: usize = 16;
const MAX_DRAFT_BYTES: usize = 4095;

fn editable(value: &str) -> bool {
    value.len() <= MAX_DRAFT_BYTES
        && value
            .chars()
            .all(|c| c == ' ' || c.is_ascii_graphic() || c.is_alphanumeric())
}

// Accept exactly one complete, labelled, single-line block. Keep the original
// text intact. Never strip control codes or reconstruct commands from prose.
fn suggestion(reply: &str) -> Option<(usize, &str)> {
    let mut fences = reply
        .lines()
        .enumerate()
        .filter(|(_, line)| line.trim_start().starts_with("```"));
    let (start, opening) = fences.next()?;
    if !matches!(
        opening,
        "```sh" | "```bash" | "```zsh" | "```shell" | "```powershell" | "```pwsh"
    ) || fences.next()? != (start + 2, "```")
        || fences.next().is_some()
    {
        return None;
    }
    let line = reply.lines().nth(start + 1)?;
    (!line.trim().is_empty() && editable(line) && !contains_secret(line)).then_some((start, line))
}

fn line_for_display(role: Role, body: &str) -> AiLine {
    let mut line = AiLine {
        body: body.into(),
        user: role == Role::User,
        ..Default::default()
    };
    if role == Role::Assistant
        && let Some((start, command)) = suggestion(body)
    {
        // The validator has already established exactly three fenced lines.
        line.before = body
            .lines()
            .take(start)
            .collect::<Vec<_>>()
            .join("\n")
            .into();
        line.command = command.into();
        line.after = body
            .lines()
            .skip(start + 3)
            .collect::<Vec<_>>()
            .join("\n")
            .into();
    }
    line
}

fn profiles(endpoint: &str, names: &str) -> Vec<ProviderProfile> {
    // Accept a numeric loopback origin only. No credentials, redirects or DNS.
    let Some(authority) = endpoint
        .strip_prefix("http://")
        .and_then(|url| url.split('/').next())
    else {
        return vec![];
    };
    if !matches!(
        authority
            .split_once(':')
            .map_or(authority, |(host, _)| host),
        "127.0.0.1"
    ) {
        return vec![];
    }
    model_profiles(ProviderKind::OpenAiCompatible, endpoint, names)
}

fn model_profiles(kind: ProviderKind, endpoint: &str, names: &str) -> Vec<ProviderProfile> {
    if names.len() > 4096 || contains_secret(names) || contains_secret(endpoint) {
        return Vec::new();
    }
    let mut result = Vec::<ProviderProfile>::new();
    for model in names.split(',').map(str::trim) {
        if result.len() >= MAX_MODELS || result.iter().any(|p| p.model() == model) {
            return Vec::new();
        }
        let Ok(profile) = ProviderProfile::new(kind, endpoint, model) else {
            return Vec::new();
        };
        result.push(profile);
    }
    result
}

fn sensitive(text: &str, access: Option<&SecretText>) -> bool {
    contains_secret(text) || access.is_some_and(|key| text.contains(key.expose()))
}

struct Pending {
    sequence: u64,
    cancel: Cancellation,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

struct Chat {
    session: SessionId,
    label: String,
    conversation: Conversation,
    draft: String,
    excerpt: Option<String>,
    model: usize,
    pending: Option<Pending>,
    notice: Option<&'static str>,
}

impl Chat {
    fn new(owner: Owner, session: SessionId, label: String) -> Self {
        Self {
            session,
            label,
            conversation: Conversation::new(owner),
            draft: String::new(),
            excerpt: None,
            model: 0,
            pending: None,
            notice: None,
        }
    }

    fn rebind_token(&self, target: SessionId) -> Option<String> {
        (target != self.session && self.pending.is_none())
            .then(|| format!("{}:{target}", self.conversation.id()))
    }

    fn rebind(&mut self, target: SessionId, label: String, token: &str) {
        if self.rebind_token(target).as_deref() == Some(token) {
            *self = Self::new(self.conversation.owner(), target, label);
        }
    }

    fn title(&self, fallback: &str) -> String {
        self.conversation.messages().first().map_or_else(
            || fallback.to_owned(),
            |first| {
                first
                    .text()
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .take(18)
                    .collect()
            },
        )
    }

    // A selection lives only in the outgoing copy. The committed conversation
    // retains the question and answer, never the attachment for a later turn.
    fn with_excerpt(
        &self,
        current: Option<SessionId>,
        reviewed: Option<&str>,
        access: Option<&SecretText>,
    ) -> Result<Option<Conversation>, &'static str> {
        if reviewed != self.excerpt.as_deref() {
            return Err("native-ai-review");
        }
        let Some(text) = reviewed else {
            return Ok(None);
        };
        if current != Some(self.session) || text.trim().is_empty() {
            return Err("native-ai-review");
        }
        if text.chars().count() > MAX_EXCERPT {
            return Err("shell-resource-limit");
        }
        if sensitive(text, access)
            || text.contains(UNTRUSTED_END)
            || text.contains(UNTRUSTED_NOTICE)
            || termera_ai::bounded_text(text, MAX_EXCERPT) != text
        {
            return Err("native-ai-sensitive");
        }
        let mut request = self.conversation.clone();
        let item = ContextItem::terminal_selection("SSH", text).map_err(|_| "native-ai-review")?;
        request
            .attach(item, ContextPolicy::new())
            .map_err(|_| "shell-resource-limit")?;
        request
            .push_user(self.draft.trim())
            .map_err(|_| "shell-resource-limit")?;
        Ok(Some(request))
    }

    fn request(&self, access: Option<&SecretText>) -> Result<Conversation, &'static str> {
        let body = self.draft.trim();
        if sensitive(body, access) {
            return Err("native-ai-sensitive");
        }
        if body.chars().count() > MAX_MESSAGE_CHARS {
            return Err("shell-resource-limit");
        }
        let mut copy = self.conversation.clone();
        copy.push_user(body).map_err(|_| "shell-resource-limit")?;
        Ok(copy)
    }
}

pub(super) struct Workbench {
    runtime: tokio::runtime::Handle,
    profiles: Vec<ProviderProfile>,
    access: Option<Arc<SecretText>>,
    vault_busy: bool,
    chats: Vec<Chat>,
    commands: BTreeMap<SessionId, String>,
    selected: usize,
    serial: u64,
}

impl Workbench {
    pub(super) fn new(runtime: tokio::runtime::Handle) -> Self {
        let profiles = profiles(
            &std::env::var("TERMERA_AI_ENDPOINT").unwrap_or_default(),
            &std::env::var("TERMERA_AI_MODELS").unwrap_or_default(),
        );
        Self {
            runtime,
            profiles,
            access: None,
            vault_busy: false,
            chats: Vec::new(),
            commands: BTreeMap::new(),
            selected: 0,
            serial: 0,
        }
    }

    #[cfg(feature = "terminal")]
    pub(super) fn disconnected(&mut self, session: SessionId) {
        self.commands.remove(&session);
        for chat in self.chats.iter_mut().filter(|chat| chat.session == session) {
            chat.excerpt = None;
            chat.pending = None;
        }
    }

    fn stage(&mut self, current: SessionId, index: usize, body: &str) {
        let Some(chat) = self.chats.get(self.selected) else {
            return;
        };
        if chat.session != current || chat.pending.is_some() || self.commands.contains_key(&current)
        {
            return;
        }
        if let Some(message) = chat.conversation.messages().get(index)
            && message.role() == Role::Assistant
            && message.text() == body
            && let Some((_, text)) = suggestion(message.text())
        {
            self.commands.insert(current, text.to_owned());
        }
    }

    fn locked(&self) -> bool {
        self.vault_busy
            || self.chats.iter().any(|chat| {
                chat.pending.is_some()
                    || chat.excerpt.is_some()
                    || !chat.draft.is_empty()
                    || !chat.conversation.messages().is_empty()
            })
    }

    fn configure(&mut self, endpoint: &str, names: &str) -> bool {
        if self.locked() {
            return false;
        }
        let next = profiles(endpoint.trim(), names);
        if next.is_empty() {
            return false;
        }
        self.replace(next, None);
        true
    }

    fn replace(&mut self, next: Vec<ProviderProfile>, access: Option<Arc<SecretText>>) {
        self.profiles = next;
        self.access = access;
        for chat in &mut self.chats {
            chat.model = 0;
            chat.notice = None;
        }
    }

    fn show_gateway(&self, window: &ShellWindow) {
        window.set_gateway_mode(
            match (
                self.access.is_some(),
                self.profiles.first().map(ProviderProfile::kind),
            ) {
                (true, Some(ProviderKind::OpenAiCompatible)) => 1,
                (true, Some(ProviderKind::AnthropicCompatible)) => 2,
                _ => 0,
            },
        );
        window.set_ai_endpoint(
            self.profiles
                .first()
                .map(gateway::base_url)
                .unwrap_or_default()
                .into(),
        );
        window.set_ai_model_names(
            self.profiles
                .iter()
                .map(ProviderProfile::model)
                .collect::<Vec<_>>()
                .join(", ")
                .into(),
        );
        window.set_gateway_revision(window.get_gateway_revision().wrapping_add(1));
    }

    fn insert(&mut self, chat: Chat) {
        if self.chats.len() < MAX_CHATS {
            self.selected = self.chats.len();
            self.chats.push(chat);
        }
    }

    fn finish(&mut self, id: ConversationId, serial: u64, result: Result<Conversation, Error>) {
        let Some(chat) = self.chats.iter_mut().find(|chat| {
            chat.conversation.id() == id
                && chat
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.sequence == serial)
        }) else {
            return;
        };
        chat.pending = None;
        match result {
            Ok(conversation) => {
                chat.conversation = conversation;
                chat.draft.clear();
                chat.notice = None;
            }
            Err(Error::ResourceExhausted) => chat.notice = Some("shell-resource-limit"),
            Err(_) => chat.notice = Some("web-ai-failed"),
        }
    }
}

async fn answer(
    mut conversation: Conversation,
    outgoing: Option<Conversation>,
    profile: ProviderProfile,
    scope: CallScope,
    access: Option<Arc<SecretText>>,
) -> Result<Conversation, Error> {
    let credential = gateway::credential(&profile, access.as_deref())?;
    let provider = Provider::new(profile, credential, Arc::new(HttpTransport::new()?));
    let mut response = provider
        .open(outgoing.as_ref().unwrap_or(&conversation), &[], &scope)
        .await?;
    drop(outgoing);
    let mut reply = String::new();
    let mut complete = false;
    let mut length = 0;
    while let Some(event) = response.next(&scope).await? {
        match event {
            ChatEvent::Text(part) => {
                length += part.chars().count();
                if length > MAX_MESSAGE_CHARS {
                    return Err(Error::ResourceExhausted);
                }
                reply.push_str(&part);
            }
            ChatEvent::Finish(FinishReason::Stop) => complete = true,
            ChatEvent::Finish(_) | ChatEvent::ToolCall(_) => return Err(Error::Unsupported),
            ChatEvent::Usage(_) => {}
        }
    }
    scope.check()?;
    if !complete || sensitive(&reply, access.as_deref()) {
        return Err(Error::Unavailable);
    }
    conversation.push_assistant(&reply, vec![])?;
    Ok(conversation)
}

fn live(shell: &Shell, id: SessionId) -> bool {
    shell.workspace.sessions().any(|(session, _)| {
        session.id == id
            && session.capability == Capability::Terminal
            && shell.profiles.iter().any(|item| {
                item.profile.id() == session.connection_id
                    && matches!(item.profile.target(), ConnectionTarget::Ssh { .. })
            })
            && {
                #[cfg(feature = "terminal")]
                {
                    shell
                        .terminals
                        .manager()
                        .snapshot(shell.owner, id)
                        .is_ok_and(|s| s.state == SessionState::Active)
                }
                #[cfg(not(feature = "terminal"))]
                {
                    session.state == SessionState::Active
                }
            }
    })
}

fn active(shell: &Shell, window: &ShellWindow) -> Option<SessionId> {
    if window.get_page() != WINDOW_WORKSPACE {
        return None;
    }
    let id = shell.workspace.pane_layout(true).first()?.pane.session;
    live(shell, id).then_some(id)
}

fn session_label(shell: &Shell, session: SessionId) -> String {
    let ordinal = shell.workspace.session_ordinal(session).unwrap_or(1);
    format!("{} #{ordinal}", shell.session_name(session))
}

fn create(shell: &mut Shell, window: &ShellWindow) {
    if let Some(session) = active(shell, window) {
        let label = session_label(shell, session);
        shell.ai.insert(Chat::new(shell.owner, session, label));
    }
}

pub(super) fn render(window: &ShellWindow, shell: &Shell) {
    let ai = &shell.ai;
    window.set_ai_config_locked(ai.locked());
    let current = active(shell, window);
    let command = current.and_then(|id| ai.commands.get(&id));
    window.set_command_draft_open(command.is_some());
    window.set_command_draft(command.map_or("", String::as_str).into());
    if !window.get_ai_dock_open() {
        return;
    }
    let selected = ai.chats.get(ai.selected);
    let candidate = current.and_then(|id| {
        selected?
            .rebind_token(id)
            .map(|token| (token, session_label(shell, id)))
    });
    if let Some((token, label)) = candidate {
        window.set_ai_rebind_token(token.into());
        window.set_ai_destination(label.into());
    } else {
        window.set_ai_rebind_token(Default::default());
        window.set_ai_destination(Default::default());
    }
    let fallback = shell.message("web-ai-new");
    window.set_ai_tabs(model(ai.chats.iter().enumerate().map(|(idx, chat)| {
        AiTab {
            title: chat.title(&fallback).into(),
            target: chat.label.as_str().into(),
            index: idx as i32,
        }
    })));
    window.set_ai_can_new(current.is_some() && ai.chats.len() < MAX_CHATS);
    window.set_ai_models(model(ai.profiles.iter().map(|p| p.model().into())));
    window.set_ai_active(selected.map_or(-1, |_| ai.selected as i32));
    window.set_ai_model(selected.map_or(-1, |chat| chat.model as i32));
    window.set_ai_target(selected.map_or("", |chat| chat.label.as_str()).into());
    window.set_ai_waiting(selected.is_some_and(|chat| chat.pending.is_some()));
    window.set_ai_draft(selected.map_or("", |chat| chat.draft.as_str()).into());
    let excerpt = selected.and_then(|chat| chat.excerpt.as_deref());
    window.set_ai_reviewing(excerpt.is_some());
    window.set_ai_excerpt(excerpt.unwrap_or_default().into());
    let messages = selected.map_or(&[][..], |chat| chat.conversation.messages());
    window.set_ai_lines(model(
        messages
            .iter()
            .map(|m| line_for_display(m.role(), m.text())),
    ));
    window.set_ai_reply(messages.last().map_or("", |m| m.text()).into());
    let connected = selected.is_some_and(|chat| live(shell, chat.session));
    window.set_ai_live(connected);
    window.set_ai_mismatch(connected && selected.is_some_and(|chat| Some(chat.session) != current));
    let status = match selected {
        None => Some("web-ai-empty"),
        Some(_) if !connected => Some("web-ai-unavailable"),
        Some(_) if ai.profiles.is_empty() => Some("native-ai-configure"),
        Some(chat) if chat.pending.is_some() => Some("web-ai-waiting"),
        Some(chat) => chat.notice,
    };
    window.set_ai_notice(status.map_or_else(Default::default, |key| shell.message(key)));
}

fn send(window: &ShellWindow, state: &Gui, reviewed: Option<&str>) {
    let mut shell = state.borrow_mut();
    let owner = shell.owner;
    let index = shell.ai.selected;
    let Some(chat) = shell.ai.chats.get(index) else {
        return;
    };
    if shell.ai.vault_busy
        || !window.get_ai_dock_open()
        || !window.get_desktop_tools()
        || !live(&shell, chat.session)
        || chat.pending.is_some()
        || chat.draft.trim().is_empty()
    {
        return;
    }
    let Some(profile) = shell.ai.profiles.get(chat.model).cloned() else {
        return;
    };
    let conversation = match chat.request(shell.ai.access.as_deref()) {
        Ok(turn) => turn,
        Err(key) => {
            shell.ai.chats[index].notice = Some(key);
            render(window, &shell);
            return;
        }
    };
    let outgoing =
        match chat.with_excerpt(active(&shell, window), reviewed, shell.ai.access.as_deref()) {
            Ok(request) => request,
            Err(key) => {
                shell.ai.chats[index].notice = Some(key);
                render(window, &shell);
                return;
            }
        };
    shell.ai.chats[index].excerpt = None;
    let id = conversation.id();
    let scope = CallScope::with_timeout(owner, Duration::from_secs(120));
    shell.ai.serial += 1;
    let serial = shell.ai.serial;
    shell.ai.chats[index].pending = Some(Pending {
        sequence: serial,
        cancel: scope.cancellation().clone(),
    });
    render(window, &shell);
    let task = shell.ai.runtime.spawn(answer(
        conversation,
        outgoing,
        profile,
        scope,
        shell.ai.access.clone(),
    ));
    let gui = Rc::downgrade(state);
    let weak = window.as_weak();
    if slint::spawn_local(async move {
        let answer = task.await.unwrap_or(Err(Error::Internal));
        if let (Some(state), Some(window)) = (gui.upgrade(), weak.upgrade()) {
            let mut shell = state.borrow_mut();
            shell.ai.finish(id, serial, answer);
            render(&window, &shell);
        }
    })
    .is_err()
    {
        shell.ai.finish(id, serial, Err(Error::Unavailable));
        render(window, &shell);
    }
}

pub(super) fn bind(window: &ShellWindow, state: &Gui) {
    window.set_ai_supported(cfg!(feature = "terminal"));
    macro_rules! action {
        ($name:ident, |$w:ident,$s:ident $(,$arg:ident)*| $body:block) => {{
            let weak = window.as_weak();
            let gui = state.clone();
            window.$name(move |$($arg),*| {
                let Some($w) = weak.upgrade() else {return};
                let mut guard = gui.borrow_mut();
                let $s = &mut *guard;
                $body
                render(&$w, $s);
            });
        }};
    }
    gateway::bind(window, state);
    state.borrow().ai.show_gateway(window);
    action!(on_ai_configure, |w, s, endpoint, names| {
        if !w.get_ai_supported() || !w.get_desktop_settings() || w.get_settings_section() != 4 {
            return;
        }
        let applied = s.ai.configure(endpoint.as_str(), names.as_str());
        if applied {
            s.ai.show_gateway(&w);
        }
        w.set_ai_config_status(if applied { 1 } else { -1 });
    });
    action!(on_ai_toggle, |w, s| {
        if !w.get_desktop_tools() || !w.get_ai_supported() {
            return;
        }
        w.set_files_dock_open(false);
        w.set_transfer_dock_open(false);
        w.set_ai_dock_open(!w.get_ai_dock_open());
        if w.get_ai_dock_open() {
            w.set_captured_pane(-1);
            if s.ai.chats.is_empty() {
                create(s, &w);
            }
        }
    });
    action!(on_ai_new, |w, s| {
        create(s, &w);
    });
    action!(on_ai_select, |w, s, index| {
        if let Some((index, _)) =
            s.ai.chats
                .iter()
                .enumerate()
                .find(|(i, _)| *i as i32 == index)
        {
            s.ai.selected = index;
        }
    });
    action!(on_ai_close, |w, s, index| {
        let index = index as usize;
        if index < s.ai.chats.len() {
            s.ai.chats.remove(index);
            if index <= s.ai.selected && (index < s.ai.selected || index == s.ai.chats.len()) {
                s.ai.selected = s.ai.selected.saturating_sub(1);
            }
        }
    });
    action!(on_ai_choose, |w, s, index| {
        if s.ai.profiles.get(index as usize).is_some()
            && let Some(chat) = s.ai.chats.get_mut(s.ai.selected)
            && chat.pending.is_none()
        {
            chat.model = index as usize;
        }
    });
    #[cfg(feature = "terminal")]
    action!(on_ai_capture, |w, s| {
        use slint::Model;
        let Some(id) = active(s, &w) else { return };
        if !w.get_desktop_tools()
            || !w.get_ai_dock_open()
            || w.get_commands_open()
            || s.ai.vault_busy
        {
            return;
        }
        let Some(chat) = s.ai.chats.get_mut(s.ai.selected) else {
            return;
        };
        if chat.session != id || chat.pending.is_some() || chat.excerpt.is_some() {
            return;
        }
        let Some(frame) = s.terminals.view(s.owner, id).row_data(0) else {
            return;
        };
        let text = recent_rows(&super::visible_text(&frame));
        if text.is_empty() {
            chat.notice = Some("native-ai-no-output");
        } else if text.chars().count() > MAX_EXCERPT {
            chat.notice = Some("shell-resource-limit");
        } else if sensitive(&text, s.ai.access.as_deref()) {
            chat.notice = Some("native-ai-sensitive");
        } else {
            chat.notice = None;
            chat.excerpt = Some(text);
        }
    });
    action!(on_ai_detach, |w, s| {
        if let Some(chat) = s.ai.chats.get_mut(s.ai.selected) {
            chat.excerpt = None;
            chat.notice = None;
        }
    });
    action!(on_ai_stage, |w, s, index, body| {
        if w.get_desktop_tools()
            && w.get_ai_dock_open()
            && !w.get_commands_open()
            && let Some(id) = active(s, &w)
        {
            s.ai.stage(id, index as usize, body.as_str());
        }
    });
    action!(on_command_discard, |w, s, pane| {
        if w.get_active_pane_id() == pane
            && let Some(id) = active(s, &w)
        {
            s.ai.commands.remove(&id);
        }
    });
    action!(on_command_copy, |w, s, pane| {
        if w.get_active_pane_id() == pane
            && !w.get_commands_open()
            && let Some(id) = active(s, &w)
            && let Some(value) = s.ai.commands.get(&id)
            && !value.trim().is_empty()
            && value == w.get_command_draft().as_str()
        {
            w.invoke_copy_text(value.as_str().into());
        }
    });
    let gui = state.clone();
    let weak = window.as_weak();
    window.on_command_edit(move |pane, text| {
        let Some(window) = weak.upgrade() else { return };
        let mut shell = gui.borrow_mut();
        if window.get_active_pane_id() == pane
            && let Some(id) = active(&shell, &window)
            && let Some(draft) = shell.ai.commands.get_mut(&id)
        {
            if editable(text.as_str()) {
                *draft = text.to_string();
            } else {
                window.set_command_draft(draft.as_str().into());
            }
        }
    });
    action!(on_ai_rebind, |w, s, token| {
        if !w.get_desktop_tools() || !w.get_ai_dock_open() || w.get_commands_open() {
            return;
        }
        if let Some(target) = active(s, &w) {
            let label = session_label(s, target);
            if let Some(chat) = s.ai.chats.get_mut(s.ai.selected) {
                chat.rebind(target, label, token.as_str());
            }
        }
    });
    action!(on_ai_jump, |w, s| {
        if let Some(chat) = s.ai.chats.get(s.ai.selected)
            && live(s, chat.session)
            && s.workspace.reattach(chat.session).is_ok()
        {
            w.set_page(WINDOW_WORKSPACE);
            s.render_workspace(&w);
        }
    });
    action!(on_ai_stop, |w, s| {
        if let Some(chat) = s.ai.chats.get_mut(s.ai.selected)
            && chat.pending.take().is_some()
        {
            chat.notice = Some("web-ai-stopped");
        }
    });
    let gui = state.clone();
    let weak = window.as_weak();
    window.on_ai_send(move || {
        if let Some(w) = weak.upgrade() {
            send(&w, &gui, None);
        }
    });
    let gui = state.clone();
    let weak = window.as_weak();
    window.on_ai_share(move |value| {
        if let Some(w) = weak.upgrade() {
            send(&w, &gui, Some(value.as_str()));
        }
    });
    let gui = state.clone();
    let weak = window.as_weak();
    window.on_ai_trim(move |value| {
        let Some(w) = weak.upgrade() else { return };
        let mut shell = gui.borrow_mut();
        let selected = shell.ai.selected;
        let current = active(&shell, &w);
        if let Some(chat) = shell.ai.chats.get_mut(selected)
            && current == Some(chat.session)
            && let Some(text) = chat.excerpt.as_mut()
        {
            if value.chars().count() <= MAX_EXCERPT {
                *text = value.to_string();
            } else {
                w.set_ai_excerpt(text.as_str().into());
            }
        } else {
            render(&w, &shell);
        }
    });
    let gui = state.clone();
    let weak = window.as_weak();
    window.on_ai_edit(move |value| {
        let Some(w) = weak.upgrade() else { return };
        let mut shell = gui.borrow_mut();
        if shell.ai.vault_busy {
            return;
        }
        let selected = shell.ai.selected;
        if let Some(chat) = shell.ai.chats.get_mut(selected)
            && chat.pending.is_none()
        {
            chat.draft = value.chars().take(MAX_MESSAGE_CHARS + 1).collect();
            if w.get_ai_draft().as_str() != chat.draft {
                w.set_ai_draft(chat.draft.as_str().into());
            }
            if chat.notice.take().is_some() {
                render(&w, &shell);
            }
        }
        w.set_ai_config_locked(shell.ai.locked());
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{TenantId, UserId};

    fn chat(instance: u128) -> Chat {
        let owner = Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(1).unwrap(),
        };
        Chat::new(
            owner,
            SessionId::new(instance).unwrap(),
            format!("same-host #{instance}"),
        )
    }

    #[cfg(feature = "terminal")]
    #[tokio::test]
    async fn disconnect_cancels_only_the_bound_turn_and_forgets_unsent_output() {
        let mut ai = Workbench::new(tokio::runtime::Handle::current());
        let mut first = chat(1);
        let id = first.session;
        let cancel = Cancellation::new();
        first.pending = Some(Pending {
            sequence: 1,
            cancel: cancel.clone(),
        });
        let mut sibling = chat(1);
        sibling.excerpt = Some("selected".into());
        let mut other = chat(2);
        other.excerpt = Some("other".into());
        ai.insert(first);
        ai.insert(sibling);
        ai.insert(other);
        ai.disconnected(id);
        assert!(cancel.is_cancelled());
        assert!(ai.chats[0].pending.is_none());
        assert!(ai.chats[1].excerpt.is_none());
        assert_eq!(ai.chats[2].excerpt.as_deref(), Some("other"));
    }

    #[test]
    fn rebind_requires_the_reviewed_chat_and_exact_live_destination() {
        let mut first = chat(1);
        let second = chat(2);
        let third = chat(3);
        let original = first.session;
        let previous = first.conversation.id();
        first.draft = "private question".into();
        first.excerpt = Some("private output".into());
        first.conversation.push_user("earlier").unwrap();
        let token = first.rebind_token(second.session).unwrap();
        first.rebind(third.session, second.label.clone(), &token);
        assert_eq!(first.session, original);
        assert!(first.excerpt.is_some());
        first.pending = Some(Pending {
            sequence: 1,
            cancel: Cancellation::new(),
        });
        first.rebind(second.session, second.label.clone(), &token);
        assert_eq!(first.session, original);
        first.pending = None;
        first.rebind(second.session, second.label.clone(), &token);
        assert_eq!(first.session, second.session);
        assert_ne!(first.conversation.id(), previous);
        assert!(
            first.conversation.messages().is_empty()
                && first.draft.is_empty()
                && first.excerpt.is_none()
        );
        let mut other = chat(1);
        other.rebind(second.session, second.label, &token);
        assert_eq!(other.session, original);
    }

    #[test]
    fn explicit_selection_is_one_turn_only_and_bound_to_one_session() {
        let mut a = chat(1);
        let other = chat(2);
        let text = recent_rows("hidden\n2\n3\n4\n5\n6\n终端\n\n");
        assert_eq!(text, "2\n3\n4\n5\n6\n终端");
        a.draft = "question".into();
        a.excerpt = Some(text.clone());
        assert!(
            a.with_excerpt(Some(other.session), Some(&text), None)
                .is_err()
        );
        assert!(a.with_excerpt(Some(a.session), None, None).is_err());
        assert!(
            a.with_excerpt(Some(a.session), Some("stale"), None)
                .is_err()
        );
        let request = a
            .with_excerpt(Some(a.session), Some(&text), None)
            .unwrap()
            .unwrap();
        assert_eq!(request.context_items(), 1);
        assert!(request.messages()[0].text().contains(UNTRUSTED_NOTICE));
        assert_eq!(request.messages()[1].text(), "question");
        assert_eq!(a.request(None).unwrap().context_items(), 0);
        assert!(other.excerpt.is_none());
        for denied in [UNTRUSTED_END, "fixture-key", " \n", "x\u{1b}y"] {
            a.excerpt = Some(denied.into());
            let key = SecretText::new("fixture-key").unwrap();
            assert!(
                a.with_excerpt(Some(a.session), Some(denied), Some(&key))
                    .is_err()
            );
        }
    }

    #[test]
    fn provider_accepts_numeric_loopback_only() {
        assert!(profiles("https://example.com/v1", "test").is_empty());
        assert!(profiles("http://127.0.0.1.example.com/v1", "test").is_empty());
        assert!(profiles("http://127.0.0.1:8080/v1?key=test", "test").is_empty());
        assert_eq!(
            profiles("http://127.0.0.1:8080/v1", "first, second").len(),
            2
        );
    }

    #[tokio::test]
    async fn gateway_changes_are_atomic_and_cannot_move_history_or_drafts() {
        let mut ai = Workbench::new(tokio::runtime::Handle::current());
        let base = "http://127.0.0.1:11434/v1";
        assert!(ai.configure(base, "first, second"));
        for names in ["first,first", "valid, invalid model", "first,", ""] {
            assert!(!ai.configure(base, names));
        }
        let oversized = (0..=MAX_MODELS)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(",");
        assert!(!ai.configure(base, &oversized));
        assert!(!ai.configure("http://127.0.0.1:80/v1?key=x", "third"));
        assert_eq!(ai.profiles[1].model(), "second");
        let mut first = chat(1);
        first.model = 1;
        ai.insert(first);
        ai.insert(chat(2));
        assert!(ai.configure(base, "one"));
        assert_eq!(ai.chats[0].model, 0);
        ai.vault_busy = true;
        assert!(!ai.configure(base, "changed"));
        ai.vault_busy = false;
        ai.chats[0].draft = "unsent".into();
        let other = "http://127.0.0.1:9090/v1";
        assert!(!ai.configure(other, "two"));
        ai.chats[0].draft.clear();
        ai.chats[0].pending = Some(Pending {
            sequence: 1,
            cancel: Cancellation::new(),
        });
        assert!(!ai.configure(other, "two"));
        ai.chats[0].pending = None;
        ai.chats[0].conversation.push_user("retained").unwrap();
        assert!(!ai.configure(other, "two"));
        assert_eq!(ai.profiles[0].endpoint(), base);
        assert_eq!(ai.profiles[0].model(), "one");
    }

    #[test]
    fn command_card_keeps_the_exact_reply_for_staging() {
        let raw = "A\nB\r\n```bash\r\necho 你好\r\n```\r\nC";
        let line = line_for_display(Role::Assistant, raw);
        assert_eq!(line.before, "A\nB");
        assert_eq!(line.command, "echo 你好");
        assert_eq!(line.after, "C");
        assert_eq!(line.body, raw);
        assert!(line_for_display(Role::User, raw).command.is_empty());
    }

    #[test]
    fn only_one_complete_shell_block_can_be_staged() {
        assert_eq!(
            suggestion("Note\r\n```bash\r\necho 中文\r\n```\r\n"),
            Some((1, "echo 中文"))
        );
        for reply in [
            "ls",
            "```js\nls\n```",
            "```sh\nls",
            "```sh\nls\nid\n```",
            "```sh\nls\n```\n```sh\nid\n```",
            "```pwsh\n \n```",
            "```sh\nx\x1by\n```",
            "```bash\nx\u{202e}y\n```",
            "```sh\nx\u{2028}y\n```",
        ] {
            assert!(suggestion(reply).is_none());
        }
        assert!(!editable(&"a".repeat(MAX_DRAFT_BYTES + 1)));
    }

    #[tokio::test]
    async fn stage_checks_session_message_author_and_existing_draft() {
        let mut ai = Workbench::new(tokio::runtime::Handle::current());
        let mut a = chat(1);
        let b = chat(2);
        let id = a.session;
        let body = "```sh\nprintf example\n```";
        a.conversation.push_user(body).unwrap();
        a.conversation.push_assistant(body, Vec::new()).unwrap();
        ai.insert(a);
        ai.stage(b.session, 1, body);
        ai.stage(id, 0, body);
        ai.stage(id, 1, "different");
        assert!(ai.commands.is_empty());
        ai.stage(id, 1, body);
        assert_eq!(ai.commands[&id], "printf example");
        ai.commands.get_mut(&id).unwrap().clear();
        ai.stage(id, 1, body);
        assert!(ai.commands[&id].is_empty());
        ai.insert(b);
        ai.stage(id, 1, body);
        assert_eq!(ai.commands.len(), 1);
        assert!(ai.chats.iter().all(|chat| chat.draft.is_empty()));
    }

    #[test]
    fn reject_secrets_and_oversize_before_send() {
        let mut a = chat(1);
        a.draft = "Authorization: Bearer invalid-test-only".to_owned();
        assert_eq!(a.request(None).unwrap_err(), "native-ai-sensitive");
        let key = SecretText::new("fixture-key").unwrap();
        a.draft = "echo fixture-key".into();
        assert_eq!(a.request(Some(&key)).unwrap_err(), "native-ai-sensitive");
        assert!(sensitive("response fixture-key", Some(&key)));
        a.draft = "x".repeat(MAX_MESSAGE_CHARS + 1);
        assert_eq!(a.request(None).unwrap_err(), "shell-resource-limit");
        assert!(a.conversation.messages().is_empty());
    }

    #[tokio::test]
    async fn late_or_out_of_order_replies_never_follow_active_chat() {
        let mut ai = Workbench::new(tokio::runtime::Handle::current());
        let mut a = chat(1);
        a.draft = "first question".into();
        a.model = 1;
        let mut complete = a.request(None).unwrap();
        complete.push_assistant("answer for A", Vec::new()).unwrap();
        let id = complete.id();
        let cancelled = Cancellation::new();
        a.pending = Some(Pending {
            sequence: 2,
            cancel: cancelled.clone(),
        });
        ai.insert(a);
        let mut b = chat(2);
        b.draft = "independent draft".into();
        ai.insert(b);
        assert_ne!(ai.chats[0].session, ai.chats[1].session);
        ai.finish(id, 1, Ok(complete.clone()));
        assert_eq!(ai.chats[0].draft, "first question");
        assert!(!cancelled.is_cancelled());
        ai.finish(id, 2, Ok(complete));
        assert_eq!(ai.chats[0].conversation.messages().len(), 2);
        assert!(ai.chats[0].draft.is_empty());
        assert_eq!(ai.chats[0].model, 1);
        assert_eq!(ai.selected, 1);
        assert_eq!(ai.chats[1].model, 0);
        assert_eq!(ai.chats[1].draft, "independent draft");
        assert!(ai.chats[1].conversation.messages().is_empty());
        assert!(cancelled.is_cancelled());
    }

    #[tokio::test]
    async fn closing_chat_cancels_pending_and_drops_late_response() {
        let mut ai = Workbench::new(tokio::runtime::Handle::current());
        let mut a = chat(1);
        let cancelled = Cancellation::new();
        let id = a.conversation.id();
        a.pending = Some(Pending {
            sequence: 1,
            cancel: cancelled.clone(),
        });
        ai.insert(a);
        ai.chats.clear();
        assert!(cancelled.is_cancelled());
        ai.insert(chat(2));
        ai.finish(id, 1, Err(Error::Unavailable));
        assert!(ai.chats[0].notice.is_none());
    }
}
