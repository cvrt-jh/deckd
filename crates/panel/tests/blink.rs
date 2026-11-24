//! Door keys blink while their `blink_entity` is on (someone rings).

use std::collections::HashMap;

use deckd_core::render::Look;
use deckd_core::schema::{AppConfig, ButtonConfig};
use deckd_panel_logic::blink::{any_ringing, key_look, ringing, BLINK_MS};

const CONFIG: &str = r#"
[deckd]
layout = "4x4"

[pages.home]

[[pages.home.buttons]]
key = 4
label = "Buero"
state_entity = "binary_sensor.buro_unlocked"
blink_entity = "binary_sensor.buro_ringing"

[[pages.home.buttons]]
key = 6
label = "Plain"

[pages.other]

[[pages.other.buttons]]
key = 0
label = "Kneipe"
blink_entity = "binary_sensor.kneipe_ringing"
"#;

fn config() -> AppConfig {
    deckd_core::parse(CONFIG).expect("test config parses")
}

fn door(cfg: &AppConfig) -> &ButtonConfig {
    &cfg.pages["home"].buttons[0]
}

fn states(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

#[test]
fn blink_off_is_normal_at_every_phase() {
    let cfg = config();
    let off = states(&[("binary_sensor.buro_ringing", "off")]);
    for now in [0, BLINK_MS, 2 * BLINK_MS + 1, 3 * BLINK_MS + 499] {
        assert_eq!(key_look(door(&cfg), &off, now), Look::State, "at {now} ms");
    }
    // Unknown blink state (never pushed) is not ringing either.
    assert_eq!(key_look(door(&cfg), &HashMap::new(), BLINK_MS), Look::State);
}

#[test]
fn blink_on_alternates_every_500_ms() {
    let cfg = config();
    let ringing_now = states(&[("binary_sensor.buro_ringing", "on")]);
    assert_eq!(BLINK_MS, 500);
    assert_eq!(key_look(door(&cfg), &ringing_now, 0), Look::State);
    assert_eq!(key_look(door(&cfg), &ringing_now, 499), Look::State);
    assert_eq!(key_look(door(&cfg), &ringing_now, 500), Look::On);
    assert_eq!(key_look(door(&cfg), &ringing_now, 999), Look::On);
    assert_eq!(key_look(door(&cfg), &ringing_now, 1000), Look::State);
    assert_eq!(key_look(door(&cfg), &ringing_now, 1500), Look::On);
}

#[test]
fn blink_on_with_the_state_entity_on_is_steady_active() {
    let cfg = config();
    let unlocked = states(&[
        ("binary_sensor.buro_ringing", "on"),
        ("binary_sensor.buro_unlocked", "on"),
    ]);
    for now in [0, 250, 500, 750, 1000, 1500] {
        assert_eq!(
            key_look(door(&cfg), &unlocked, now),
            Look::On,
            "at {now} ms"
        );
    }
}

#[test]
fn a_key_without_blink_entity_never_blinks() {
    let cfg = config();
    let plain = &cfg.pages["home"].buttons[1];
    let all_on = states(&[("binary_sensor.buro_ringing", "on")]);
    assert!(!ringing(plain, &all_on));
    assert_eq!(key_look(plain, &all_on, BLINK_MS), Look::State);
}

#[test]
fn any_ringing_looks_at_every_page() {
    let cfg = config();
    assert!(!any_ringing(&cfg, &HashMap::new()));
    assert!(!any_ringing(
        &cfg,
        &states(&[("binary_sensor.kneipe_ringing", "off")])
    ));
    assert!(any_ringing(
        &cfg,
        &states(&[("binary_sensor.kneipe_ringing", "on")])
    ));
    assert!(any_ringing(
        &cfg,
        &states(&[("binary_sensor.buro_ringing", "on")])
    ));
}
