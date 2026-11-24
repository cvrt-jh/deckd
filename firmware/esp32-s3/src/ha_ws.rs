//! HA WebSocket client: auth, `subscribe_entities`, state pushes to the UI
//! (threat model A1, A5, A10).
//!
//! Threads: ESP-IDF's WebSocket task runs [`EventSink::on_event`], which
//! only reassembles text messages (capped at `MAX_WS_MESSAGE`, longer ones
//! are counted and dropped) and hands them to the HA thread through a small
//! queue without ever blocking; a full queue marks the session as lossy
//! and it is restarted for a fresh snapshot. The HA thread (32 KiB stack
//! for `serde_json`'s recursion) authenticates as soon as the upgrade is
//! done (see the `Connected` arm for why it does not wait for
//! `auth_required`), parses, subscribes, checks that an event belongs to
//! the current subscription and forwards updates and the connection state
//! to the UI.
//!
//! One client per session, auto-reconnect off: reconnects follow the
//! 1, 2, 4 ... 60 s backoff. ESP-IDF's client follows a 3xx answer to the
//! upgrade request on its own (`esp_websocket_client` 1.8 on ESP-IDF 5.5.1
//! and later, no setting to turn it off), so a second `BEFORE_CONNECT` on a
//! client marks a redirect: the token is then never sent on it
//! ([`ConnectGuard`]) and the session ends. The auth message is built just
//! before sending, never logged, and zeroized afterwards.

use std::collections::BTreeSet;
use std::ffi::CStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use deckd_panel_logic::config::HaOrigin;
use deckd_panel_logic::ha::{
    auth_message, parse, subscribe_message, unsubscribe_message, Assembled, HaMessage,
    MessageAssembler, MAX_WS_MESSAGE,
};
use deckd_panel_logic::net::{Backoff, ConnectGuard};
use esp_idf_svc::io::EspIOError;
use esp_idf_svc::sys;
use esp_idf_svc::ws::client::{
    EspWebSocketClient, EspWebSocketClientConfig, FrameType, WebSocketEvent, WebSocketEventType,
};
use zeroize::Zeroizing;

use crate::settings::Settings;
use crate::stack::StackWatch;
use crate::ui::UiEvent;

/// Stack of the HA thread; `serde_json` recurses up to 128 levels.
const STACK: usize = 32 * 1024;
/// Stack of ESP-IDF's WebSocket task, which only runs
/// [`EventSink::on_event`].
const WS_TASK_STACK: usize = 8 * 1024;
/// Name of ESP-IDF's WebSocket task (the client's default `task_name`).
const WS_TASK_NAME: &CStr = c"websocket_task";
/// Messages waiting between the WebSocket task and the HA thread.
const QUEUE: usize = 8;
/// Timeout of one send on the WebSocket.
const SEND_TIMEOUT: Duration = Duration::from_secs(5);
/// Connect and read timeout of the transport.
const NETWORK_TIMEOUT: Duration = Duration::from_secs(10);
/// Ping interval, and how long a pong may take before the link counts as
/// dead.
const PING_INTERVAL: Duration = Duration::from_secs(10);
const PONG_TIMEOUT: Duration = Duration::from_secs(30);
/// A session that is not authenticated by then is given up.
const AUTH_DEADLINE: Duration = Duration::from_secs(20);
/// How long one wait for an event or a command lasts.
const POLL: Duration = Duration::from_millis(200);

/// Commands from the UI.
pub enum Command {
    /// The config changed: subscribe to these entities instead (a new
    /// subscription id; the old subscription is ended).
    Referenced(BTreeSet<String>),
}

/// What the WebSocket task hands to the HA thread.
enum WsEvent {
    Connected,
    /// A second connect attempt on the same client: a redirect.
    Redirected,
    Down,
    Error,
    Text(Vec<u8>),
    TooLarge(usize),
}

/// Start the HA thread.
///
/// # Errors
/// Fails when the HA URL is not an origin (cannot happen after
/// `settings::load`) or the thread cannot be spawned.
pub fn start(
    settings: Arc<Settings>,
    referenced: BTreeSet<String>,
    wifi_up: Arc<AtomicBool>,
    ui: SyncSender<UiEvent>,
) -> Result<Sender<Command>> {
    let url = HaOrigin::parse(&settings.ha_url)
        .context("HA URL")?
        .websocket_url();
    let (commands, command_rx) = mpsc::channel();
    let mut ha = Ha {
        url,
        settings,
        referenced,
        commands: command_rx,
        ui,
        next_id: 1,
        stack: StackWatch::new("ha"),
        ws_stack: StackWatch::new("websocket_task"),
    };
    thread::Builder::new()
        .name("ha".into())
        .stack_size(STACK)
        .spawn(move || ha.run(&wifi_up))
        .context("start HA thread")?;
    Ok(commands)
}

