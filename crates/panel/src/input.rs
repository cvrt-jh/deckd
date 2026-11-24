//! Touch gestures and idle dimming. Pure state machines over polled touch
//! samples; the caller supplies millisecond timestamps, nothing here reads a
//! clock.

use deckd_core::layout::{Layout, Size};

/// Hold time after which a press becomes a long press.
pub const LONG_PRESS_MS: u64 = 3000;
/// Time without touch after which the backlight dims.
pub const IDLE_DIM_MS: u64 = 60_000;
/// Backlight percentage while dimmed.
pub const DIM_PCT: u8 = 10;
/// Time without touch after which the backlight turns fully off (standby).
pub const IDLE_OFF_MS: u64 = 300_000;
/// Backlight percentage in standby.
pub const OFF_PCT: u8 = 0;

const SCREEN: Size = Size { w: 480, h: 480 };

/// A recognised gesture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gesture {
    /// Released on the same key the press started on.
    Tap(u8),
    /// Held for [`LONG_PRESS_MS`] anywhere on the screen.
    LongPress,
}

struct Press {
    start_ms: u64,
    /// Key under the first touch point; `None` when the press began in a gap.
    start_key: Option<u8>,
    /// Key under the most recent touch point.
    last_key: Option<u8>,
    long_fired: bool,
    /// Began before the tracker was armed: never produces a gesture.
    swallowed: bool,
}

/// Turns polled touch samples into [`Gesture`]s.
///
/// A new tracker is not armed: a finger already down at its first sample
/// (a press that outlived a reboot) is swallowed until its release, so it
/// never yields a tap or long press.
#[derive(Default)]
pub struct PressTracker {
    press: Option<Press>,
    armed: bool,
}

impl PressTracker {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the tracker has seen its first release (or an untouched first
    /// sample) and so reports gestures.
    #[must_use]
    pub fn armed(&self) -> bool {
        self.armed
    }

    /// Feed one poll: `Some((x, y))` while a finger is down, `None` otherwise.
    ///
    /// A tap needs the press to start and end on the same key (a slide or a
    /// release in a gap cancels) and to be shorter than [`LONG_PRESS_MS`].
    /// A long press fires once, at the first sample at or past the threshold
    /// (also on release if no sample crossed it), and suppresses the tap.
    pub fn update(&mut self, touch: Option<(u16, u16)>, now_ms: u64) -> Option<Gesture> {
        match (touch, self.press.take()) {
            (None, None) => {
                self.armed = true;
                None
            }
            (Some((x, y)), None) => {
                let key = Layout::Grid4x4.key_at(x, y, SCREEN);
                self.press = Some(Press {
                    start_ms: now_ms,
                    start_key: key,
                    last_key: key,
                    // Swallowed press: neither long press nor tap may fire.
                    long_fired: !self.armed,
                    swallowed: !self.armed,
                });
                None
            }
            (Some((x, y)), Some(mut press)) => {
                press.last_key = Layout::Grid4x4.key_at(x, y, SCREEN);
                let fire = !press.long_fired && held(&press, now_ms) >= LONG_PRESS_MS;
                press.long_fired |= fire;
                self.press = Some(press);
                fire.then_some(Gesture::LongPress)
            }
            (None, Some(press)) => {
                self.armed = true;
                if press.long_fired || press.swallowed {
                    None
                } else if held(&press, now_ms) >= LONG_PRESS_MS {
                    Some(Gesture::LongPress)
                } else if press.start_key == press.last_key {
                    press.start_key.map(Gesture::Tap)
                } else {
                    None
                }
            }
        }
    }
}

fn held(press: &Press, now_ms: u64) -> u64 {
    now_ms.saturating_sub(press.start_ms)
}

/// What the firmware must do with a touch sample's press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchOutcome {
    /// The panel was dimmed or off: this touch only wakes it. The firmware must
    /// ignore every gesture of the press that began with `Wake`, including its
    /// release.
    Wake,
    /// The panel was awake: handle the touch normally.
    Pass,
}

/// Idle timer: dims the backlight after [`IDLE_DIM_MS`] without touch and
/// turns it off after [`IDLE_OFF_MS`].
pub struct Idle {
    last_touch_ms: u64,
}

impl Idle {
    #[must_use]
    pub fn new(now_ms: u64) -> Self {
        Self {
            last_touch_ms: now_ms,
        }
    }

    fn idle_ms(&self, now_ms: u64) -> u64 {
        now_ms.saturating_sub(self.last_touch_ms)
    }

    /// Register a touch and report whether it only woke a dimmed or off panel.
    pub fn on_touch(&mut self, now_ms: u64) -> TouchOutcome {
        let outcome = if self.idle_ms(now_ms) >= IDLE_DIM_MS {
            TouchOutcome::Wake
        } else {
            TouchOutcome::Pass
        };
        self.last_touch_ms = now_ms;
        outcome
    }

    /// Something other than a touch needs the panel lit (a door rings):
    /// restart the idle timer as a touch would, so the backlight is full.
    /// No [`TouchOutcome`]: the next real touch finds the panel awake and
    /// acts normally.
    pub fn keep_awake(&mut self, now_ms: u64) {
        self.last_touch_ms = now_ms;
    }

    /// Backlight percentage to show now: `full` while active, [`DIM_PCT`]
    /// after [`IDLE_DIM_MS`], [`OFF_PCT`] after [`IDLE_OFF_MS`].
    #[must_use]
    pub fn brightness(&self, now_ms: u64, full: u8) -> u8 {
        let idle = self.idle_ms(now_ms);
        if idle >= IDLE_OFF_MS {
            OFF_PCT
        } else if idle >= IDLE_DIM_MS {
            DIM_PCT
        } else {
            full
        }
    }
}
