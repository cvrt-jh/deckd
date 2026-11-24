//! Stack high-water marks, logged once per minute at INFO, so the fixed
//! thread stacks can be checked against real use.

use std::ffi::CStr;
use std::time::{Duration, Instant};

use esp_idf_svc::sys;

/// Logs the calling task's stack high-water mark at most once per
/// [`StackWatch::INTERVAL`]; the first call logs at once.
pub struct StackWatch {
    name: &'static str,
    last: Option<Instant>,
}

impl StackWatch {
    /// How often a mark is logged.
    pub const INTERVAL: Duration = Duration::from_secs(60);

    /// A watch for the task that calls [`StackWatch::tick`].
    pub const fn new(name: &'static str) -> Self {
        Self { name, last: None }
    }

    /// Log the calling task's mark if the interval has passed.
    pub fn tick(&mut self) {
        if self.due() {
            // SAFETY: a null handle queries the calling task.
            let free = unsafe { sys::uxTaskGetStackHighWaterMark(std::ptr::null_mut()) };
            log::info!("stack: {} min free {free} bytes", self.name);
        }
    }

    /// Log the mark of the `FreeRTOS` task named `task` (for a task that runs
    /// no Rust loop of ours) if the interval has passed. The caller must
    /// keep that task alive for the call.
    pub fn tick_task(&mut self, task: &CStr) {
        if !self.due() {
            return;
        }
        // SAFETY: `task` is NUL-terminated; the lookup only reads the task
        // list.
        let handle = unsafe { sys::xTaskGetHandle(task.as_ptr()) };
        if handle.is_null() {
            log::info!("stack: {} not running", self.name);
            return;
        }
        // SAFETY: `handle` was just returned for a live task, which the
        // caller keeps alive.
        let free = unsafe { sys::uxTaskGetStackHighWaterMark(handle) };
        log::info!("stack: {} min free {free} bytes", self.name);
    }

    fn due(&mut self) -> bool {
        let due = self.last.is_none_or(|at| at.elapsed() >= Self::INTERVAL);
        if due {
            self.last = Some(Instant::now());
        }
        due
    }
}