struct Ha {
    url: String,
    settings: Arc<Settings>,
    referenced: BTreeSet<String>,
    commands: Receiver<Command>,
    ui: SyncSender<UiEvent>,
    /// Next command id; ids are never reused on a connection.
    next_id: u32,
    /// Stack marks of this thread and of ESP-IDF's WebSocket task.
    stack: StackWatch,
    ws_stack: StackWatch,
}

/// Per-connection state.
struct Session {
    /// The auth message went out on this connection.
    auth_sent: bool,
    authed: bool,
    /// Id of the current `subscribe_entities`.
    subscription: Option<u32>,
    /// Whether the first event of the current subscription was seen (its
    /// size is logged once per subscription).
    first_event_seen: bool,
}

/// Why a session ended, and whether it got as far as `auth_ok`.
struct Ended {
    authed: bool,
}

impl Ha {
    fn run(&mut self, wifi_up: &AtomicBool) {
        let mut backoff = Backoff::new();
        loop {
            // Between sessions a config change only updates the set the
            // next session subscribes to.
            while !wifi_up.load(Ordering::Acquire) {
                self.take_commands();
                self.stack.tick();
                thread::sleep(POLL);
            }
            let ended = self.session();
            self.send_ui(UiEvent::HaConnected(false));
            if ended.authed {
                backoff.reset();
            }
            let delay = backoff.next_delay();
            log::info!("ha: reconnect in {} s", delay.as_secs());
            let until = Instant::now() + delay;
            while Instant::now() < until {
                self.take_commands();
                self.stack.tick();
                thread::sleep(POLL);
            }
        }
    }

    fn session(&mut self) -> Ended {
        let (queue, events) = mpsc::sync_channel(QUEUE);
        let lossy = Arc::new(AtomicBool::new(false));
        let token_allowed = Arc::new(AtomicBool::new(false));
        let config = EspWebSocketClientConfig {
            disable_auto_reconnect: true,
            buffer_size: MAX_WS_MESSAGE,
            task_stack: WS_TASK_STACK,
            network_timeout_ms: NETWORK_TIMEOUT,
            ping_interval_sec: PING_INTERVAL,
            pingpong_timeout_sec: PONG_TIMEOUT,
            ..Default::default()
        };
        let mut callback = EventSink {
            queue,
            lossy: lossy.clone(),
            token_allowed: token_allowed.clone(),
            guard: ConnectGuard::new(),
            assembler: MessageAssembler::new(),
        };
        log::info!("ha: connecting to {}", self.url);
        let mut client = match EspWebSocketClient::new(
            &self.url,
            &config,
            SEND_TIMEOUT,
            move |event: &Result<WebSocketEvent<'_>, EspIOError>| callback.on_event(event),
        ) {
            Ok(client) => client,
            Err(err) => {
                log::warn!("ha: create WebSocket client: {err}");
                return Ended { authed: false };
            }
        };
        let mut session = Session {
            auth_sent: false,
            authed: false,
            subscription: None,
            first_event_seen: false,
        };
        let start = Instant::now();
        loop {
            self.stack.tick();
            // `client` is alive here, and with it its task.
            self.ws_stack.tick_task(WS_TASK_NAME);
            if lossy.load(Ordering::Acquire) {
                log::warn!("ha: event queue overflowed, reconnecting for a fresh state");
                break;
            }
            if !session.authed && start.elapsed() >= AUTH_DEADLINE {
                log::warn!("ha: not authenticated after {} s", AUTH_DEADLINE.as_secs());
                break;
            }
            // A config change renews the subscription on the live
            // connection: the old one is ended, a new id subscribes.
            if self.take_commands() && session.authed {
                if let Err(err) = self.resubscribe(&mut client, &mut session) {
                    log::warn!("ha: {err:#}");
                    break;
                }
            }
            let event = match events.recv_timeout(POLL) {
                Ok(event) => event,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            };
            let keep = match event {
                WsEvent::Connected => {
                    log::info!("ha: WebSocket connected");
                    // Authenticate at once instead of waiting for
                    // `auth_required`: HA sends that in the same TCP segment
                    // as the 101 response, and ESP-IDF 5.5.3's WebSocket
                    // transport keeps it in its handshake buffer, which its
                    // `poll_read` ignores (transport_ws.c `ws_poll_read`).
                    // It would surface only when HA closes the socket at its
                    // 10 s auth timeout. HA reads the auth message after
                    // sending `auth_required`, so the order does not matter
                    // to it; the buffered `auth_required` is read when
                    // `auth_ok` makes the socket readable.
                    self.send_auth(&mut client, &mut session, &token_allowed)
                }
                WsEvent::Redirected => {
                    log::error!("ha: WebSocket upgrade redirected, refused (token not sent)");
                    Ok(false)
                }
                WsEvent::Down => {
                    log::warn!("ha: WebSocket disconnected");
                    Ok(false)
                }
                WsEvent::Error => {
                    log::warn!("ha: WebSocket transport error");
                    Ok(true)
                }
                WsEvent::TooLarge(len) => {
                    log_too_large(&session, len);
                    Ok(true)
                }
                WsEvent::Text(bytes) => {
                    self.on_text(&mut client, &mut session, &token_allowed, &bytes)
                }
            };
            match keep {
                Ok(true) => {}
                Ok(false) => break,
                Err(err) => {
                    log::warn!("ha: {err:#}");
                    break;
                }
            }
        }
        // Closes and destroys the client; its task stops before `events`
        // (the queue's receiver) is dropped.
        drop(client);
        Ended {
            authed: session.authed,
        }
    }

