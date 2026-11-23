//! Home Assistant WebSocket protocol (threat model A10).
//!
//! The panel authenticates, subscribes to the entities its config references
//! with `subscribe_entities` and reads state pushes. Input comes from the
//! network, so [`parse`] drops anything longer than [`MAX_WS_MESSAGE`] without
//! looking at it and maps every unexpected shape to [`HaMessage::Other`].

use std::collections::BTreeSet;

use serde_json::{Map, Value};

use crate::config::HaToken;

/// Longest WebSocket text message [`parse`] looks at; longer input is
/// dropped unparsed. The firmware WebSocket buffer uses the same limit.
pub const MAX_WS_MESSAGE: usize = 32_768;

/// One message received from HA, reduced to what the panel needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HaMessage {
    /// `auth_required`: send [`auth_message`].
    AuthRequired,
    /// `auth_ok`: authenticated, send [`subscribe_message`].
    AuthOk,
    /// `auth_invalid`: the token was rejected.
    AuthInvalid,
    /// `result` of a command.
    Result {
        /// Id of the command this answers.
        id: u32,
        /// Whether HA accepted the command.
        success: bool,
    },
    /// A `subscribe_entities` event: `(entity_id, Some(state))` for an added
    /// or changed state, `(entity_id, None)` for a removed entity.
    Entities(Vec<(String, Option<String>)>),
    /// Anything else, including oversized and malformed input.
    Other,
}

/// The `auth` message.
///
/// The returned text CONTAINS THE HA TOKEN: send it on the WebSocket and drop
/// it. Never log it, format it into an error or keep it around.
#[must_use]
pub fn auth_message(token: &HaToken) -> String {
    // `Value`'s Display writes a correctly escaped JSON string literal.
    let token = Value::from(token.expose());
    format!(r#"{{"type":"auth","access_token":{token}}}"#)
}

/// The `subscribe_entities` command for `entities` (sorted, as a `BTreeSet`
/// iterates).
#[must_use]
pub fn subscribe_message(id: u32, entities: &BTreeSet<String>) -> String {
    let ids = Value::from(entities.iter().cloned().collect::<Vec<_>>());
    format!(r#"{{"id":{id},"type":"subscribe_entities","entity_ids":{ids}}}"#)
}

/// Parse one WebSocket text message from HA.
///
/// Input longer than [`MAX_WS_MESSAGE`] bytes is not parsed and yields
/// [`HaMessage::Other`], as does anything that is not a known message shape.
#[must_use]
pub fn parse(text: &str) -> HaMessage {
    if text.len() > MAX_WS_MESSAGE {
        return HaMessage::Other;
    }
    let Ok(Value::Object(msg)) = serde_json::from_str::<Value>(text) else {
        return HaMessage::Other;
    };
    match msg.get("type").and_then(Value::as_str) {
        Some("auth_required") => HaMessage::AuthRequired,
        Some("auth_ok") => HaMessage::AuthOk,
        Some("auth_invalid") => HaMessage::AuthInvalid,
        Some("result") => parse_result(&msg),
        Some("event") => match msg.get("event") {
            Some(Value::Object(event)) => HaMessage::Entities(parse_event(event)),
            _ => HaMessage::Other,
        },
        _ => HaMessage::Other,
    }
}

fn parse_result(msg: &Map<String, Value>) -> HaMessage {
    let id = msg
        .get("id")
        .and_then(Value::as_u64)
        .and_then(|id| u32::try_from(id).ok());
    let success = msg.get("success").and_then(Value::as_bool);
    match (id, success) {
        (Some(id), Some(success)) => HaMessage::Result { id, success },
        _ => HaMessage::Other,
    }
}

/// Entries of a `subscribe_entities` event: `a` (added, full state `s`),
/// `c` (changed, new state in `+.s`; a change without `+.s` is attributes
/// only and skipped) and `r` (removed ids). Entries of the wrong type are
/// skipped.
fn parse_event(event: &Map<String, Value>) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    if let Some(Value::Object(added)) = event.get("a") {
        for (id, entry) in added {
            if let Some(state) = entry.get("s").and_then(Value::as_str) {
                out.push((id.clone(), Some(state.to_string())));
            }
        }
    }
    if let Some(Value::Object(changed)) = event.get("c") {
        for (id, entry) in changed {
            if let Some(state) = entry
                .get("+")
                .and_then(|plus| plus.get("s"))
                .and_then(Value::as_str)
            {
                out.push((id.clone(), Some(state.to_string())));
            }
        }
    }
    if let Some(Value::Array(removed)) = event.get("r") {
        for id in removed.iter().filter_map(Value::as_str) {
            out.push((id.to_string(), None));
        }
    }
    out
}
