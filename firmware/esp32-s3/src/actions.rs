//! Action worker: runs the http actions of tapped keys (threat model A1,
//! A5).
//!
//! The UI queues the key's `ActionConfig`; only this thread fills in the HA
//! token (`resolve_http`, which allows it for the HA origin only) and sends
//! the request to `ResolvedRequest.url` exactly as returned. Methods other
//! than GET, POST, PUT and DELETE get no request. Redirects are never
//! followed (`FollowRedirectsPolicy::FollowNone`; ESP-IDF's own
//! auto-redirect only runs in `esp_http_client_perform`, which esp-idf-svc
//! does not call), each socket wait times out after 5 s, and the log names
//! the page, key, method and status only: never the URL (it may carry the
//! token), a header or the body.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use anyhow::{anyhow, Context as _, Result};
use deckd_core::schema::ActionConfig;
use deckd_panel_logic::config::{resolve_http, HaOrigin, HttpMethod, ResolvedRequest};
use esp_idf_svc::http::client::{Configuration, EspHttpConnection, FollowRedirectsPolicy};
use esp_idf_svc::http::Method;

use crate::settings::Settings;
use crate::stack::StackWatch;

/// Socket timeout of an action request.
const TIMEOUT: Duration = Duration::from_secs(5);
/// Taps waiting for the worker; more are dropped (logged).
const QUEUE: usize = 4;
/// Stack of the worker thread (HTTP client plus formatting).
const STACK: usize = 8192;

/// One tapped http action.
pub struct Job {
    /// `page '<id>' key <n>`, for the log.
    pub label: String,
    /// The action from the config (token still a placeholder).
    pub action: ActionConfig,
}

/// The UI's handle on the worker.
pub struct Actions {
    queue: SyncSender<Job>,
}

impl Actions {
    /// Start the worker thread.
    ///
    /// # Errors
    /// Fails when the HA URL in `settings` is not an origin (cannot happen
    /// after `settings::load`) or the thread cannot be spawned.
    pub fn start(settings: Arc<Settings>) -> Result<Self> {
        let origin = HaOrigin::parse(&settings.ha_url).context("HA URL")?;
        let (queue, jobs) = mpsc::sync_channel(QUEUE);
        thread::Builder::new()
            .name("actions".into())
            .stack_size(STACK)
            .spawn(move || work(&jobs, &origin, &settings))
            .context("start action worker")?;
        Ok(Self { queue })
    }

    /// Queue a job without blocking the UI; a full queue drops it. Returns
    /// whether the job was queued.
    #[must_use]
    pub fn submit(&self, job: Job) -> bool {
        match self.queue.try_send(job) {
            Ok(()) => true,
            Err(TrySendError::Full(job)) => {
                log::warn!("action: {}: queue full, tap dropped", job.label);
                false
            }
            Err(TrySendError::Disconnected(job)) => {
                log::error!("action: {}: worker stopped, tap dropped", job.label);
                false
            }
        }
    }
}

fn work(jobs: &Receiver<Job>, origin: &HaOrigin, settings: &Settings) {
    let mut stack = StackWatch::new("actions");
    loop {
        let job = match jobs.recv_timeout(StackWatch::INTERVAL) {
            Ok(job) => job,
            Err(RecvTimeoutError::Timeout) => {
                stack.tick();
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        stack.tick();
        run(&job, origin, settings);
    }
    log::error!("action: worker stopped (queue closed)");
}

fn run(job: &Job, origin: &HaOrigin, settings: &Settings) {
    // The method is checked before the token is filled in.
    let ActionConfig::Http { method, .. } = &job.action else {
        log::error!("action: {}: not an http action", job.label);
        return;
    };
    let Some(method) = HttpMethod::parse(method) else {
        log::error!(
            "action: {}: method refused (only GET, POST, PUT, DELETE)",
            job.label
        );
        return;
    };
    let req = match resolve_http(&job.action, origin, &settings.ha_token) {
        Ok(req) => req,
        // `PanelError` messages never contain the URL, a header or the token.
        Err(err) => {
            log::error!("action: {}: {err}", job.label);
            return;
        }
    };
    match send(&req, method) {
        Ok(status) => log::info!(
            "action: {}: {} -> HTTP {status}",
            job.label,
            method.as_str()
        ),
        Err(err) => log::error!("action: {}: {} failed: {err:#}", job.label, method.as_str()),
    }
}

fn esp_method(method: HttpMethod) -> Method {
    match method {
        HttpMethod::Get => Method::Get,
        HttpMethod::Post => Method::Post,
        HttpMethod::Put => Method::Put,
        HttpMethod::Delete => Method::Delete,
    }
}

/// Send the request and return the status. Error contexts never name the
/// URL, a header or the body.
fn send(req: &ResolvedRequest, method: HttpMethod) -> Result<u16> {
    let mut conn = EspHttpConnection::new(&Configuration {
        timeout: Some(TIMEOUT),
        follow_redirects_policy: FollowRedirectsPolicy::FollowNone,
        ..Default::default()
    })
    .context("create HTTP client")?;
    let length = req.content_length().to_string();
    let mut headers: Vec<(&str, &str)> = req.headers_without_length().collect();
    headers.push(("Content-Length", length.as_str()));
    conn.initiate_request(esp_method(method), &req.url, &headers)
        .map_err(|err| anyhow!("connect: {err}"))?;
    if let Some(body) = &req.body {
        conn.write_all(body.as_bytes())
            .map_err(|err| anyhow!("send body: {err}"))?;
    }
    conn.initiate_response()
        .map_err(|err| anyhow!("read response: {err}"))?;
    Ok(conn.status())
}
