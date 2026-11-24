//! Blinking keys: a key with a `blink_entity` alternates between its normal
//! look and its "on" look while that entity is "on" (a door that rings).
//!
//! A key rings only while the HA connection is up: [`StateCache`] keeps the
//! last states over an outage, and a ring whose "off" push never arrived
//! must neither blink nor hold the backlight on.
//!
//! The phase is global, so every blinking key is in step: it comes from the
//! caller's monotonic clock, nothing here reads one.

use deckd_core::render::Look;
use deckd_core::schema::{AppConfig, ButtonConfig};

use crate::input::Idle;
use crate::state::StateCache;

/// Length of one blink phase (normal, then "on", then normal ...).
pub const BLINK_MS: u64 = 500;

/// Whether `entity` is "on" in the visible states.
fn is_on(entity: Option<&String>, states: &StateCache) -> bool {
    entity
        .and_then(|id| states.states().get(id))
        .is_some_and(|state| state == "on")
}

/// Whether the key rings: HA is connected and its `blink_entity` is "on".
#[must_use]
pub fn ringing(button: &ButtonConfig, states: &StateCache) -> bool {
    states.connected() && is_on(button.blink_entity.as_ref(), states)
}

/// Whether any key of any page rings.
#[must_use]
pub fn any_ringing(config: &AppConfig, states: &StateCache) -> bool {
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
/// Not ringing (see [`ringing`]): [`Look::State`]. Ringing with its
/// `state_entity` on (the door is already unlocked): [`Look::On`], steady.
/// Ringing otherwise: [`Look::State`] in phase 0, [`Look::On`] in phase 1.
#[must_use]
pub fn key_look(button: &ButtonConfig, states: &StateCache, now_ms: u64) -> Look {
    if !ringing(button, states) {
        Look::State
    } else if is_on(button.state_entity.as_ref(), states) || on_phase(now_ms) {
        Look::On
    } else {
        Look::State
    }
}

/// What one [`Blinker::update`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlinkEvent {
    /// Nothing rings, nothing rang before.
    Quiet,
    /// A ring began: redraw.
    Started,
    /// Still ringing, the phase flipped: redraw the blinking keys.
    Flipped,
    /// Still ringing, same half-cycle: nothing to redraw.
    Steady,
    /// The ring ended (entity off or HA disconnected): redraw.
    Ended,
}

/// The ring state across UI loop iterations.
#[derive(Debug, Default)]
pub struct Blinker {
    /// Phase at the last update while ringing; `None` while nothing rings.
    phase: Option<bool>,
}

impl Blinker {
    /// One loop iteration at `now_ms`: while any key rings (see
    /// [`any_ringing`]) the idle timer is restarted, so the backlight is
    /// full, without a touch outcome; the next real touch acts normally.
    /// Without a config nothing rings.
    pub fn update(
        &mut self,
        config: Option<&AppConfig>,
        states: &StateCache,
        idle: &mut Idle,
        now_ms: u64,
    ) -> BlinkEvent {
        let ringing = config.is_some_and(|config| any_ringing(config, states));
        let phase = ringing.then(|| on_phase(now_ms));
        if ringing {
            idle.keep_awake(now_ms);
        }
        let event = match (self.phase, phase) {
            (None, None) => BlinkEvent::Quiet,
            (None, Some(_)) => BlinkEvent::Started,
            (Some(_), None) => BlinkEvent::Ended,
            (Some(old), Some(new)) if old != new => BlinkEvent::Flipped,
            (Some(_), Some(_)) => BlinkEvent::Steady,
        };
        self.phase = phase;
        event
    }
}
