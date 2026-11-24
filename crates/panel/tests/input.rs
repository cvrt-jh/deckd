use deckd_panel_logic::input::{
    Gesture, Idle, PressTracker, TouchOutcome, DIM_PCT, IDLE_DIM_MS, IDLE_OFF_MS, LONG_PRESS_MS,
    OFF_PCT,
};

// Key 0 centre and key 1 centre on the 480x480 4x4 grid; (1, 1) is a gap.
const K0: (u16, u16) = (60, 60);
const K1: (u16, u16) = (180, 60);
const GAP: (u16, u16) = (1, 1);

#[test]
fn tap_fires_once_on_release() {
    let mut t = PressTracker::new();
    assert_eq!(t.update(Some(K0), 0), None);
    assert_eq!(t.update(Some(K0), 20), None);
    assert_eq!(t.update(None, 40), Some(Gesture::Tap(0)));
    assert_eq!(t.update(None, 60), None);
}

#[test]
fn held_finger_no_repeat() {
    let mut t = PressTracker::new();
    for now in (0..1000).step_by(20) {
        assert_eq!(t.update(Some(K1), now), None);
    }
}

#[test]
fn slide_to_other_key_cancels() {
    let mut t = PressTracker::new();
    t.update(Some(K0), 0);
    t.update(Some(K1), 20);
    assert_eq!(t.update(None, 40), None);
}

#[test]
fn gap_release_cancels() {
    let mut t = PressTracker::new();
    t.update(Some(K0), 0);
    t.update(Some(GAP), 20);
    assert_eq!(t.update(None, 40), None);
}

#[test]
fn press_started_in_gap_never_taps() {
    let mut t = PressTracker::new();
    t.update(Some(GAP), 0);
    t.update(Some(K0), 20);
    assert_eq!(t.update(None, 40), None);
}

#[test]
fn long_press_fires_once_at_3000() {
    let mut t = PressTracker::new();
    assert_eq!(t.update(Some(K0), 100), None);
    assert_eq!(t.update(Some(K0), 100 + LONG_PRESS_MS - 1), None);
    assert_eq!(
        t.update(Some(K0), 100 + LONG_PRESS_MS),
        Some(Gesture::LongPress)
    );
    assert_eq!(t.update(Some(K0), 100 + LONG_PRESS_MS + 20), None);
    assert_eq!(t.update(None, 100 + LONG_PRESS_MS + 40), None);
}

#[test]
fn long_press_fires_in_a_gap() {
    let mut t = PressTracker::new();
    t.update(Some(GAP), 0);
    assert_eq!(t.update(Some(GAP), LONG_PRESS_MS), Some(Gesture::LongPress));
}

#[test]
fn long_press_suppresses_tap() {
    let mut t = PressTracker::new();
    t.update(Some(K0), 0);
    assert_eq!(t.update(Some(K0), LONG_PRESS_MS), Some(Gesture::LongPress));
    assert_eq!(t.update(None, LONG_PRESS_MS + 20), None);
}

#[test]
fn release_after_long_hold_without_sample_is_long_press_not_tap() {
    let mut t = PressTracker::new();
    t.update(Some(K0), 0);
    assert_eq!(
        t.update(None, LONG_PRESS_MS + 500),
        Some(Gesture::LongPress)
    );
}

#[test]
fn new_press_after_long_press_taps() {
    let mut t = PressTracker::new();
    t.update(Some(K0), 0);
    t.update(Some(K0), LONG_PRESS_MS);
    t.update(None, LONG_PRESS_MS + 20);
    t.update(Some(K1), LONG_PRESS_MS + 40);
    assert_eq!(t.update(None, LONG_PRESS_MS + 60), Some(Gesture::Tap(1)));
}

#[test]
fn first_touch_after_idle_only_wakes() {
    let mut i = Idle::new(0);
    assert_eq!(i.on_touch(1000), TouchOutcome::Pass);
    assert_eq!(i.on_touch(1000 + IDLE_DIM_MS), TouchOutcome::Wake);
    assert_eq!(i.on_touch(1000 + IDLE_DIM_MS + 20), TouchOutcome::Pass);
}

#[test]
fn brightness_dims_after_60s() {
    let mut i = Idle::new(0);
    assert_eq!(i.brightness(IDLE_DIM_MS - 1, 80), 80);
    assert_eq!(i.brightness(IDLE_DIM_MS, 80), DIM_PCT);
    i.on_touch(IDLE_DIM_MS);
    assert_eq!(i.brightness(IDLE_DIM_MS + 1, 80), 80);
}

#[test]
fn constants_match_the_spec() {
    assert_eq!(IDLE_DIM_MS, 60_000);
    assert_eq!(DIM_PCT, 10);
    assert_eq!(IDLE_OFF_MS, 300_000);
    assert_eq!(OFF_PCT, 0);
}

#[test]
fn brightness_steps_full_dim_off() {
    let i = Idle::new(0);
    assert_eq!(i.brightness(0, 80), 80);
    assert_eq!(i.brightness(59_999, 80), 80);
    assert_eq!(i.brightness(60_000, 80), 10);
    assert_eq!(i.brightness(299_999, 80), 10);
    assert_eq!(i.brightness(300_000, 80), 0);
    assert_eq!(i.brightness(10_000_000, 80), 0);
}

#[test]
fn touch_on_dimmed_panel_only_wakes() {
    let mut i = Idle::new(0);
    assert_eq!(i.on_touch(299_999), TouchOutcome::Wake);
    assert_eq!(i.brightness(299_999, 80), 80);
}

#[test]
fn touch_on_off_panel_only_wakes() {
    let mut i = Idle::new(0);
    assert_eq!(i.on_touch(300_000), TouchOutcome::Wake);
    assert_eq!(i.brightness(300_000, 80), 80);
    let mut j = Idle::new(0);
    assert_eq!(j.on_touch(10_000_000), TouchOutcome::Wake);
    assert_eq!(j.brightness(10_000_000, 80), 80);
    assert_eq!(j.on_touch(10_000_020), TouchOutcome::Pass);
}

#[test]
fn clock_before_last_touch_stays_full() {
    let mut i = Idle::new(500_000);
    assert_eq!(i.brightness(1, 80), 80);
    assert_eq!(i.on_touch(1), TouchOutcome::Pass);
}
