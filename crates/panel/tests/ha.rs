//! HA WebSocket protocol (threat model A10).

use std::collections::BTreeSet;

use deckd_panel_logic::config::HaToken;
use deckd_panel_logic::ha::{
    auth_message, parse as parse_with, subscribe_message, unsubscribe_message, Assembled,
    HaMessage, MessageAssembler, MAX_WS_MESSAGE,
};
use serde_json::Value;

/// Every entity id the tests below use counts as referenced.
fn refs() -> BTreeSet<String> {
    [
        "light.kneipe",
        "switch.videobar",
        "light.a",
        "light.b",
        "light.c",
        "light.d",
        "light.e",
        "light.ok",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

fn parse(text: &str) -> HaMessage {
    parse_with(text, &refs())
}

/// The updates of an event of subscription 1 (every fixture uses id 1).
fn entities(msg: HaMessage) -> Vec<(String, Option<String>)> {
    match msg {
        HaMessage::Entities { id: 1, entities } => entities,
        other => panic!("expected Entities of subscription 1, got {other:?}"),
    }
}

fn some(id: &str, state: &str) -> (String, Option<String>) {
    (id.to_string(), Some(state.to_string()))
}

#[test]
fn parse_auth_flow() {
    assert_eq!(
        parse(r#"{"type":"auth_required","ha_version":"2026.11.2"}"#),
        HaMessage::AuthRequired
    );
    assert_eq!(
        parse(r#"{"type":"auth_ok","ha_version":"2026.11.2"}"#),
        HaMessage::AuthOk
    );
    assert_eq!(
        parse(r#"{"type":"auth_invalid","message":"Invalid access token or password"}"#),
        HaMessage::AuthInvalid
    );
    assert_eq!(
        parse(r#"{"id":1,"type":"result","success":true,"result":null}"#),
        HaMessage::Result {
            id: 1,
            success: true
        }
    );
    assert_eq!(
        parse(r#"{"id":7,"type":"result","success":false,"error":{"code":"x","message":"y"}}"#),
        HaMessage::Result {
            id: 7,
            success: false
        }
    );
}

#[test]
fn auth_message_carries_token() {
    let token = HaToken::new("tok\"en\\value".to_string());
    let msg: Value = serde_json::from_str(&auth_message(&token)).expect("auth message is JSON");
    assert_eq!(msg["type"], "auth");
    assert_eq!(msg["access_token"], "tok\"en\\value");
}

#[test]
fn parse_initial_add() {
    let text = r#"{"id":1,"type":"event","event":{"a":{
        "light.kneipe":{"s":"on","a":{"brightness":255,"friendly_name":"Kneipe"},"c":"01JABC","lc":1732400000.123},
        "switch.videobar":{"s":"off","a":{},"c":"01JABD","lc":1732400001.0}
    }}}"#;
    let mut list = entities(parse(text));
    list.sort();
    assert_eq!(
        list,
        vec![some("light.kneipe", "on"), some("switch.videobar", "off")]
    );
}

#[test]
fn parse_change_plus_s() {
    let text = r#"{"id":1,"type":"event","event":{"c":{
        "light.kneipe":{"+":{"s":"off","lc":1732400002.5,"c":"01JABE","a":{"brightness":0}}}
    }}}"#;
    assert_eq!(entities(parse(text)), vec![some("light.kneipe", "off")]);
}

#[test]
fn parse_change_attributes_only_ignored() {
    let text = r#"{"id":1,"type":"event","event":{"c":{
        "light.kneipe":{"+":{"lu":1732400003.0,"c":"01JABF","a":{"brightness":128}}},
        "sensor.temp":{"-":{"a":["unit_of_measurement"]}}
    }}}"#;
    assert_eq!(entities(parse(text)), Vec::new());
}

#[test]
fn parse_remove() {
    let text = r#"{"id":1,"type":"event","event":{"r":["light.kneipe"]}}"#;
    assert_eq!(
        entities(parse(text)),
        vec![("light.kneipe".to_string(), None)]
    );
}

#[test]
fn parse_mixed_event_keeps_all_parts() {
    let text = r#"{"id":1,"type":"event","event":{
        "a":{"light.a":{"s":"on","a":{}}},
        "c":{"light.b":{"+":{"s":"off"}}},
        "r":["light.c"]
    }}"#;
    let mut list = entities(parse(text));
    list.sort();
    assert_eq!(
        list,
        vec![
            some("light.a", "on"),
            some("light.b", "off"),
            ("light.c".to_string(), None)
        ]
    );
}

