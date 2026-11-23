//! OTA signature and version check (threat model A3, A9).

use deckd_panel_logic::config::PanelError;
use deckd_panel_logic::ota::{accept_version, verify, ImageHasher};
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
