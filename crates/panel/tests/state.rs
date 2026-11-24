//! State cache with optimistic hold (threat model A10).

use std::collections::{BTreeSet, HashMap};

use deckd_core::config::parse;
use deckd_panel_logic::state::{is_toggle_entity, key_inputs, StateCache, HOLD_MS};

const E: &str = "light.kneipe";

fn cache() -> StateCache {
    StateCache::new(
        [E, "switch.videobar"]
            .into_iter()
            .map(str::to_string)
            .collect(),
    )
}

fn visible<'a>(c: &'a StateCache, id: &str) -> Option<&'a str> {
    c.states().get(id).map(String::as_str)
}

#[test]
fn hold_is_three_seconds() {
    assert_eq!(HOLD_MS, 3000);
}

#[test]
fn press_flips_unknown_to_on() {
    let mut c = cache();
    assert_eq!(c.press(E, 0), "on");
    assert_eq!(visible(&c, E), Some("on"));

    let mut c = cache();
    c.apply(E, Some("unavailable"), 0);
    assert_eq!(c.press(E, 10), "on");

    let mut c = cache();
    c.apply(E, Some("on"), 0);
    assert_eq!(c.press(E, 10), "off");
    assert_eq!(visible(&c, E), Some("off"));
}

#[test]
fn apply_reports_visible_change() {
    let mut c = cache();
    assert!(c.apply(E, Some("off"), 0));
    assert!(!c.apply(E, Some("off"), 1));
    assert!(c.apply(E, Some("on"), 2));
    assert_eq!(visible(&c, E), Some("on"));
}

#[test]
fn confirming_push_ends_hold() {
    let mut c = cache();
    c.apply(E, Some("off"), 0);
    c.press(E, 0);
    assert!(!c.apply(E, Some("on"), 100));
    assert_eq!(visible(&c, E), Some("on"));
    // The hold is over: a later push shows at once and tick changes nothing.
    assert!(c.apply(E, Some("off"), 200));
    assert_eq!(visible(&c, E), Some("off"));
    assert!(!c.tick(5000));
    assert_eq!(visible(&c, E), Some("off"));
}

#[test]
fn contradicting_push_waits_for_hold() {
    let mut c = cache();
    c.apply(E, Some("off"), 0);
    assert_eq!(c.press(E, 0), "on");
    assert!(!c.apply(E, Some("off"), 100));
    assert_eq!(visible(&c, E), Some("on"));
    assert!(!c.tick(2999));
    assert_eq!(visible(&c, E), Some("on"));
    assert!(c.tick(3001));
    assert_eq!(visible(&c, E), Some("off"));
}

#[test]
fn contradicting_push_with_new_value_shown_after_hold() {
    let mut c = cache();
    c.apply(E, Some("off"), 0);
    c.press(E, 0);
    c.apply(E, Some("unavailable"), 100);
    assert_eq!(visible(&c, E), Some("on"));
    assert!(c.tick(HOLD_MS));
    assert_eq!(visible(&c, E), Some("unavailable"));
}

#[test]
fn flip_reverts_after_hold_without_confirmation() {
    let mut c = cache();
    c.apply(E, Some("off"), 0);
    c.press(E, 0);
    assert!(!c.tick(HOLD_MS - 1));
    assert_eq!(visible(&c, E), Some("on"));
    assert!(c.tick(HOLD_MS));
    assert_eq!(visible(&c, E), Some("off"));
    assert!(!c.tick(HOLD_MS + 10));
}

#[test]
fn flip_of_unknown_entity_disappears_after_hold() {
    let mut c = cache();
    c.press(E, 0);
    assert!(c.tick(3001));
    assert_eq!(visible(&c, E), None);
}

#[test]
fn late_push_after_expired_hold_shows_at_once() {
    let mut c = cache();
    c.apply(E, Some("off"), 0);
    c.press(E, 0);
    // No tick ran; the push arrives after the hold ended.
    assert!(c.apply(E, Some("off"), 4000));
    assert_eq!(visible(&c, E), Some("off"));
    assert!(!c.tick(4001));
}

#[test]
fn second_press_during_hold_flips_back() {
    let mut c = cache();
    c.apply(E, Some("off"), 0);
    assert_eq!(c.press(E, 0), "on");
    assert_eq!(c.press(E, 1000), "off");
    assert_eq!(visible(&c, E), Some("off"));
    // The new hold runs from the second press.
    assert!(!c.tick(3500));
    assert_eq!(visible(&c, E), Some("off"));
}

