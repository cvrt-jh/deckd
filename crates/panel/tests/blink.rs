//! Door keys blink while their `blink_entity` is on (someone rings), and
//! only while the HA connection is up: a state kept over an outage is not
//! a ring.

use deckd_core::render::Look;
use deckd_core::schema::{AppConfig, ButtonConfig};
use deckd_panel_logic::blink::{any_ringing, key_look, ringing, BlinkEvent, Blinker, BLINK_MS};
use deckd_panel_logic::config::referenced_entities;
use deckd_panel_logic::input::{Idle, TouchOutcome, IDLE_OFF_MS, OFF_PCT};
use deckd_panel_logic::state::StateCache;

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

const FULL: u8 = 100;

fn config() -> AppConfig {
    deckd_core::parse(CONFIG).expect("test config parses")
}

fn door(cfg: &AppConfig) -> &ButtonConfig {
    &cfg.pages["home"].buttons[0]
}

/// A cache for `cfg` with HA `connected` and `pairs` pushed at time 0.
fn cache(cfg: &AppConfig, connected: bool, pairs: &[(&str, &str)]) -> StateCache {
    let mut cache = StateCache::new(referenced_entities(cfg));
    cache.set_connected(connected);
    for (id, state) in pairs {
        cache.apply(id, Some(state), 0);
    }
    cache
}

#[test]
fn blink_off_is_normal_at_every_phase() {
    let cfg = config();
    let off = cache(&cfg, true, &[("binary_sensor.buro_ringing", "off")]);
    for now in [0, BLINK_MS, 2 * BLINK_MS + 1, 3 * BLINK_MS + 499] {
        assert_eq!(key_look(door(&cfg), &off, now), Look::State, "at {now} ms");
    }
    // Unknown blink state (never pushed) is not ringing either.
    let unknown = cache(&cfg, true, &[]);
    assert_eq!(key_look(door(&cfg), &unknown, BLINK_MS), Look::State);
}

#[test]
fn blink_on_alternates_every_500_ms() {
    let cfg = config();
    let ringing_now = cache(&cfg, true, &[("binary_sensor.buro_ringing", "on")]);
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
    let unlocked = cache(
        &cfg,
        true,
        &[
            ("binary_sensor.buro_ringing", "on"),
            ("binary_sensor.buro_unlocked", "on"),
        ],
    );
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
    let all_on = cache(&cfg, true, &[("binary_sensor.buro_ringing", "on")]);
    assert!(!ringing(plain, &all_on));
    assert_eq!(key_look(plain, &all_on, BLINK_MS), Look::State);
}

#[test]
fn any_ringing_looks_at_every_page() {
    let cfg = config();
    assert!(!any_ringing(&cfg, &cache(&cfg, true, &[])));
    assert!(!any_ringing(
        &cfg,
        &cache(&cfg, true, &[("binary_sensor.kneipe_ringing", "off")])
    ));
    assert!(any_ringing(
        &cfg,
        &cache(&cfg, true, &[("binary_sensor.kneipe_ringing", "on")])
    ));
    assert!(any_ringing(
        &cfg,
        &cache(&cfg, true, &[("binary_sensor.buro_ringing", "on")])
    ));
}

#[test]
fn disconnected_ring_state_is_no_ring() {
    let cfg = config();
    let stale = cache(&cfg, false, &[("binary_sensor.buro_ringing", "on")]);
    assert!(!ringing(door(&cfg), &stale));
    assert!(!any_ringing(&cfg, &stale));
    for now in [0, BLINK_MS, 2 * BLINK_MS, 3 * BLINK_MS] {
        assert_eq!(
            key_look(door(&cfg), &stale, now),
            Look::State,
            "at {now} ms"
        );
    }
}

