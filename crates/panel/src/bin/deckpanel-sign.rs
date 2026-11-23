//! `deckpanel-sign <image.bin>`: print the ed25519 signature (128 lowercase
//! hex characters) over the SHA-256 of a panel firmware image.
//! `deckpanel-sign --pubkey`: print the matching public key (64 hex).
//!
//! The 32-byte seed comes as 64 hex characters from the environment variable
//! `DECKPANEL_OTA_SIGNING_KEY` (surrounding whitespace and quotes are
//! trimmed). Errors are fixed messages: the seed, or any part of it, is never
//! printed (threat model A5).

use std::fs::File;
use std::io::Read;
use std::process::ExitCode;

use deckd_panel_logic::ota::ImageHasher;
use ed25519_dalek::{Signer, SigningKey};
use zeroize::Zeroizing;

const ENV: &str = "DECKPANEL_OTA_SIGNING_KEY";
const USAGE: &str = "usage: deckpanel-sign <image.bin> | deckpanel-sign --pubkey";

fn main() -> ExitCode {
    match run() {
        Ok(hex) => {
            println!("{hex}");
            ExitCode::SUCCESS
        }
        Err(msg) => {
            eprintln!("deckpanel-sign: {msg}");
            ExitCode::FAILURE
        }
    }
}

/// Every error is a `&'static str`, so no runtime text (and so no part of
/// the seed) can reach the output.
fn run() -> Result<String, &'static str> {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let [arg] = args.as_slice() else {
        return Err(USAGE);
    };
    let key = signing_key()?;
    if arg == "--pubkey" {
        return Ok(to_hex(&key.verifying_key().to_bytes()));
    }
    let digest = hash_file(arg)?;
    Ok(to_hex(&key.sign(&digest).to_bytes()))
}

/// The env copy and the seed bytes are wiped on drop (also on every error
/// path); `SigningKey` wipes itself (`zeroize` feature of ed25519-dalek).
fn signing_key() -> Result<SigningKey, &'static str> {
    let raw = Zeroizing::new(
        std::env::var(ENV)
            .map_err(|_| "DECKPANEL_OTA_SIGNING_KEY is not set or not valid UTF-8")?,
    );
    let trimmed = raw.trim().trim_matches(|c| c == '"' || c == '\'').trim();
    let seed = parse_seed(trimmed)
        .ok_or("DECKPANEL_OTA_SIGNING_KEY is not 64 hex characters (32-byte seed)")?;
    Ok(SigningKey::from_bytes(&seed))
}

fn parse_seed(hex: &str) -> Option<Zeroizing<[u8; 32]>> {
    let (pairs, rest) = hex.as_bytes().as_chunks::<2>();
    if pairs.len() != 32 || !rest.is_empty() {
        return None;
    }
    let mut seed = Zeroizing::new([0u8; 32]);
    for (out, [hi, lo]) in seed.iter_mut().zip(pairs) {
        *out = (nibble(*hi)? << 4) | nibble(*lo)?;
    }
    Some(seed)
}

fn nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

fn hash_file(path: &std::ffi::OsStr) -> Result<[u8; 32], &'static str> {
    let mut file = File::open(path).map_err(|_| "cannot open the image file")?;
    let mut hasher = ImageHasher::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0usize;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|_| "cannot read the image file")?;
        if n == 0 {
            break;
        }
        total += n;
        hasher.update(&buf[..n]);
    }
    if total == 0 {
        return Err("the image file is empty");
    }
    Ok(hasher.finish())
}

fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(char::from(DIGITS[usize::from(b >> 4)]));
        s.push(char::from(DIGITS[usize::from(b & 0x0f)]));
    }
    s
}
