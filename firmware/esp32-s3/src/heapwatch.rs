//! Heap watch: a global allocator that remembers the largest single Rust
//! allocation, the boot budget check and the heap figures of a long-press
//! reload, so the device log proves the memory budget.
//!
//! PSRAM is tight: of the 8 MB, the XIP copy of the app (code and rodata,
//! mostly the two embedded font weights) takes about 7 MB and the two
//! framebuffers 900 KiB, so the heap pool is small. Everything a render
//! needs is therefore allocated once at init; at runtime no Rust allocation
//! should exceed [`MAX_RUNTIME_ALLOC`].
//!
//! Only Rust allocations are counted; ESP-IDF's own (HTTP client, NVS,
//! lwIP, Wi-Fi) go to `malloc` directly and show only in the free and
//! largest-block figures.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use esp_idf_svc::sys;

/// Free heap (internal plus PSRAM) the firmware keeps after init.
pub const MIN_FREE_AFTER_INIT: usize = 512 * 1024;
/// Largest free PSRAM block the firmware keeps after init.
pub const MIN_PSRAM_BLOCK_AFTER_INIT: usize = 128 * 1024;
/// Largest single allocation a runtime path (render, reload) may make.
pub const MAX_RUNTIME_ALLOC: usize = 64 * 1024;

/// Largest allocation (or reallocation target) since the last
/// [`take_largest`].
static LARGEST: AtomicUsize = AtomicUsize::new(0);

/// Raise [`LARGEST`] to `size`. A compare-exchange loop rather than
/// `fetch_max`: the esp 1.93 toolchain fails on `atomicrmw umax` for
/// xtensa ("Undefined temporary symbol").
fn note(size: usize) {
    let mut seen = LARGEST.load(Ordering::Relaxed);
    while size > seen {
        match LARGEST.compare_exchange_weak(seen, size, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(now) => seen = now,
        }
    }
}

/// `System` plus a running maximum of the requested sizes.
pub struct Tracking;

// SAFETY: every method forwards its arguments unchanged to `System`, which
// implements `GlobalAlloc` correctly; the only addition is an atomic max on
// a static, which neither allocates nor unwinds.
unsafe impl GlobalAlloc for Tracking {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note(layout.size());
        // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract for
        // `layout`, which `System` receives unchanged.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note(layout.size());
        // SAFETY: as in `alloc`.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from this allocator, which is `System`, with
        // `layout` (the caller's contract).
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note(new_size);
        // SAFETY: as in `dealloc`; `new_size` meets the caller's contract.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Tracking = Tracking;

/// The largest Rust allocation since the last call (or boot), and reset.
pub fn take_largest() -> usize {
    LARGEST.swap(0, Ordering::Relaxed)
}

/// Heap figures in bytes.
#[derive(Debug, Clone, Copy)]
pub struct Heap {
    /// Free byte-addressable heap, internal plus PSRAM.
    pub free: usize,
    /// Free internal RAM.
    pub internal: usize,
    /// Free PSRAM.
    pub psram: usize,
    /// Largest free PSRAM block.
    pub psram_block: usize,
}

impl Heap {
    /// The figures now.
    pub fn now() -> Self {
        // SAFETY: plain queries of the heap allocator.
        unsafe {
            Self {
                free: sys::heap_caps_get_free_size(sys::MALLOC_CAP_8BIT),
                internal: sys::heap_caps_get_free_size(sys::MALLOC_CAP_INTERNAL),
                psram: sys::heap_caps_get_free_size(sys::MALLOC_CAP_SPIRAM),
                psram_block: sys::heap_caps_get_largest_free_block(sys::MALLOC_CAP_SPIRAM),
            }
        }
    }
}

/// Log the PSRAM the heap sees at boot (before anything is allocated).
pub fn log_psram() {
    // SAFETY: plain queries of the heap allocator.
    let (total, free) = unsafe {
        (
            sys::heap_caps_get_total_size(sys::MALLOC_CAP_SPIRAM),
            sys::heap_caps_get_free_size(sys::MALLOC_CAP_SPIRAM),
        )
    };
    if total == 0 {
        log::error!("psram: none found (heap_caps MALLOC_CAP_SPIRAM total 0)");
    } else {
        log::info!("psram: {total} bytes in heap, {free} free");
    }
}

/// Check the heap against the budget once everything is up: info when it
/// holds, error with the numbers when it does not.
pub fn check_after_init() {
    let heap = Heap::now();
    let largest = take_largest();
    let figures = format!(
        "{} bytes free (internal {}, PSRAM {}), largest PSRAM block {}, largest Rust \
         allocation so far {largest}",
        heap.free, heap.internal, heap.psram, heap.psram_block
    );
    if heap.free >= MIN_FREE_AFTER_INIT && heap.psram_block >= MIN_PSRAM_BLOCK_AFTER_INIT {
        log::info!("heap after init: {figures}");
    } else {
        log::error!(
            "heap after init: budget missed (needs {MIN_FREE_AFTER_INIT} free and a \
             {MIN_PSRAM_BLOCK_AFTER_INIT} byte PSRAM block): {figures}"
        );
    }
}

/// Heap figures over a stretch of work (a long-press reload): the largest
/// Rust allocation and the lowest free heap in between.
pub struct Window {
    /// The local minimum monitor was started (it cannot nest).
    monitoring: bool,
}

impl Window {
    /// Reset the largest-allocation mark and start the local minimum.
    pub fn start() -> Self {
        take_largest();
        // SAFETY: plain call into the heap allocator.
        let started = sys::esp!(unsafe { sys::heap_caps_monitor_local_minimum_free_size_start() });
        if let Err(err) = &started {
            log::warn!("heap: local minimum monitor not started: {err}");
        }
        Self {
            monitoring: started.is_ok(),
        }
    }

    /// Log what happened since [`Window::start`] under `what`; an
    /// allocation over [`MAX_RUNTIME_ALLOC`] is logged as an error.
    pub fn finish(self, what: &str) {
        let largest = take_largest();
        let min_free = if self.monitoring {
            // SAFETY: plain queries of the heap allocator; the monitor was
            // started by `start`.
            let min = unsafe { sys::heap_caps_get_minimum_free_size(sys::MALLOC_CAP_8BIT) };
            // SAFETY: as above.
            if let Err(err) =
                sys::esp!(unsafe { sys::heap_caps_monitor_local_minimum_free_size_stop() })
            {
                log::warn!("heap: local minimum monitor not stopped: {err}");
            }
            min.to_string()
        } else {
            "unknown".to_string()
        };
        let heap = Heap::now();
        let figures = format!(
            "largest Rust allocation {largest} bytes (limit {MAX_RUNTIME_ALLOC}), min free \
             {min_free}, now {} free, largest PSRAM block {}",
            heap.free, heap.psram_block
        );
        if largest > MAX_RUNTIME_ALLOC {
            log::error!("heap: {what}: over the limit: {figures}");
        } else {
            log::info!("heap: {what}: {figures}");
        }
    }
}