    /// Send the auth message once per connection, and only on a client that
    /// made exactly one connect attempt (no redirect, [`ConnectGuard`]).
    /// `Ok(false)` ends the session.
    fn send_auth(
        &self,
        client: &mut EspWebSocketClient<'static>,
        session: &mut Session,
        token_allowed: &AtomicBool,
    ) -> Result<bool> {
        if session.auth_sent {
            return Ok(true);
        }
        if !token_allowed.load(Ordering::Acquire) {
            log::error!("ha: connection after a redirect, token not sent");
            return Ok(false);
        }
        let auth = Zeroizing::new(auth_message(&self.settings.ha_token));
        client
            .send(FrameType::Text(false), auth.as_bytes())
            .context("send auth")?;
        session.auth_sent = true;
        log::info!("ha: auth sent");
        Ok(true)
    }

    /// Handle one complete text message. `Ok(false)` ends the session.
    fn on_text(
        &mut self,
        client: &mut EspWebSocketClient<'static>,
        session: &mut Session,
        token_allowed: &AtomicBool,
        bytes: &[u8],
    ) -> Result<bool> {
        let Ok(text) = std::str::from_utf8(bytes) else {
            log::warn!("ha: dropped a message that is not UTF-8");
            return Ok(true);
        };
        match parse(text, &self.referenced) {
            HaMessage::AuthRequired => {
                if !session.auth_sent {
                    return self.send_auth(client, session, token_allowed);
                }
            }
            HaMessage::AuthOk => {
                log::info!("ha: auth_ok");
                session.authed = true;
                self.subscribe(client, session)?;
            }
            HaMessage::AuthInvalid => {
                log::error!("ha: auth_invalid (token rejected)");
                return Ok(false);
            }
            HaMessage::Result { id, success } => {
                if session.subscription == Some(id) {
                    if !success {
                        log::error!("ha: subscribe_entities {id} refused");
                        return Ok(false);
                    }
                    log::info!(
                        "ha: subscribed to {} entities (id {id})",
                        self.referenced.len()
                    );
                    self.send_ui(UiEvent::HaConnected(true));
                } else if !success {
                    log::warn!("ha: command {id} failed");
                }
            }
            HaMessage::Entities { id, entities } => {
                if session.subscription != Some(id) {
                    log::info!("ha: event of subscription {id} ignored (not current)");
                    return Ok(true);
                }
                if !session.first_event_seen {
                    session.first_event_seen = true;
                    log::info!(
                        "ha: first subscribe_entities event: {} bytes (cap {MAX_WS_MESSAGE}), {} entities",
                        bytes.len(),
                        entities.len()
                    );
                }
                self.send_ui(UiEvent::Entities(entities));
            }
            HaMessage::Other => {}
        }
        Ok(true)
    }

    /// Subscribe to the referenced entities. Without any, nothing is
    /// subscribed (an empty `entity_ids` would subscribe to every entity)
    /// and the link counts as up once authenticated.
    fn subscribe(
        &mut self,
        client: &mut EspWebSocketClient<'static>,
        session: &mut Session,
    ) -> Result<()> {
        if self.referenced.is_empty() {
            session.subscription = None;
            log::info!("ha: no entities referenced, nothing to subscribe");
            self.send_ui(UiEvent::HaConnected(true));
            return Ok(());
        }
        let id = self.take_id();
        client
            .send(
                FrameType::Text(false),
                subscribe_message(id, &self.referenced).as_bytes(),
            )
            .context("send subscribe_entities")?;
        session.subscription = Some(id);
        session.first_event_seen = false;
        log::info!(
            "ha: subscribe_entities {id} sent ({} entities)",
            self.referenced.len()
        );
        Ok(())
    }

