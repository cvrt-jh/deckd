//! Config URL, capped body reader and download deadline (threat model A1,
//! A2).

use std::cell::Cell;
use std::time::Duration;

use deckd_panel_logic::config::{PanelError, MAX_CONFIG_BYTES};
use deckd_panel_logic::fetch::{
    config_url, read_capped, read_capped_to, read_timeout, CappedReadError, MIN_READ_TIMEOUT,
    READ_CHUNK,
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
    let got = read_capped(reader(&body, 700, &calls), None).map_err(|_| "read failed");
    assert_eq!(got.map(|b| b.len()), Ok(MAX_CONFIG_BYTES));
}

#[test]
fn rejects_one_byte_over_cap() {
    let body = vec![b'x'; MAX_CONFIG_BYTES + 1];
    let calls = Cell::new(0);
    assert_eq!(
        read_capped(reader(&body, READ_CHUNK, &calls), None),
        Err(CappedReadError::TooLarge)
    );
}

#[test]
fn endless_body_stops_right_after_cap() {
    // A server that never ends the body (or lies in Content-Length): the
    // reader is asked only until one byte past the cap.
    for content_length in [None, Some(100)] {
        let calls = Cell::new(0);
        let mut endless = |buf: &mut [u8]| -> Result<usize, ()> {
            calls.set(calls.get() + 1);
            buf.fill(b'y');
            Ok(buf.len())
        };
        assert_eq!(
            read_capped(&mut endless, content_length),
            Err(CappedReadError::TooLarge)
        );
        assert_eq!(calls.get(), MAX_CONFIG_BYTES / READ_CHUNK + 1);
    }
}

#[test]
fn content_length_over_cap_is_rejected_unread() {
    let calls = Cell::new(0);
    let body = b"small".to_vec();
    assert_eq!(
        read_capped(
            reader(&body, READ_CHUNK, &calls),
            Some(MAX_CONFIG_BYTES as u64 + 1)
        ),
        Err(CappedReadError::TooLarge)
    );
    assert_eq!(
        read_capped(reader(&body, READ_CHUNK, &calls), Some(u64::MAX)),
        Err(CappedReadError::TooLarge)
    );
    assert_eq!(calls.get(), 0);
}

#[test]
fn body_cut_short_of_content_length_is_an_error() {
    let body = vec![b'x'; 300];
    let calls = Cell::new(0);
    assert_eq!(
        read_capped(reader(&body, 100, &calls), Some(1000)),
        Err(CappedReadError::LengthMismatch {
            got: 300,
            expected: 1000
        })
    );
}

#[test]
fn body_matching_content_length_is_accepted() {
    let body = vec![b'x'; 300];
    let calls = Cell::new(0);
    let got = read_capped(reader(&body, 100, &calls), Some(300)).map_err(|_| "read failed");
    assert_eq!(got.map(|b| b.len()), Ok(300));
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
        None,
    );
    assert_eq!(result, Err(CappedReadError::TooLarge));
    assert_eq!(total.get(), 11);
    assert_eq!(calls.get(), 1);
}

#[test]
fn cap_of_usize_max_does_not_overflow() {
    let calls = Cell::new(0);
    let body = b"abc".to_vec();
    let got = read_capped_to(reader(&body, READ_CHUNK, &calls), usize::MAX, None)
        .map_err(|_| "read failed");
    assert_eq!(got, Ok(body));
}

#[test]
fn ignores_a_reader_that_overreports() {
    // A reader claiming more bytes than the buffer holds must not panic or
    // push past the buffer.
    let result = read_capped_to(
        |buf: &mut [u8]| -> Result<usize, ()> { Ok(buf.len() + 5) },
        3,
        None,
    );
    assert_eq!(result, Err(CappedReadError::TooLarge));
}

#[test]
fn short_reads_are_joined() {
    let body = b"[deckd]\nlayout = \"4x4\"\n".to_vec();
    let calls = Cell::new(0);
    let got = read_capped(reader(&body, 3, &calls), None).map_err(|_| "read failed");
    assert_eq!(got, Ok(body.clone()));
    assert!(calls.get() > body.len() / 3);
}

#[test]
fn read_error_is_passed_on() {
    let result = read_capped(|_: &mut [u8]| -> Result<usize, &str> { Err("reset") }, None);
    assert_eq!(result, Err(CappedReadError::Read("reset")));
}

#[test]
fn read_timeout_is_the_time_left() {
    let total = Duration::from_secs(10);
    assert_eq!(read_timeout(Duration::ZERO, total), Some(total));
    assert_eq!(
        read_timeout(Duration::from_secs(4), total),
        Some(Duration::from_secs(6))
    );
}

#[test]
fn read_timeout_has_a_floor() {
    let total = Duration::from_secs(10);
    assert_eq!(
        read_timeout(Duration::from_millis(9_700), total),
        Some(MIN_READ_TIMEOUT)
    );
}

#[test]
fn read_timeout_ends_at_the_deadline() {
    let total = Duration::from_secs(10);
    assert_eq!(read_timeout(total, total), None);
    assert_eq!(read_timeout(Duration::from_secs(11), total), None);
}
