//! Home Assistant WebSocket protocol (threat model A10).
//!
//! The panel authenticates, subscribes to the entities its config references
//! with `subscribe_entities` and reads state pushes. Input comes from the
//! network, so [`parse`] drops anything longer than [`MAX_WS_MESSAGE`] without
//! looking at it, maps every unexpected shape to [`HaMessage::Other`] and
//! never builds a JSON tree: it walks the input with borrowed, typed
//! deserialization and allocates only for referenced entity ids, so memory
//! stays bounded by the referenced set, not by the message.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::marker::PhantomData;

use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::Value;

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
    /// A `subscribe_entities` event, referenced ids only, each id once:
    /// `(entity_id, Some(state))` for an added or changed state,
    /// `(entity_id, None)` for a removed entity. An event without a numeric
    /// `id` is [`HaMessage::Other`].
    Entities {
        /// Id of the subscription the event belongs to; the firmware applies
        /// only events of its current subscription.
        id: u32,
        /// The updates.
        entities: Vec<(String, Option<String>)>,
    },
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

/// The `unsubscribe_events` command that ends subscription `subscription`.
#[must_use]
pub fn unsubscribe_message(id: u32, subscription: u32) -> String {
    format!(r#"{{"id":{id},"type":"unsubscribe_events","subscription":{subscription}}}"#)
}

/// A text message put back together from the chunks the WebSocket client
/// delivers, or the size of one that was dropped for exceeding
/// [`MAX_WS_MESSAGE`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Assembled {
    /// The whole message, at most [`MAX_WS_MESSAGE`] bytes.
    Message(Vec<u8>),
    /// The message was longer than [`MAX_WS_MESSAGE`]; its bytes were
    /// discarded as they arrived. `len` is its full length.
    TooLarge {
        /// Length of the dropped message in bytes.
        len: usize,
    },
}

/// Reassembles chunked WebSocket messages with a hard cap (threat model
/// A10): it never holds more than [`MAX_WS_MESSAGE`] bytes, a longer message
/// is counted and dropped.
#[derive(Debug, Default)]
pub struct MessageAssembler {
    buf: Vec<u8>,
    state: Assembling,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Assembling {
    /// Between messages.
    #[default]
    Idle,
    /// Collecting a message that still fits the cap.
    Collecting,
    /// Skipping a message over the cap; holds its length so far.
    Dropping(usize),
}

impl MessageAssembler {
    /// An empty assembler.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one chunk. `first` starts a new message (dropping any unfinished
    /// one), `last` ends it. A chunk without a started message is ignored.
    /// Returns the result once the last chunk arrived.
    pub fn push(&mut self, first: bool, last: bool, data: &[u8]) -> Option<Assembled> {
        if first {
            self.buf.clear();
            self.state = Assembling::Collecting;
        }
        self.state = match self.state {
            Assembling::Idle => return None,
            Assembling::Collecting => {
                let len = self.buf.len().saturating_add(data.len());
                if len > MAX_WS_MESSAGE {
                    // Free the partial message, keep only its length.
                    self.buf = Vec::new();
                    Assembling::Dropping(len)
                } else {
                    self.buf.extend_from_slice(data);
                    Assembling::Collecting
                }
            }
            Assembling::Dropping(len) => Assembling::Dropping(len.saturating_add(data.len())),
        };
        if !last {
            return None;
        }
        let done = match self.state {
            Assembling::Idle => None,
            Assembling::Collecting => Some(Assembled::Message(std::mem::take(&mut self.buf))),
            Assembling::Dropping(len) => Some(Assembled::TooLarge { len }),
        };
        self.state = Assembling::Idle;
        done
    }

    /// Forget an unfinished message (the connection dropped).
    pub fn reset(&mut self) {
        self.buf = Vec::new();
        self.state = Assembling::Idle;
    }
}

/// Parse one WebSocket text message from HA.
///
/// Input longer than [`MAX_WS_MESSAGE`] bytes is not parsed and yields
/// [`HaMessage::Other`], as does anything that is not a known message shape.
/// Event entries for ids not in `referenced` are skipped without allocating.
#[must_use]
pub fn parse(text: &str, referenced: &BTreeSet<String>) -> HaMessage {
    if text.len() > MAX_WS_MESSAGE || !text.trim_start().starts_with('{') {
        return HaMessage::Other;
    }
    let Ok(envelope) = serde_json::from_str::<Envelope>(text) else {
        return HaMessage::Other;
    };
    match envelope.kind.as_ref().map(|kind| kind.0.as_ref()) {
        Some("auth_required") => HaMessage::AuthRequired,
        Some("auth_ok") => HaMessage::AuthOk,
        Some("auth_invalid") => HaMessage::AuthInvalid,
        Some("result") => parse_result(envelope.id, envelope.success),
        Some("event") => {
            let Some(id) = envelope.id.and_then(parse_id) else {
                return HaMessage::Other;
            };
            envelope
                .event
                .and_then(|event| parse_event(event.get(), referenced))
                .map_or(HaMessage::Other, |entities| HaMessage::Entities {
                    id,
                    entities,
                })
        }
        _ => HaMessage::Other,
    }
}

/// Top-level fields; every other field is skipped unparsed.
#[derive(Deserialize)]
struct Envelope<'a> {
    #[serde(rename = "type", borrow, default)]
    kind: Option<Text<'a>>,
    #[serde(borrow, default)]
    id: Option<&'a RawValue>,
    #[serde(borrow, default)]
    success: Option<&'a RawValue>,
    #[serde(borrow, default)]
    event: Option<&'a RawValue>,
}

