//! Config URL and capped body reader (threat model A1, A2).

use std::cell::Cell;

use deckd_panel_logic::config::{PanelError, MAX_CONFIG_BYTES};
use deckd_panel_logic::fetch::{
    config_url, read_capped, read_capped_to, CappedReadError, READ_CHUNK,
};

/// A reader over `body` that hands out at most `step` bytes per call and
/// counts its calls.
fn reader<'a>(
    body: &'a [u8],
    step: usize,
    calls: &'a Cell<usize>,
) -> impl FnMut(&mut [u8]) -> Result<usize, ()> + 'a {
    let mut pos = 0;
    move |buf: &mut [u8]| {
        calls.set(calls.get() + 1);
        let n = buf.len().min(step).min(body.len() - pos);
        buf[..n].copy_from_slice(&body[pos..pos + n]);
        pos += n;
        Ok(n)
    }
}

#[test]
fn config_url_uses_origin_and_panel_name() {
    assert_eq!(
        config_url("http://10.0.9.11:8123", "jh-desk").as_deref(),
        Ok("http://10.0.9.11:8123/local/deckpanel/jh-desk.toml")
    );
    // Trailing slash and path are dropped, default ports normalized.
    assert_eq!(
        config_url("http://ha.local/some/path/", "p1").as_deref(),
        Ok("http://ha.local:80/local/deckpanel/p1.toml")
    );
}

#[test]
fn config_url_rejects_bad_ha_url() {
    for url in ["", "ftp://ha", "http://user@ha:8123", "not a url"] {
        assert_eq!(config_url(url, "jh-desk"), Err(PanelError::HaUrl), "{url}");
    }
}

#[test]
fn config_url_rejects_panel_names_that_change_the_path() {
    for name in [
        "",
        "../secrets",
        "a/b",
        "a?x=1",
        "a#f",
        "Upper",
        "-lead",
        "a b",
        "a%2f",
        "x@evil",
        &"a".repeat(32),
    ] {
        assert_eq!(
            config_url("http://10.0.9.11:8123", name),
            Err(PanelError::PanelName),
            "{name}"
        );
    }
    assert!(config_url("http://10.0.9.11:8123", &"a".repeat(31)).is_ok());
}

#[test]
fn reads_body_at_cap() {
    let body = vec![b'x'; MAX_CONFIG_BYTES];
    let calls = Cell::new(0);
    let got = read_capped(reader(&body, 700, &calls)).map_err(|_| "read failed");
    assert_eq!(got.map(|b| b.len()), Ok(MAX_CONFIG_BYTES));
}

#[test]
fn rejects_one_byte_over_cap() {
    let body = vec![b'x'; MAX_CONFIG_BYTES + 1];
    let calls = Cell::new(0);
    assert_eq!(
        read_capped(reader(&body, READ_CHUNK, &calls)),
        Err(CappedReadError::TooLarge)
    );
}

#[test]
fn endless_body_stops_right_after_cap() {
    // A server that never ends the body (or lies in Content-Length): the
    // reader is asked only until one byte past the cap.
    let calls = Cell::new(0);
    let mut endless = |buf: &mut [u8]| -> Result<usize, ()> {
        calls.set(calls.get() + 1);
        buf.fill(b'y');
        Ok(buf.len())
    };
    assert_eq!(read_capped(&mut endless), Err(CappedReadError::TooLarge));
    assert_eq!(calls.get(), MAX_CONFIG_BYTES / READ_CHUNK + 1);
}

#[test]
fn never_asks_past_cap_plus_one() {
    let calls = Cell::new(0);
    let largest = Cell::new(0);
    let total = Cell::new(0);
    let result = read_capped_to(
        |buf: &mut [u8]| -> Result<usize, ()> {
            calls.set(calls.get() + 1);
            largest.set(largest.get().max(buf.len()));
            total.set(total.get() + buf.len());
            Ok(buf.len())
        },
        10,
    );
    assert_eq!(result, Err(CappedReadError::TooLarge));
    assert_eq!(total.get(), 11);
    assert_eq!(calls.get(), 1);
}

#[test]
fn ignores_a_reader_that_overreports() {
    // A reader claiming more bytes than the buffer holds must not panic or
    // push past the buffer.
    let result = read_capped_to(
        |buf: &mut [u8]| -> Result<usize, ()> { Ok(buf.len() + 5) },
        3,
    );
    assert_eq!(result, Err(CappedReadError::TooLarge));
}

#[test]
fn short_reads_are_joined() {
    let body = b"[deckd]\nlayout = \"4x4\"\n".to_vec();
    let calls = Cell::new(0);
    let got = read_capped(reader(&body, 3, &calls)).map_err(|_| "read failed");
    assert_eq!(got, Ok(body.clone()));
    assert!(calls.get() > body.len() / 3);
}

#[test]
fn read_error_is_passed_on() {
    let result = read_capped(|_: &mut [u8]| -> Result<usize, &str> { Err("reset") });
    assert_eq!(result, Err(CappedReadError::Read("reset")));
}