#[test]
fn parse_garbage_is_other() {
    for text in [
        "",
        "not json",
        "[]",
        "42",
        r#"{"type":"pong","id":3}"#,
        r#"{"no_type":true}"#,
        r#"{"type":"result","success":true}"#,
        r#"{"type":"result","id":-1,"success":true}"#,
        r#"{"type":"result","id":4294967296,"success":true}"#,
        r#"{"type":"result","id":1,"success":"yes"}"#,
        r#"{"type":"event","event":"x"}"#,
        r#"{"type":"event"}"#,
        r#"{"type":"auth_ok""#,
    ] {
        assert_eq!(parse(text), HaMessage::Other, "input: {text}");
    }
}

#[test]
fn parse_wrong_field_types_skipped() {
    let text = r#"{"id":1,"type":"event","event":{
        "a":{"light.a":{"s":1},"light.b":"x","light.ok":{"s":"on"}},
        "c":{"light.c":{"+":{"s":null}},"light.d":{"+":"off"}},
        "r":["light.e",5,null]
    }}"#;
    let mut list = entities(parse(text));
    list.sort();
    assert_eq!(
        list,
        vec![("light.e".to_string(), None), some("light.ok", "on")]
    );
}

#[test]
fn oversized_message_dropped() {
    let mut text = String::from(r#"{"type":"auth_ok","pad":""#);
    text.push_str(&"x".repeat(MAX_WS_MESSAGE + 1 - text.len() - 2));
    text.push_str("\"}");
    assert_eq!(text.len(), 32_769);
    assert_eq!(parse(&text), HaMessage::Other);

    // Known-answer control: the same message at exactly the limit parses.
    let mut at_limit = String::from(r#"{"type":"auth_ok","pad":""#);
    at_limit.push_str(&"x".repeat(MAX_WS_MESSAGE - at_limit.len() - 2));
    at_limit.push_str("\"}");
    assert_eq!(at_limit.len(), MAX_WS_MESSAGE);
    assert_eq!(parse(&at_limit), HaMessage::AuthOk);
}

#[test]
fn subscribe_message_lists_sorted_entities() {
    let set: BTreeSet<String> = ["switch.z", "light.a", "sensor.m"]
        .into_iter()
        .map(str::to_string)
        .collect();
    let text = subscribe_message(5, &set);
    assert_eq!(
        text,
        r#"{"id":5,"type":"subscribe_entities","entity_ids":["light.a","sensor.m","switch.z"]}"#
    );
    let msg: Value = serde_json::from_str(&text).expect("subscribe message is JSON");
    assert_eq!(msg["id"], 5);
}

#[test]
fn parse_skips_unreferenced_ids() {
    let text = r#"{"id":1,"type":"event","event":{
        "a":{"light.kneipe":{"s":"on"},"light.stranger":{"s":"on"}},
        "c":{"light.other":{"+":{"s":"off"}}},
        "r":["light.gone","switch.videobar"]
    }}"#;
    let mut list = entities(parse(text));
    list.sort();
    assert_eq!(
        list,
        vec![
            some("light.kneipe", "on"),
            ("switch.videobar".to_string(), None)
        ]
    );
    // Known-answer control: with an empty referenced set nothing is kept.
    assert_eq!(
        parse_with(text, &BTreeSet::new()),
        HaMessage::Entities {
            id: 1,
            entities: Vec::new()
        }
    );
}

#[test]
fn parse_collapses_duplicate_ids() {
    let text = r#"{"id":1,"type":"event","event":{"r":["light.a","light.a","light.a"]}}"#;
    assert_eq!(entities(parse(text)), vec![("light.a".to_string(), None)]);
}

/// JSON unicode escape of `c`, built at runtime (backslash = char 92) so no
/// tool or editor can decode it in the source.
fn esc(c: char) -> String {
    format!("{}u{:04x}", char::from(92u8), u32::from(c))
}

