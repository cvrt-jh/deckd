//! Blinking keys: a key with a `blink_entity` alternates between its normal
//! look and its "on" look while that entity is "on" (a door that rings).
//!
//! The phase is global, so every blinking key is in step: it comes from the
//! caller's monotonic clock, nothing here reads one.

use std::collections::HashMap;
use std::hash::BuildHasher;

use deckd_core::render::Look;
use deckd_core::schema::{AppConfig, ButtonConfig};

/// Length of one blink phase (normal, then "on", then normal ...).
pub const BLINK_MS: u64 = 500;

/// Whether `entity` is "on" in `states`.
fn is_on<S: BuildHasher>(entity: Option<&String>, states: &HashMap<String, String, S>) -> bool {
    entity
        .and_then(|id| states.get(id))
        .is_some_and(|state| state == "on")
}

/// Whether the key's `blink_entity` is "on".
#[must_use]
pub fn ringing<S: BuildHasher>(button: &ButtonConfig, states: &HashMap<String, String, S>) -> bool {
    is_on(button.blink_entity.as_ref(), states)
}

/// Whether any key of any page is ringing.
#[must_use]
pub fn any_ringing<S: BuildHasher>(
    config: &AppConfig,
    states: &HashMap<String, String, S>,
) -> bool {
    config
        .pages
        .values()
        .flat_map(|page| &page.buttons)
        .any(|button| ringing(button, states))
}

/// Whether `now_ms` falls into the "on" half of the blink cycle.
#[must_use]
pub fn on_phase(now_ms: u64) -> bool {
    (now_ms / BLINK_MS) % 2 == 1
}

/// The look to render the key with at `now_ms`.
///
/// Not ringing: [`Look::State`]. Ringing with its `state_entity` on (the
/// door is already unlocked): [`Look::On`], steady. Ringing otherwise:
/// [`Look::State`] in phase 0, [`Look::On`] in phase 1.
#[must_use]
pub fn key_look<S: BuildHasher>(
    button: &ButtonConfig,
    states: &HashMap<String, String, S>,
    now_ms: u64,
) -> Look {
    if !ringing(button, states) {
        Look::State
    } else if is_on(button.state_entity.as_ref(), states) || on_phase(now_ms) {
        Look::On
    } else {
        Look::State
    }
}