/// A JSON string, borrowed from the input unless it contains escapes.
struct Text<'a>(Cow<'a, str>);

impl<'de: 'a, 'a> Deserialize<'de> for Text<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct TextVisitor<'a>(PhantomData<&'a ()>);

        impl<'de: 'a, 'a> Visitor<'de> for TextVisitor<'a> {
            type Value = Text<'a>;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a string")
            }

            fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(Text(Cow::Borrowed(v)))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(Text(Cow::Owned(v.to_string())))
            }
        }

        deserializer.deserialize_str(TextVisitor(PhantomData))
    }
}

/// An `a` entry, or the `+` part of a `c` entry: only the state `s`.
#[derive(Deserialize)]
struct StateEntry<'a> {
    #[serde(borrow)]
    s: Text<'a>,
}

/// A `c` entry; without `+.s` it is an attributes-only change.
#[derive(Deserialize)]
struct ChangeEntry<'a> {
    #[serde(rename = "+", borrow)]
    plus: StateEntry<'a>,
}

fn parse_id(raw: &RawValue) -> Option<u32> {
    serde_json::from_str::<u32>(raw.get()).ok()
}

fn parse_result(id: Option<&RawValue>, success: Option<&RawValue>) -> HaMessage {
    let id = id.and_then(parse_id);
    let success = success.and_then(|raw| serde_json::from_str::<bool>(raw.get()).ok());
    match (id, success) {
        (Some(id), Some(success)) => HaMessage::Result { id, success },
        _ => HaMessage::Other,
    }
}

/// Referenced entity id -> new state (`None`: removed). A map, so an id
/// repeated in one event collapses to its last entry.
type Updates = BTreeMap<String, Option<String>>;

/// `None` unless `event` is a JSON object.
fn parse_event(
    event: &str,
    referenced: &BTreeSet<String>,
) -> Option<Vec<(String, Option<String>)>> {
    let mut updates = Updates::new();
    let mut deserializer = serde_json::Deserializer::from_str(event);
    EventSeed {
        referenced,
        updates: &mut updates,
    }
    .deserialize(&mut deserializer)
    .ok()?;
    Some(updates.into_iter().collect())
}

/// The event object: `a` (added), `c` (changed), `r` (removed); other keys
/// are skipped.
struct EventSeed<'r, 'u> {
    referenced: &'r BTreeSet<String>,
    updates: &'u mut Updates,
}

impl<'de> DeserializeSeed<'de> for EventSeed<'_, '_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for EventSeed<'_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a subscribe_entities event object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<Text>()? {
            let entries = EntriesSeed {
                changed: key.0 == "c",
                referenced: self.referenced,
                updates: &mut *self.updates,
            };
            match key.0.as_ref() {
                "a" | "c" => map.next_value_seed(entries)?,
                "r" => map.next_value_seed(RemovedSeed(entries))?,
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(())
    }
}

/// The `a` or `c` object: entity id -> entry. Unreferenced ids are skipped
/// unparsed; a referenced entry of the wrong shape is skipped too.
struct EntriesSeed<'r, 'u> {
    changed: bool,
    referenced: &'r BTreeSet<String>,
    updates: &'u mut Updates,
}

impl<'de> DeserializeSeed<'de> for EntriesSeed<'_, '_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for EntriesSeed<'_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("an object of entity entries")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(id) = map.next_key::<Text>()? {
            if !self.referenced.contains(id.0.as_ref()) {
                map.next_value::<IgnoredAny>()?;
                continue;
            }
            let raw: &RawValue = map.next_value()?;
            let state = if self.changed {
                serde_json::from_str::<ChangeEntry>(raw.get())
                    .ok()
                    .map(|entry| entry.plus.s)
            } else {
                serde_json::from_str::<StateEntry>(raw.get())
                    .ok()
                    .map(|entry| entry.s)
            };
            if let Some(state) = state {
                self.updates
                    .insert(id.0.into_owned(), Some(state.0.into_owned()));
            }
        }
        Ok(())
    }
}

/// The `r` array of removed ids. Unreferenced ids and non-strings are
/// skipped.
struct RemovedSeed<'r, 'u>(EntriesSeed<'r, 'u>);

impl<'de> DeserializeSeed<'de> for RemovedSeed<'_, '_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for RemovedSeed<'_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("an array of entity ids")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while let Some(raw) = seq.next_element::<&RawValue>()? {
            // Only strings can be ids; checking first avoids building an
            // error for every other value.
            if !raw.get().starts_with('"') {
                continue;
            }
            if let Ok(Text(id)) = serde_json::from_str::<Text>(raw.get()) {
                if self.0.referenced.contains(id.as_ref()) {
                    self.0.updates.insert(id.into_owned(), None);
                }
            }
        }
        Ok(())
    }
}
