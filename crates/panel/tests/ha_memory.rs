//! `ha::parse` memory stays bounded on hostile input (threat model A10).
//!
//! A test binary of its own: the counting allocator sees every allocation of
//! the process, so no other test may run beside this one.

use std::alloc::System;
use std::collections::BTreeSet;

use deckd_panel_logic::ha::{parse, HaMessage, MAX_WS_MESSAGE};
use stats_alloc::{Region, StatsAlloc, INSTRUMENTED_SYSTEM};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

/// Bytes allocated in total while parsing; an upper bound on the peak.
const LIMIT: usize = 256 * 1024;

/// Fill `head` + repeated `item` (comma separated) + `tail` up to the limit.
fn build(head: &str, item: impl Fn(usize) -> String, tail: &str) -> String {
    let mut text = String::from(head);
    let mut i = 0;
    loop {
        let next = item(i);
        let sep = usize::from(i > 0);
        if text.len() + sep + next.len() + tail.len() > MAX_WS_MESSAGE {
            break;
        }
        if i > 0 {
            text.push(',');
        }
        text.push_str(&next);
        i += 1;
    }
    text.push_str(tail);
    text
}

fn allocated_while_parsing(text: &str, referenced: &BTreeSet<String>) -> (HaMessage, usize) {
    let region = Region::new(GLOBAL);
    let msg = parse(text, referenced);
    let bytes = region.change().bytes_allocated;
    (msg, bytes)
}

#[test]
fn parse_memory_bounded() {
    let none = BTreeSet::new();
    let empty = || HaMessage::Entities {
        id: 1,
        entities: Vec::new(),
    };

    // Many empty removed ids (the review reproducer, about 32_765 bytes).
    let removed = build(
        r#"{"id":1,"type":"event","event":{"r":["#,
        |_| "\"\"".to_string(),
        "]}}",
    );
    assert!(removed.len() > 32_700);
    let (msg, bytes) = allocated_while_parsing(&removed, &none);
    assert_eq!(msg, empty());
    assert!(bytes < LIMIT, "removed ids: {bytes} bytes allocated");

    // Many unreferenced added ids with attributes.
    let added = build(
        r#"{"id":1,"type":"event","event":{"a":{"#,
        |i| format!(r#""l.{i}":{{"s":"on","a":{{"b":[1,2]}}}}"#),
        "}}}",
    );
    assert!(added.len() > 32_000);
    let (msg, bytes) = allocated_while_parsing(&added, &none);
    assert_eq!(msg, empty());
    assert!(bytes < LIMIT, "added ids: {bytes} bytes allocated");

    // Many unreferenced changed ids.
    let changed = build(
        r#"{"id":1,"type":"event","event":{"c":{"#,
        |i| format!(r#""l.{i}":{{"+":{{"s":"off"}}}}"#),
        "}}}",
    );
    let (msg, bytes) = allocated_while_parsing(&changed, &none);
    assert_eq!(msg, empty());
    assert!(bytes < LIMIT, "changed ids: {bytes} bytes allocated");

    // Known-answer control: the counter does see allocations.
    let region = Region::new(GLOBAL);
    let big = vec![0u8; LIMIT];
    assert!(region.change().bytes_allocated >= LIMIT);
    drop(big);
}