#[test]
fn disconnect_keeps_states() {
    let mut c = cache();
    assert!(!c.connected());
    c.set_connected(true);
    assert!(c.connected());
    c.apply(E, Some("on"), 0);
    c.apply("switch.videobar", Some("off"), 0);
    let before = c.states().clone();
    c.set_connected(false);
    assert!(!c.connected());
    assert_eq!(c.states(), &before);
}

#[test]
fn remove_keeps_last_value() {
    let mut c = cache();
    c.apply(E, Some("on"), 0);
    assert!(!c.apply(E, None, 10));
    assert_eq!(visible(&c, E), Some("on"));
}

#[test]
fn unreferenced_entity_ignored() {
    let mut c = cache();
    assert!(!c.apply("light.flood_0", Some("on"), 0));
    assert_eq!(visible(&c, "light.flood_0"), None);
    for i in 0..10_000 {
        c.apply(&format!("light.flood_{i}"), Some("on"), 0);
    }
    assert!(c.states().is_empty());
    // Known-answer control: a referenced id is stored.
    assert!(c.apply(E, Some("on"), 0));
    assert_eq!(c.states().len(), 1);
}

#[test]
fn press_on_unreferenced_entity_stores_nothing() {
    let mut c = cache();
    assert_eq!(c.press("light.other", 0), "on");
    assert!(c.states().is_empty());
}

#[test]
fn set_referenced_drops_unreferenced_states() {
    let mut c = cache();
    c.apply(E, Some("on"), 0);
    c.apply("switch.videobar", Some("off"), 0);
    c.press("switch.videobar", 0);
    let next: BTreeSet<String> = ["switch.videobar", "sensor.new"]
        .into_iter()
        .map(str::to_string)
        .collect();
    c.set_referenced(next);
    assert_eq!(visible(&c, E), None);
    assert_eq!(visible(&c, "switch.videobar"), Some("on"));
    assert!(!c.apply(E, Some("off"), 10));
    assert!(c.apply("sensor.new", Some("21.5"), 10));
    assert!(c.tick(HOLD_MS));
    assert_eq!(visible(&c, "switch.videobar"), Some("off"));
}

#[test]
fn toggle_domains_only() {
    for id in [
        "switch.server",
        "light.kneipe",
        "input_boolean.guest",
        "fan.desk",
    ] {
        assert!(is_toggle_entity(id), "{id}");
    }
    for id in [
        "sensor.keller_temperature",
        "binary_sensor.door",
        "cover.blind",
        "climate.office",
        "media_player.sonos",
        "lock.front",
        "button.kneipe_unlock",
        "switch",
        "switch.",
        "",
        "switchx.a",
        "xswitch.a",
        "Switch.a",
    ] {
        assert!(!is_toggle_entity(id), "{id}");
    }
}

#[test]
fn key_inputs_follow_every_entity_the_key_shows() {
    let cfg = parse(
        r#"
[deckd]
layout = "4x4"

[pages.home]
name = "Home"
[[pages.home.buttons]]
key = 0
label = "{value}"
state_entity = "switch.a"
label_entity = "sensor.t"
count_entities = ["light.x", "light.y"]

[[pages.home.buttons]]
key = 1
label = "Static"
"#,
    )
    .expect("config parses");
    let buttons = &cfg.pages["home"].buttons;
    let (stateful, plain) = (&buttons[0], &buttons[1]);

    let mut states: HashMap<String, String> = HashMap::new();
    let before = key_inputs(stateful, &states);
    assert_eq!(before, vec![None, None, None, None]);

    for (id, value) in [
        ("switch.a", "on"),
        ("sensor.t", "21.5"),
        ("light.x", "on"),
        ("light.y", "off"),
    ] {
        let prev = key_inputs(stateful, &states);
        states.insert(id.to_string(), value.to_string());
        assert_ne!(key_inputs(stateful, &states), prev, "{id} changes the key");
    }
    // An entity the key does not show leaves it alone.
    let prev = key_inputs(stateful, &states);
    states.insert("switch.other".to_string(), "on".to_string());
    assert_eq!(key_inputs(stateful, &states), prev);
    assert_eq!(key_inputs(plain, &states), Vec::<Option<String>>::new());
}
