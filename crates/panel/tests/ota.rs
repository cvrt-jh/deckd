//! OTA signature and version check (threat model A3, A9).

use deckd_panel_logic::config::PanelError;
use deckd_panel_logic::ota::{
    accept_version, check_upload, image_version, verify, ImageHasher, ImageHead, Reject,
    UploadHeaders, IMAGE_HEAD_LEN,
};
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};

/// Test-only seeds, unrelated to the real signing key.
const TEST_SEED: [u8; 32] = [0x42; 32];
const OTHER_SEED: [u8; 32] = [0x17; 32];

fn image() -> Vec<u8> {
    (0..100_000u32)
        .map(|i| u8::try_from(i % 251).expect("below 256"))
        .collect()
}

fn digest(bytes: &[u8]) -> [u8; 32] {
    let mut h = ImageHasher::new();
    h.update(bytes);
    h.finish()
}

fn sign(seed: &[u8; 32], digest: &[u8; 32]) -> [u8; 64] {
    SigningKey::from_bytes(seed).sign(digest).to_bytes()
}

fn pubkey(seed: &[u8; 32]) -> [u8; 32] {
    SigningKey::from_bytes(seed).verifying_key().to_bytes()
}

#[test]
fn valid_signature_accepted() {
    let d = digest(&image());
    assert_eq!(
        verify(&d, &sign(&TEST_SEED, &d), &pubkey(&TEST_SEED)),
        Ok(())
    );
}

#[test]
fn tampered_image_rejected() {
    let img = image();
    let d = digest(&img);
    let sig = sign(&TEST_SEED, &d);
    let mut bad = img.clone();
    bad[50_000] ^= 0x01;
    assert_eq!(
        verify(&digest(&bad), &sig, &pubkey(&TEST_SEED)),
        Err(PanelError::Signature)
    );
    let mut bad_sig = sig;
    bad_sig[10] ^= 0x01;
    assert_eq!(
        verify(&d, &bad_sig, &pubkey(&TEST_SEED)),
        Err(PanelError::Signature)
    );
}

#[test]
fn wrong_key_rejected() {
    let d = digest(&image());
    let sig = sign(&OTHER_SEED, &d);
    assert_eq!(
        verify(&d, &sig, &pubkey(&TEST_SEED)),
        Err(PanelError::Signature)
    );
    // A public key that is not a valid point, or a weak one, is rejected too.
    assert_eq!(verify(&d, &sig, &[0u8; 32]), Err(PanelError::Signature));
    assert_eq!(verify(&d, &sig, &[0xff; 32]), Err(PanelError::Signature));
}

#[test]
fn identity_key_rejected() {
    // Identity point as public key, R = identity, s = 0: the non-strict
    // equation [s]B = R + [k]A holds for every message, so only a strict
    // check (weak key rejection) refuses it.
    let mut pubkey = [0u8; 32];
    pubkey[0] = 1;
    let mut sig = [0u8; 64];
    sig[0] = 1;
    for d in [[0u8; 32], digest(&image())] {
        assert_eq!(verify(&d, &sig, &pubkey), Err(PanelError::Signature));
    }
}

#[test]
fn hasher_matches_one_shot() {
    let img = image();
    let mut h = ImageHasher::new();
    for chunk in img.chunks(4096 + 7) {
        h.update(chunk);
    }
    let streamed = h.finish();
    let one_shot: [u8; 32] = Sha256::digest(&img).into();
    assert_eq!(streamed, one_shot);
    // Known answer: SHA-256 of the empty input starts e3b0c442.
    let empty = ImageHasher::new().finish();
    assert_eq!(empty[..4], [0xe3, 0xb0, 0xc4, 0x42]);
}

#[test]
fn older_version_rejected() {
    assert!(!accept_version("0.2.0", "0.1.9"));
    assert!(!accept_version("1.0.0", "0.9.99"));
    assert!(!accept_version("0.2.10", "0.2.9"));
}

#[test]
fn same_version_rejected() {
    assert!(!accept_version("0.2.0", "0.2.0"));
}

