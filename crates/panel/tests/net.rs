//! Reconnect backoff and the WebSocket redirect guard (threat model A1).

use std::time::Duration;

use deckd_panel_logic::net::{Backoff, ConnectGuard, BACKOFF_FIRST, BACKOFF_MAX};

fn secs(list: &[u64]) -> Vec<Duration> {
    list.iter().copied().map(Duration::from_secs).collect()
}

#[test]
fn backoff_doubles_up_to_sixty_seconds() {
    let mut b = Backoff::new();
    let got: Vec<Duration> = (0..9).map(|_| b.next_delay()).collect();
    assert_eq!(got, secs(&[1, 2, 4, 8, 16, 32, 60, 60, 60]));
    assert_eq!(BACKOFF_FIRST, Duration::from_secs(1));
    assert_eq!(BACKOFF_MAX, Duration::from_secs(60));
}

#[test]
fn backoff_reset_starts_over() {
    let mut b = Backoff::new();
    for _ in 0..10 {
        b.next_delay();
    }
    b.reset();
    assert_eq!(b.next_delay(), Duration::from_secs(1));
    assert_eq!(b.next_delay(), Duration::from_secs(2));
}

#[test]
fn backoff_stays_capped_forever() {
    let mut b = Backoff::new();
    for _ in 0..1000 {
        assert!(b.next_delay() <= BACKOFF_MAX);
    }
}

#[test]
fn token_allowed_after_exactly_one_attempt() {
    let mut g = ConnectGuard::new();
    assert!(!g.token_allowed(), "no attempt yet");
    assert!(g.before_connect());
    assert!(g.token_allowed());
}

#[test]
fn redirect_attempt_withholds_the_token_for_good() {
    let mut g = ConnectGuard::new();
    assert!(g.before_connect());
    assert!(!g.before_connect(), "second attempt = redirect");
    assert!(!g.token_allowed());
    assert!(!g.before_connect());
    assert!(!g.token_allowed());
}
