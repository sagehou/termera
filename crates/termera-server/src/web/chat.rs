// SPDX-License-Identifier: GPL-3.0-only

//! Text-only chat pinned to an authenticated live terminal. The terminal ID
//! is checked here and is never included in the prompt sent to the provider.

use super::*;
use crate::assistant::ChatSession;

pub(super) fn routes() -> Router<Arc<Web>> {
    Router::new()
        .route("/sessions/{id}/assistant/conversations", post(open))
        .route(
            "/sessions/{id}/assistant/conversations/{chat}",
            delete(close),
        )
        .route(
            "/sessions/{id}/assistant/runs",
            post(start).layer(DefaultBodyLimit::max(65_536)),
        )
        .route("/sessions/{id}/assistant/runs/{run}", get(events))
        .route("/sessions/{id}/assistant/runs/{run}/cancel", post(cancel))
}

fn binding(web: &Web, owner: Owner, wire: &str) -> Result<ChatSession, ApiError> {
    let (id, lease) = web.lookup(owner, wire)?;
    if !lease.attached() || lease.stop.is_cancelled() || web.stop.is_cancelled() {
        return Err(Error::NotFound.into());
    }
    let current = web.sessions.subscribe(owner, id)?.state.current();
    if current.state != SessionState::Active {
        return Err(Error::NotFound.into());
    }
    Ok(ChatSession {
        id,
        sequence: current.sequence,
    })
}

async fn open(
    State(web): State<Arc<Web>>,
    Path(wire): Path<String>,
    headers: HeaderMap,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let owner = web.http_owner(&headers)?;
    let target = binding(&web, owner, &wire)?;
    let (chat, models) = web.assistant.open_chat(owner, target)?;
    // Don't leak a slot if the lease expired while the conversation was created.
    if binding(&web, owner, &wire).ok() != Some(target) {
        let _ = web.assistant.close_chat(owner, target.id, Some(chat));
        return Err(Error::NotFound.into());
    }
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({"id":chat.to_string(),"model":models[0],"models":models})),
    ))
}

async fn close(
    State(web): State<Arc<Web>>,
    Path((wire, chat)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let owner = web.http_owner(&headers)?;
    let (session, _) = web.lookup(owner, &wire)?;
    web.assistant
        .close_chat(owner, session, Some(v1::parse_conversation(&chat)?))?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Turn {
    conversation: String,
    text: String,
    model: Option<String>,
}

async fn start(
    State(web): State<Arc<Web>>,
    Path(wire): Path<String>,
    headers: HeaderMap,
    bytes: Result<Bytes, BytesRejection>,
) -> Result<(StatusCode, Json<v1::AssistantRun>), ApiError> {
    let owner = web.http_owner(&headers)?;
    json_content(&headers)?;
    let bytes = bytes.map_err(|error| ApiError(error.status(), "invalid_input"))?;
    let turn: Turn = serde_json::from_slice(&bytes).map_err(|_| Error::InvalidInput)?;
    let target = binding(&web, owner, &wire)?;
    let cancelled = || web.stop.is_cancelled();
    let input = v1::NewAssistantRun {
        conversation: &turn.conversation,
        text: &turn.text,
        provider: None,
        skill: None,
    };
    let run = v1::Service::with_assistant(&web.app, &web.assistant)
        .bound_to(target)
        .start_with_model(web.request(owner, &cancelled), input, turn.model.as_deref())
        .await?;
    Ok((StatusCode::ACCEPTED, Json(run)))
}

async fn events(
    State(web): State<Arc<Web>>,
    Path((wire, run)): Path<(String, String)>,
    uri: Uri,
    headers: HeaderMap,
) -> Result<Json<v1::AssistantRunState>, ApiError> {
    let owner = web.http_owner(&headers)?;
    let target = binding(&web, owner, &wire)?;
    let after = after_parameter(&uri)?.to_string();
    let cancelled = || web.stop.is_cancelled();
    let state = v1::Service::with_assistant(&web.app, &web.assistant)
        .bound_to(target)
        .assistant_run(web.request(owner, &cancelled), &run, &after)
        .await?;
    Ok(Json(state))
}

async fn cancel(
    State(web): State<Arc<Web>>,
    Path((wire, run)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let owner = web.http_owner(&headers)?;
    let target = binding(&web, owner, &wire)?;
    let cancelled = || web.stop.is_cancelled();
    v1::Service::with_assistant(&web.app, &web.assistant)
        .bound_to(target)
        .assistant_cancel(web.request(owner, &cancelled), &run)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