#[test]
fn newer_version_accepted() {
    assert!(accept_version("0.2.0", "0.2.1"));
    assert!(accept_version("0.2.9", "0.2.10"));
    assert!(accept_version("0.9.9", "1.0.0"));
    assert!(accept_version("0.1.9", "0.2.0"));
}

#[test]
fn unparseable_version_rejected() {
    for bad in [
        "0.2",
        "",
        "v1.0.0",
        "1.0.0-rc1",
        "1.0.0+build",
        "1..0",
        "1.0.0.0",
        " 1.0.0",
        "1.0.x",
        "+1.0.0",
        "99999999999999999999.0.0",
    ] {
        assert!(!accept_version("0.1.0", bad), "candidate {bad:?}");
        assert!(!accept_version(bad, "9.9.9"), "running {bad:?}");
    }
}

/// An app image start: magic 0xE9, the descriptor at 32 with its magic word
/// and `version` at 48.
fn head_with_version(version: &[u8]) -> Vec<u8> {
    let mut head = vec![0u8; 300];
    head[0] = 0xE9;
    head[32..36].copy_from_slice(&0xABCD_5432u32.to_le_bytes());
    head[48..48 + version.len()].copy_from_slice(version);
    head
}

#[test]
fn image_version_read_from_descriptor() {
    let head = head_with_version(b"0.2.1");
    assert_eq!(image_version(&head), Some("0.2.1"));
    assert_eq!(image_version(&head[..IMAGE_HEAD_LEN]), Some("0.2.1"));
}

/// Known answer: the first 80 bytes (hex) of a real `espflash save-image
/// --chip esp32s3 --flash-size 16mb` output of this firmware, version 0.2.0.
#[test]
fn image_version_of_real_image() {
    let hex = include_str!("fixtures/app-image-head-0.2.0.hex").trim();
    let head: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("hex"))
        .collect();
    assert_eq!(head.len(), IMAGE_HEAD_LEN);
    assert_eq!(image_version(&head), Some("0.2.0"));
    let mut streamed = ImageHead::new();
    for byte in head.chunks(1) {
        streamed.feed(byte);
    }
    assert_eq!(streamed.version(), Some("0.2.0"));
}

#[test]
fn image_version_fails_closed() {
    let good = head_with_version(b"0.2.1");
    assert_eq!(image_version(&good[..IMAGE_HEAD_LEN - 1]), None, "short");
    assert_eq!(image_version(&[]), None, "empty");
    let mut bad = good.clone();
    bad[0] = 0xE8;
    assert_eq!(image_version(&bad), None, "image magic");
    let mut bad = good.clone();
    bad[33] ^= 1;
    assert_eq!(image_version(&bad), None, "descriptor magic");
    assert_eq!(
        image_version(&head_with_version(b"")),
        None,
        "empty version"
    );
    assert_eq!(
        image_version(&head_with_version(&[b'9'; 32])),
        None,
        "no NUL in the field"
    );
    assert_eq!(
        image_version(&head_with_version(&[0xFF, 0xFE])),
        None,
        "not UTF-8"
    );
    // The longest version that fits: 31 bytes plus NUL.
    assert_eq!(
        image_version(&head_with_version(&[b'1'; 31])),
        Some("1111111111111111111111111111111")
    );
}

#[test]
fn image_head_collects_across_chunks() {
    let full = head_with_version(b"1.2.3");
    for chunk in [1, 7, 31, 80, 4096] {
        let mut head = ImageHead::new();
        assert_eq!(head.version(), None);
        for part in full.chunks(chunk) {
            head.feed(part);
        }
        assert_eq!(head.version(), Some("1.2.3"), "chunk {chunk}");
    }
    let mut short = ImageHead::new();
    short.feed(&full[..IMAGE_HEAD_LEN - 1]);
    assert_eq!(short.version(), None);
    // Bytes after the head never overwrite it.
    let mut head = ImageHead::new();
    head.feed(&full[..IMAGE_HEAD_LEN]);
    head.feed(&[0u8; 100]);
    assert_eq!(head.version(), Some("1.2.3"));
}