#[test]
fn parse_escaped_id_and_state() {
    let backslash = char::from(92u8);

    // Escaped `a` key and escaped state.
    let added = format!(
        r#"{{"id":1,"type":"event","event":{{"a":{{"light.{}neipe":{{"s":"o{}{}"}}}}}}}}"#,
        esc('k'),
        esc('f'),
        esc('f')
    );
    assert!(added.contains(backslash), "input really is escaped");
    assert_eq!(entities(parse(&added)), vec![some("light.kneipe", "off")]);

    // Escaped id in `r`.
    let removed = format!(
        r#"{{"id":1,"type":"event","event":{{"r":["switch.{}ideobar"]}}}}"#,
        esc('v')
    );
    assert!(removed.contains(backslash), "input really is escaped");
    assert_eq!(
        entities(parse(&removed)),
        vec![("switch.videobar".to_string(), None)]
    );

    // Escaped `type`.
    let auth = format!(r#"{{"type":"auth{}ok"}}"#, esc('_'));
    assert!(auth.contains(backslash), "input really is escaped");
    assert_eq!(parse(&auth), HaMessage::AuthOk);
}

#[test]
fn subscribe_message_escapes_entity_ids() {
    let set: BTreeSet<String> = ["light.\"x\"".to_string()].into_iter().collect();
    let msg: Value =
        serde_json::from_str(&subscribe_message(1, &set)).expect("subscribe message is JSON");
    assert_eq!(msg["entity_ids"][0], "light.\"x\"");
}

#[test]
fn event_carries_its_subscription_id() {
    let text = r#"{"id":7,"type":"event","event":{"a":{"light.a":{"s":"on"}}}}"#;
    assert_eq!(
        parse(text),
        HaMessage::Entities {
            id: 7,
            entities: vec![some("light.a", "on")]
        }
    );
}

#[test]
fn event_without_numeric_id_is_other() {
    for text in [
        r#"{"type":"event","event":{"a":{"light.a":{"s":"on"}}}}"#,
        r#"{"id":"7","type":"event","event":{"a":{"light.a":{"s":"on"}}}}"#,
        r#"{"id":-1,"type":"event","event":{"a":{"light.a":{"s":"on"}}}}"#,
    ] {
        assert_eq!(parse(text), HaMessage::Other, "input: {text}");
    }
}

#[test]
fn unsubscribe_message_names_the_subscription() {
    let msg: Value =
        serde_json::from_str(&unsubscribe_message(9, 4)).expect("unsubscribe message is JSON");
    assert_eq!(msg["id"], 9);
    assert_eq!(msg["type"], "unsubscribe_events");
    assert_eq!(msg["subscription"], 4);
}

#[test]
fn assembler_passes_a_single_chunk_message() {
    let mut asm = MessageAssembler::new();
    assert_eq!(
        asm.push(true, true, b"{}"),
        Some(Assembled::Message(b"{}".to_vec()))
    );
}

#[test]
fn assembler_joins_chunks() {
    let mut asm = MessageAssembler::new();
    assert_eq!(asm.push(true, false, b"ab"), None);
    assert_eq!(asm.push(false, false, b"cd"), None);
    assert_eq!(
        asm.push(false, true, b"e"),
        Some(Assembled::Message(b"abcde".to_vec()))
    );
}

#[test]
fn assembler_accepts_exactly_the_cap() {
    let mut asm = MessageAssembler::new();
    let half = vec![b'x'; MAX_WS_MESSAGE / 2];
    assert_eq!(asm.push(true, false, &half), None);
    match asm.push(false, true, &half) {
        Some(Assembled::Message(msg)) => assert_eq!(msg.len(), MAX_WS_MESSAGE),
        other => panic!("expected the whole message, got {other:?}"),
    }
}

#[test]
fn assembler_drops_a_message_one_byte_over_the_cap() {
    let mut asm = MessageAssembler::new();
    let half = vec![b'x'; MAX_WS_MESSAGE / 2];
    assert_eq!(asm.push(true, false, &half), None);
    assert_eq!(asm.push(false, false, &half), None);
    assert_eq!(
        asm.push(false, true, b"y"),
        Some(Assembled::TooLarge {
            len: MAX_WS_MESSAGE + 1
        })
    );
    // The next message is assembled normally again.
    assert_eq!(
        asm.push(true, true, b"ok"),
        Some(Assembled::Message(b"ok".to_vec()))
    );
}

#[test]
fn assembler_counts_a_dropped_message_to_its_end() {
    let mut asm = MessageAssembler::new();
    let big = vec![b'x'; MAX_WS_MESSAGE + 10];
    assert_eq!(asm.push(true, false, &big), None);
    assert_eq!(asm.push(false, false, &[b'x'; 5]), None);
    assert_eq!(
        asm.push(false, true, &[b'x'; 5]),
        Some(Assembled::TooLarge {
            len: MAX_WS_MESSAGE + 20
        })
    );
}

#[test]
fn assembler_ignores_continuation_without_start() {
    let mut asm = MessageAssembler::new();
    assert_eq!(asm.push(false, true, b"tail"), None);
    assert_eq!(asm.push(false, false, b"mid"), None);
}

#[test]
fn assembler_new_first_chunk_discards_unfinished_message() {
    let mut asm = MessageAssembler::new();
    assert_eq!(asm.push(true, false, b"stale"), None);
    assert_eq!(
        asm.push(true, true, b"fresh"),
        Some(Assembled::Message(b"fresh".to_vec()))
    );
}

#[test]
fn assembler_reset_forgets_unfinished_message() {
    let mut asm = MessageAssembler::new();
    assert_eq!(asm.push(true, false, b"half"), None);
    asm.reset();
    assert_eq!(asm.push(false, true, b"rest"), None);
}
