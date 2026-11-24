//! ESP-IDF environment, the git short sha for the boot log, and the OTA
//! public key from `ota-pubkey.hex` as a Rust constant.

use std::path::Path;
use std::process::{Command, ExitCode};

/// ESP-IDF cfgs that `esp_idf_sys::esp_app_desc!()` tests; the macro
/// expands in this crate, and `sysenv::output` sets them here, but they
/// must also be declared for the `unexpected_cfgs` check.
const APP_DESC_CFGS: [&str; 10] = [
    "esp_idf_app_compile_time_date",
    "esp_idf_app_reproducible_build",
    "esp_idf_version_patch_at_least_5_1_7",
    "esp_idf_version_patch_at_least_5_2_3",
    "esp_idf_version_patch_at_least_5_3_2",
    "esp_idf_version_at_least_5_3_2",
    "esp_idf_version_at_least_5_4_0",
    "esp_idf_version_at_least_6_1_0",
    "esp_idf_idf_target_linux",
    "esp_idf_app_build_type_pure_ram_app",
];

fn main() -> ExitCode {
    embuild::espidf::sysenv::output();
    for cfg in APP_DESC_CFGS {
        println!("cargo::rustc-check-cfg=cfg({cfg})");
    }
    git_sha();
    match ota_pubkey() {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            println!("cargo::error={msg}");
            ExitCode::FAILURE
        }
    }
}

/// `DECKPANEL_GIT_SHA`: short sha of HEAD, `-dirty` with uncommitted
/// changes, `unknown` outside a git checkout.
fn git_sha() {
    let git = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    let sha = match git(&["rev-parse", "--short", "HEAD"]) {
        Some(sha) if !sha.is_empty() => {
            let dirty = git(&["status", "--porcelain", "--untracked-files=no"])
                .is_some_and(|status| !status.is_empty());
            if dirty {
                format!("{sha}-dirty")
            } else {
                sha
            }
        }
        _ => "unknown".to_owned(),
    };
    println!("cargo::rustc-env=DECKPANEL_GIT_SHA={sha}");
    if let Some(dir) = git(&["rev-parse", "--absolute-git-dir"]) {
        for file in ["HEAD", "index"] {
            println!("cargo::rerun-if-changed={dir}/{file}");
        }
    }
}

/// Writes `$OUT_DIR/ota_pubkey.rs` with `OTA_PUBKEY: [u8; 32]`; a key file
/// that is not exactly 64 hex characters fails the build.
fn ota_pubkey() -> Result<(), String> {
    println!("cargo::rerun-if-changed=ota-pubkey.hex");
    let text = std::fs::read_to_string("ota-pubkey.hex")
        .map_err(|err| format!("read ota-pubkey.hex: {err}"))?;
    let hex = text.trim();
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("ota-pubkey.hex is not 64 hex characters".to_owned());
    }
    let mut bytes = Vec::with_capacity(32);
    for i in (0..64).step_by(2) {
        let pair = hex.get(i..i + 2).ok_or("ota-pubkey.hex: bad hex")?;
        let byte = u8::from_str_radix(pair, 16).map_err(|err| format!("ota-pubkey.hex: {err}"))?;
        bytes.push(format!("{byte:#04x}"));
    }
    let out = std::env::var("OUT_DIR").map_err(|err| format!("OUT_DIR: {err}"))?;
    let code = format!(
        "/// ed25519 public key OTA images must be signed for (`ota-pubkey.hex`).\n\
         pub const OTA_PUBKEY: [u8; 32] = [{}];\n",
        bytes.join(", ")
    );
    std::fs::write(Path::new(&out).join("ota_pubkey.rs"), code)
        .map_err(|err| format!("write ota_pubkey.rs: {err}"))
}