const SLOT: usize = 0x7E_0000;
const SIG_HEX: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff\
                       00112233445566778899AABBCCDDEEFF00112233445566778899AABBCCDDEEFF";

fn headers<'a>(len: Option<&'a str>, sig: Option<&'a str>) -> UploadHeaders<'a> {
    UploadHeaders {
        content_length: len,
        transfer_encoding: false,
        signature: sig,
    }
}

#[test]
fn upload_accepted_up_to_slot_size() {
    let slot = SLOT.to_string();
    let up = check_upload(&headers(Some(&slot), Some(SIG_HEX)), SLOT).expect("accepted");
    assert_eq!(up.len, SLOT);
    assert_eq!(up.signature[..2], [0x00, 0x11]);
    // Upper-case hex in the second half.
    assert_eq!(up.signature[42..44], [0xAA, 0xBB]);
    assert_eq!(up.signature[63], 0xFF);
    let min = IMAGE_HEAD_LEN.to_string();
    assert!(check_upload(&headers(Some(&min), Some(SIG_HEX)), SLOT).is_ok());
}

#[test]
fn upload_over_slot_rejected() {
    let over = (SLOT + 1).to_string();
    assert_eq!(
        check_upload(&headers(Some(&over), Some(SIG_HEX)), SLOT),
        Err(Reject::TooLarge)
    );
    assert_eq!(
        check_upload(&headers(Some("10485760"), Some(SIG_HEX)), SLOT),
        Err(Reject::TooLarge)
    );
    assert_eq!(
        check_upload(&headers(Some("9999999999999999999"), Some(SIG_HEX)), SLOT),
        Err(Reject::TooLarge)
    );
    assert_eq!(Reject::TooLarge.status(), 413);
}

#[test]
fn upload_without_valid_length_rejected() {
    let short = (IMAGE_HEAD_LEN - 1).to_string();
    for bad in [
        None,
        Some(""),
        Some("0"),
        Some(short.as_str()),
        Some("-1"),
        Some("+100000"),
        Some("1e6"),
        Some("0x1000"),
        Some("100 000"),
        Some("99999999999999999999"),
    ] {
        assert_eq!(
            check_upload(&headers(bad, Some(SIG_HEX)), SLOT),
            Err(Reject::Length),
            "{bad:?}"
        );
    }
    let chunked = UploadHeaders {
        content_length: Some("100000"),
        transfer_encoding: true,
        signature: Some(SIG_HEX),
    };
    assert_eq!(check_upload(&chunked, SLOT), Err(Reject::Length));
}

#[test]
fn upload_without_valid_signature_header_rejected() {
    let odd = &SIG_HEX[..127];
    let long = format!("{SIG_HEX}00");
    let not_hex = format!("{}zz", &SIG_HEX[..126]);
    for bad in [
        None,
        Some(""),
        Some(odd),
        Some(long.as_str()),
        Some(not_hex.as_str()),
    ] {
        assert_eq!(
            check_upload(&headers(Some("100000"), bad), SLOT),
            Err(Reject::SignatureHeader),
            "{bad:?}"
        );
    }
}

#[test]
fn reject_statuses_and_bodies_are_fixed() {
    let all = [
        (Reject::Pending, 503),
        (Reject::Busy, 409),
        (Reject::Length, 400),
        (Reject::TooLarge, 413),
        (Reject::SignatureHeader, 400),
        (Reject::Signature, 400),
        (Reject::Version, 400),
        (Reject::Image, 400),
        (Reject::Timeout, 408),
        (Reject::Internal, 500),
    ];
    for (reject, status) in all {
        assert_eq!(reject.status(), status, "{reject:?}");
        let line = reject.status_line().to_str().expect("ASCII");
        assert!(line.starts_with(&status.to_string()), "{reject:?}: {line}");
        assert!(reject.body().starts_with("ota: "), "{reject:?}");
    }
}
