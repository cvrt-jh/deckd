//! Host-testable logic of the deckd panel firmware. The firmware crate
//! (`firmware/esp32-s3`, built for xtensa) calls into this crate; everything
//! here runs and is tested on the host.

pub mod config;
pub mod hw;
