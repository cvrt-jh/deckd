//! `read_capped` allocates its buffer once and never regrows it, so the
//! panel never asks the heap for a doubled (64 KiB) config buffer.
//!
//! A test binary of its own: the counting allocator sees every allocation of
//! the process, so no other test may run beside this one.

use std::alloc::System;

use deckd_panel_logic::config::MAX_CONFIG_BYTES;
use deckd_panel_logic::fetch::{read_capped, CappedReadError};
use stats_alloc::{Region, StatsAlloc, INSTRUMENTED_SYSTEM};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

#[test]
fn one_buffer_for_any_body_size() {
    let body = vec![b'x'; MAX_CONFIG_BYTES * 3];
    for len in [10, MAX_CONFIG_BYTES, MAX_CONFIG_BYTES * 3] {
        let mut pos = 0;
        let region = Region::new(GLOBAL);
        let got = read_capped(
            |buf: &mut [u8]| -> Result<usize, ()> {
                let n = buf.len().min(700).min(len - pos);
                buf[..n].copy_from_slice(&body[pos..pos + n]);
                pos += n;
                Ok(n)
            },
            None,
        );
        let stats = region.change();
        match got {
            Ok(bytes) => assert_eq!(bytes.len(), len),
            Err(err) => {
                assert!(
                    matches!(err, CappedReadError::TooLarge),
                    "{len} bytes: TooLarge"
                );
                assert!(len > MAX_CONFIG_BYTES);
            }
        }
        assert_eq!(stats.allocations, 1, "{len} bytes: one buffer");
        assert_eq!(stats.reallocations, 0, "{len} bytes: never regrown");
        assert_eq!(
            stats.bytes_allocated,
            MAX_CONFIG_BYTES + 1,
            "{len} bytes: cap + 1"
        );
    }
}