#[test]
fn connected_ring_blinks_and_wakes_the_panel() {
    let cfg = config();
    let states = cache(&cfg, true, &[("binary_sensor.buro_ringing", "on")]);
    let mut idle = Idle::new(0);
    let mut blinker = Blinker::default();
    let ring = IDLE_OFF_MS + 5 * BLINK_MS;
    assert_eq!(idle.brightness(ring, FULL), OFF_PCT);

    assert_eq!(
        blinker.update(Some(&cfg), &states, &mut idle, ring),
        BlinkEvent::Started
    );
    assert_eq!(idle.brightness(ring, FULL), FULL);
    // Same half-cycle: nothing to redraw; next half: a flip.
    assert_eq!(
        blinker.update(Some(&cfg), &states, &mut idle, ring + 20),
        BlinkEvent::Steady
    );
    assert_eq!(
        blinker.update(Some(&cfg), &states, &mut idle, ring + BLINK_MS),
        BlinkEvent::Flipped
    );
    // The panel is awake, the next real touch acts.
    assert_eq!(idle.on_touch(ring + BLINK_MS + 20), TouchOutcome::Pass);
}

#[test]
fn disconnected_ring_neither_blinks_nor_wakes() {
    let cfg = config();
    let stale = cache(&cfg, false, &[("binary_sensor.buro_ringing", "on")]);
    let mut idle = Idle::new(0);
    let mut blinker = Blinker::default();
    let now = IDLE_OFF_MS + 1;
    assert_eq!(
        blinker.update(Some(&cfg), &stale, &mut idle, now),
        BlinkEvent::Quiet
    );
    assert_eq!(idle.brightness(now, FULL), OFF_PCT);
}

#[test]
fn ring_ends_when_ha_drops_and_follows_the_fresh_state_on_reconnect() {
    let cfg = config();
    let mut states = cache(&cfg, true, &[("binary_sensor.buro_ringing", "on")]);
    let mut idle = Idle::new(0);
    let mut blinker = Blinker::default();
    assert_eq!(
        blinker.update(Some(&cfg), &states, &mut idle, 1_000),
        BlinkEvent::Started
    );

    // HA drops: the kept "on" is not a ring, and the idle timer runs again.
    states.set_connected(false);
    assert_eq!(
        blinker.update(Some(&cfg), &states, &mut idle, 1_020),
        BlinkEvent::Ended
    );
    let later = 1_020 + IDLE_OFF_MS;
    assert_eq!(
        blinker.update(Some(&cfg), &states, &mut idle, later),
        BlinkEvent::Quiet
    );
    assert_eq!(idle.brightness(later, FULL), OFF_PCT);

    // Reconnect, snapshot says the ring is over: stays quiet.
    states.set_connected(true);
    states.apply("binary_sensor.buro_ringing", Some("off"), later);
    assert_eq!(
        blinker.update(Some(&cfg), &states, &mut idle, later + 20),
        BlinkEvent::Quiet
    );
    assert_eq!(idle.brightness(later + 20, FULL), OFF_PCT);

    // A new ring after the reconnect blinks and wakes again.
    states.apply("binary_sensor.buro_ringing", Some("on"), later + 40);
    assert_eq!(
        blinker.update(Some(&cfg), &states, &mut idle, later + 60),
        BlinkEvent::Started
    );
    assert_eq!(idle.brightness(later + 60, FULL), FULL);
}

#[test]
fn reconnect_with_the_ring_still_on_resumes_blinking() {
    let cfg = config();
    let mut states = cache(&cfg, false, &[("binary_sensor.buro_ringing", "on")]);
    let mut idle = Idle::new(0);
    let mut blinker = Blinker::default();
    assert_eq!(
        blinker.update(Some(&cfg), &states, &mut idle, 100),
        BlinkEvent::Quiet
    );
    states.set_connected(true);
    states.apply("binary_sensor.buro_ringing", Some("on"), 120);
    assert_eq!(
        blinker.update(Some(&cfg), &states, &mut idle, 140),
        BlinkEvent::Started
    );
}

#[test]
fn no_config_is_quiet() {
    let cfg = config();
    let states = cache(&cfg, true, &[("binary_sensor.buro_ringing", "on")]);
    let mut idle = Idle::new(0);
    let mut blinker = Blinker::default();
    assert_eq!(
        blinker.update(None, &states, &mut idle, IDLE_OFF_MS),
        BlinkEvent::Quiet
    );
    assert_eq!(idle.brightness(IDLE_OFF_MS, FULL), OFF_PCT);
}
