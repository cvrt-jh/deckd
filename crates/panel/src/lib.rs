//! Host-testable logic of the deckd panel firmware. The firmware crate
//! (`firmware/esp32-s3`, built for xtensa) calls into this crate; everything
//! here runs and is tested on the host.

pub mod banner;
pub mod blink;
pub mod config;
pub mod fetch;
pub mod frame;
pub mod ha;
pub mod hw;
pub mod input;
pub mod net;
pub mod ota;
pub mod state;
