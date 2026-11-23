//! `deckpanel-sign` never prints the signing seed (threat model A5).

use std::path::PathBuf;
use std::process::{Command, Output};

use deckd_panel_logic::ota::{verify, ImageHasher};
use ed25519_dalek::SigningKey;

const BIN: &str = env!("CARGO_BIN_EXE_deckpanel-sign");
const ENV: &str = "DECKPANEL_OTA_SIGNING_KEY";
/// Test-only seed, unrelated to the real signing key.
const SEED_HEX: &str = "5a5b5c5d5e5f606162636465666768696a6b6c6d6e6f70717273747576777879";

fn seed() -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&SEED_HEX[i * 2..i * 2 + 2], 16).expect("hex");
    }
    out
}

fn run(seed: Option<&str>, args: &[&str]) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).env_remove(ENV);
    if let Some(s) = seed {
        cmd.env(ENV, s);
    }
    cmd.output().expect("run deckpanel-sign")
}

fn all_output(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// No 8-character piece of `secret` appears in `text` (case-insensitive).
fn assert_no_piece(text: &str, secret: &str) {
    let text = text.to_ascii_lowercase();
    let chars: Vec<char> = secret.to_ascii_lowercase().chars().collect();
    for w in chars.windows(8) {
        let piece: String = w.iter().collect();
        assert!(
            !text.contains(&piece),
            "output contains seed piece {piece:?}"
        );
    }
}

fn image_file(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let bytes: Vec<u8> = (0..20_000u32)
        .map(|i| u8::try_from(i % 253).expect("below 256"))
        .collect();
    std::fs::write(&path, bytes).expect("write test image");
    path
}

#[test]
fn sign_never_prints_key() {
    let img = image_file("sign-never-prints.bin");
    let img = img.to_str().expect("utf-8 path");
    let missing = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("does-not-exist.bin");
    let missing = missing.to_str().expect("utf-8 path");

    let bad_seeds = [
        "SECRETMARKER-not-hex-at-all-0123456789".to_string(),
        format!("{}zz", &SEED_HEX[..62]),
        SEED_HEX[..63].to_string(),
        format!("{SEED_HEX}00"),
    ];
    for bad in &bad_seeds {
        let out = run(Some(bad), &[img]);
        assert_eq!(out.status.code(), Some(1), "bad seed must fail");
        assert!(out.stdout.is_empty(), "nothing on stdout on error");
        let text = all_output(&out);
        assert!(!text.is_empty(), "an error message is printed");
        assert!(!text.contains(bad.as_str()));
        assert_no_piece(&text, bad);
    }

    // Valid seed, missing image file.
    let out = run(Some(SEED_HEX), &[missing]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(out.stdout, b"");
    assert_no_piece(&all_output(&out), SEED_HEX);

    // Valid seed, wrong arguments.
    for args in [&[][..], &[img, img][..]] {
        let out = run(Some(SEED_HEX), args);
        assert_eq!(out.status.code(), Some(1));
        assert_no_piece(&all_output(&out), SEED_HEX);
    }

    // No seed at all.
    let out = run(None, &[img]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(out.stdout, b"");
}

#[test]
fn sign_rejects_empty_image() {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("sign-empty.bin");
    std::fs::write(&path, b"").expect("write empty image");
    let out = run(Some(SEED_HEX), &[path.to_str().expect("path")]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(out.stdout, b"");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("empty"), "stderr: {stderr}");
    assert_no_piece(&stderr, SEED_HEX);
}

#[test]
fn sign_prints_only_the_signature() {
    let path = image_file("sign-ok.bin");
    let out = run(
        Some(&format!("  \"{SEED_HEX}\"\n")),
        &[path.to_str().expect("path")],
    );
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stderr, b"");
    let stdout = String::from_utf8(out.stdout).expect("utf-8");
    let hex = stdout.strip_suffix('\n').expect("trailing newline");
    assert_eq!(hex.len(), 128);
    assert!(hex.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')));
    assert!(!stdout.contains(SEED_HEX));

    let mut sig = [0u8; 64];
    for (i, b) in sig.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).expect("hex");
    }
    let mut h = ImageHasher::new();
    h.update(&std::fs::read(&path).expect("read image"));
    let pubkey = SigningKey::from_bytes(&seed()).verifying_key().to_bytes();
    assert_eq!(verify(&h.finish(), &sig, &pubkey), Ok(()));
}

#[test]
fn pubkey_prints_public_key() {
    let out = run(Some(&SEED_HEX.to_ascii_uppercase()), &["--pubkey"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stderr, b"");
    let stdout = String::from_utf8(out.stdout).expect("utf-8");
    let expected: String = SigningKey::from_bytes(&seed())
        .verifying_key()
        .to_bytes()
        .iter()
        .flat_map(|b| {
            let hex = |n: u8| char::from_digit(u32::from(n), 16).expect("nibble");
            [hex(b >> 4), hex(b & 0x0f)]
        })
        .collect();
    assert_eq!(stdout, format!("{expected}\n"));
    assert_no_piece(&stdout, SEED_HEX);
}