    /// Apply pending UI commands; returns whether the referenced set
    /// changed.
    fn take_commands(&mut self) -> bool {
        let mut changed = false;
        loop {
            match self.commands.try_recv() {
                Ok(Command::Referenced(set)) => {
                    log::info!("ha: config changed, {} entities referenced", set.len());
                    self.referenced = set;
                    changed = true;
                }
                Err(TryRecvError::Empty) => return changed,
                Err(TryRecvError::Disconnected) => {
                    // The UI keeps the sender for good; this does not happen.
                    log::error!("ha: command channel closed");
                    return changed;
                }
            }
        }
    }

    fn resubscribe(
        &mut self,
        client: &mut EspWebSocketClient<'static>,
        session: &mut Session,
    ) -> Result<()> {
        if let Some(old) = session.subscription.take() {
            let id = self.take_id();
            client
                .send(
                    FrameType::Text(false),
                    unsubscribe_message(id, old).as_bytes(),
                )
                .context("send unsubscribe_events")?;
            log::info!("ha: subscription {old} ended");
        }
        self.subscribe(client, session)
    }

    fn take_id(&mut self) -> u32 {
        let id = self.next_id;
        // HA wants increasing ids per connection; wrapping after 4 billion
        // commands never happens in practice.
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    fn send_ui(&self, event: UiEvent) {
        if self.ui.send(event).is_err() {
            log::error!("ha: UI event channel closed");
        }
    }
}

/// A message over the cap was dropped. Before the first event of a
/// subscription it is most likely that event: the states stay unknown.
fn log_too_large(session: &Session, len: usize) {
    if session.subscription.is_some() && !session.first_event_seen {
        log::error!(
            "ha: a {len} byte message (likely the first subscribe_entities event) is over the {MAX_WS_MESSAGE} byte cap and was dropped: states stay unknown"
        );
    } else {
        log::warn!("ha: dropped a {len} byte message (over the {MAX_WS_MESSAGE} byte cap)");
    }
}

/// State owned by the WebSocket task's callback. It never blocks and never
/// logs: it reassembles, guards against redirects and queues.
struct EventSink {
    queue: SyncSender<WsEvent>,
    lossy: Arc<AtomicBool>,
    token_allowed: Arc<AtomicBool>,
    guard: ConnectGuard,
    assembler: MessageAssembler,
}

impl EventSink {
    fn on_event(&mut self, event: &Result<WebSocketEvent<'_>, EspIOError>) {
        match event {
            Ok(event) => match &event.event_type {
                WebSocketEventType::BeforeConnect => {
                    let allowed = self.guard.before_connect();
                    self.token_allowed.store(allowed, Ordering::Release);
                    if !allowed {
                        self.post(WsEvent::Redirected);
                    }
                }
                WebSocketEventType::Connected => {
                    self.assembler.reset();
                    self.post(WsEvent::Connected);
                }
                WebSocketEventType::Disconnected | WebSocketEventType::Closed => {
                    self.assembler.reset();
                    self.post(WsEvent::Down);
                }
                WebSocketEventType::Text(message) => {
                    let done =
                        self.assembler
                            .push(message.is_first(), message.is_last(), message.data());
                    match done {
                        Some(Assembled::Message(bytes)) => self.post(WsEvent::Text(bytes)),
                        Some(Assembled::TooLarge { len }) => self.post(WsEvent::TooLarge(len)),
                        None => {}
                    }
                }
                WebSocketEventType::Close(_)
                | WebSocketEventType::Binary(_)
                | WebSocketEventType::Ping
                | WebSocketEventType::Pong => {}
            },
            // `WEBSOCKET_EVENT_ERROR`; a `DISCONNECTED` follows.
            Err(err) if err.0.code() == sys::ESP_FAIL => self.post(WsEvent::Error),
            // Events esp-idf-svc does not map (`BEGIN`, `FINISH`,
            // `HEADER_RECEIVED` of esp_websocket_client 1.8).
            Err(_) => {}
        }
    }

    /// Queue without blocking the WebSocket task (it holds the client lock
    /// while it calls us); a full queue marks the session lossy.
    fn post(&self, event: WsEvent) {
        if self.queue.try_send(event).is_err() {
            self.lossy.store(true, Ordering::Release);
        }
    }
}
