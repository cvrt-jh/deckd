//! Flash cache of the last good panel config: partition `panelcfg`
//! (`partitions.csv`, 128 KiB NVS), namespace `config`, key `toml`.
//!
//! Only a config that passed `check_panel_config` is stored, so the cache
//! always holds one the panel can render while HA is unreachable or serves a
//! broken file (threat model A2).

use std::ffi::CStr;

use anyhow::{ensure, Context as _, Result};
use deckd_panel_logic::config::MAX_CONFIG_BYTES;
use esp_idf_svc::handle::RawHandle as _;
use esp_idf_svc::nvs::{EspCustomNvsPartition, EspNvs, NvsCustom};
use esp_idf_svc::sys;

/// Partition label in `partitions.csv`.
pub const PARTITION: &str = "panelcfg";
/// NVS namespace of the cached config.
pub const NAMESPACE: &str = "config";
const NAMESPACE_C: &CStr = c"config";
/// NVS key of the cached config blob.
pub const KEY: &str = "toml";
const KEY_C: &CStr = c"toml";

/// Mount the `panelcfg` partition (esp-idf-svc erases and re-inits it when
/// it has no free pages or an older NVS format, e.g. leftover app data).
///
/// # Errors
/// Fails when the partition is missing from the partition table.
pub fn take() -> Result<EspCustomNvsPartition> {
    EspCustomNvsPartition::take(PARTITION)
        .with_context(|| format!("mount NVS partition {PARTITION}"))
}

/// The cached config, or `None` when nothing was stored yet.
///
/// # Errors
/// NVS errors, and a stored blob larger than `MAX_CONFIG_BYTES` (which
/// [`store`] never writes).
pub fn load_cached(part: &EspCustomNvsPartition) -> Result<Option<Vec<u8>>> {
    let nvs = EspNvs::<NvsCustom>::new(part.clone(), NAMESPACE, true)
        .with_context(|| format!("open NVS {PARTITION}/{NAMESPACE}"))?;
    let Some(len) = nvs
        .blob_len(KEY)
        .with_context(|| format!("read NVS {PARTITION}/{NAMESPACE}/{KEY} length"))?
    else {
        return Ok(None);
    };
    ensure!(
        len <= MAX_CONFIG_BYTES,
        "cached config is {len} bytes, over the {MAX_CONFIG_BYTES} byte limit"
    );
    let mut buf = vec![0u8; len];
    let got = nvs
        .get_blob(KEY, &mut buf)
        .with_context(|| format!("read NVS {PARTITION}/{NAMESPACE}/{KEY}"))?
        .map(<[u8]>::len);
    Ok(got.map(|n| {
        buf.truncate(n);
        buf
    }))
}

/// Replace the cached config.
///
/// Calls `nvs_set_blob` directly instead of `EspNvs::set_blob`, which
/// erases the key first: NVS writes the new blob and only then drops the
/// old one, so a power loss mid-write leaves the previous config in place.
/// That needs free room for both copies, which `MAX_CONFIG_BYTES` (32 KiB)
/// in the 128 KiB partition leaves.
///
/// # Errors
/// A config over `MAX_CONFIG_BYTES`, and NVS errors.
pub fn store(part: &EspCustomNvsPartition, bytes: &[u8]) -> Result<()> {
    ensure!(
        bytes.len() <= MAX_CONFIG_BYTES,
        "config is {} bytes, over the {MAX_CONFIG_BYTES} byte limit",
        bytes.len()
    );
    let handle = WriteHandle::open(part)?;
    // SAFETY: `handle.0` is an open read-write handle; key and data are
    // valid for the call, `bytes.len()` is the data length.
    sys::esp!(unsafe {
        sys::nvs_set_blob(handle.0, KEY_C.as_ptr(), bytes.as_ptr().cast(), bytes.len())
    })
    .with_context(|| format!("write NVS {PARTITION}/{NAMESPACE}/{KEY}"))?;
    // SAFETY: as above.
    sys::esp!(unsafe { sys::nvs_commit(handle.0) })
        .with_context(|| format!("commit NVS {PARTITION}/{NAMESPACE}"))?;
    Ok(())
}

/// A read-write NVS handle on `panelcfg/config`, closed on drop.
struct WriteHandle(sys::nvs_handle_t);

impl WriteHandle {
    /// Open the namespace on the mounted `part`; the caller keeps `part`
    /// (and with it the mount) alive while the handle is in use.
    fn open(part: &EspCustomNvsPartition) -> Result<Self> {
        let mut handle: sys::nvs_handle_t = 0;
        // SAFETY: `part.handle()` is the NUL-terminated label of the mounted
        // partition, owned by `part`; the namespace is a NUL-terminated
        // static; `handle` is a valid out pointer.
        sys::esp!(unsafe {
            sys::nvs_open_from_partition(
                part.handle().cast(),
                NAMESPACE_C.as_ptr(),
                sys::nvs_open_mode_t_NVS_READWRITE,
                &raw mut handle,
            )
        })
        .with_context(|| format!("open NVS {PARTITION}/{NAMESPACE} for writing"))?;
        Ok(Self(handle))
    }
}

impl Drop for WriteHandle {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by `open` and is closed only here.
        unsafe { sys::nvs_close(self.0) };
    }
}
