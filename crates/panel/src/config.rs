//! Panel config check and HA token scope (threat model A1, A2, A5).
//!
//! The panel fetches its config over plain HTTP from HA's `/local/` folder,
//! which anyone who can write there (or sit on the path) can forge. Before a
//! config replaces the cached one, [`check_panel_config`] rejects everything
//! the panel cannot or must not run. At press time [`resolve_http`] puts the
//! HA token into a request, and only into one bound for the HA origin.

use std::cell::Cell;
use std::collections::BTreeSet;

use deckd_core::config::{expand_vars, parse};
use deckd_core::error::CoreError;
use deckd_core::layout::Layout;
use deckd_core::render::text::font_available;
use deckd_core::schema::{ActionConfig, AppConfig, ButtonConfig};
use url::Url;

/// Largest config the panel accepts. deckd's config is about 8 KiB; 32 KiB
/// leaves room for NVS to write the new blob before erasing the old one in
/// the 128 KiB `panelcfg` partition.
pub const MAX_CONFIG_BYTES: usize = 32_768;

/// Widest key outline the panel accepts, in pixels.
pub const MAX_BORDER_WIDTH: u32 = 4;

/// Name of the variable that carries the HA URL from NVS.
const HA_URL_VAR: &str = "HA_URL";
/// Name of the variable replaced by the HA token at press time.
const HA_TOKEN_VAR: &str = "HA_TOKEN";

/// Why a config, an HA URL or a request was rejected.
///
/// Messages name the page and key, never a header value, body or token.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PanelError {
    /// The config is larger than [`MAX_CONFIG_BYTES`].
    #[error("config is {len} bytes, the limit is {MAX_CONFIG_BYTES}")]
    TooLarge {
        /// Size of the rejected config in bytes.
        len: usize,
    },
    /// The config is not valid UTF-8.
    #[error("config is not valid UTF-8")]
    NotUtf8,
    /// The HA URL from NVS is not a plain `http`/`https` origin.
    #[error("HA URL is not an http(s) URL with a host and without userinfo")]
    HaUrl,
    /// The panel name from NVS is not lowercase letters, digits and dashes
    /// (at most 31, starting with a letter or digit).
    #[error("panel name is not lowercase letters, digits and dashes (max 31)")]
    PanelName,
    /// TOML syntax, schema or deckd validation error.
    #[error("{0}")]
    Parse(String),
    /// The panel only has the 4x4 grid.
    #[error("layout \"{found}\" is not supported, the panel needs \"4x4\"")]
    Layout {
        /// Layout name found in the config.
        found: &'static str,
    },
    /// The panel has no shell.
    #[error("page '{page}' key {key}: shell actions are not supported on the panel")]
    ShellAction {
        /// Page id.
        page: String,
        /// Button key.
        key: u8,
    },
    /// The panel has no icon files.
    #[error("page '{page}' key {key}: icons are not supported on the panel")]
    Icon {
        /// Page id.
        page: String,
        /// Button key.
        key: u8,
    },
    /// A button font that this firmware does not embed.
    #[error("page '{page}' key {key}: font \"{font}\" is not embedded in the firmware")]
    FontUnavailable {
        /// Page id.
        page: String,
        /// Button key.
        key: u8,
        /// Font name from the config.
        font: String,
    },
    /// A `defaults.font` that this firmware does not embed.
    #[error("defaults: font \"{font}\" is not embedded in the firmware")]
    DefaultFontUnavailable {
        /// Font name from the config.
        font: String,
    },
    /// A `defaults.border_width` above [`MAX_BORDER_WIDTH`].
    #[error("defaults: border_width {width} is above the limit of {MAX_BORDER_WIDTH}")]
    BorderWidth {
        /// Width from the config.
        width: u32,
    },
    /// An http action uses the HA token for a URL outside the HA origin.
    #[error("page '{page}' key {key}: the HA token is only allowed for the HA origin")]
    ForeignTokenUse {
        /// Page id.
        page: String,
        /// Button key.
        key: u8,
    },
    /// An http action puts the HA token into its URL or body; it is allowed
    /// in header values only (ESP-IDF logs a URL it cannot parse in full).
    #[error("page '{page}' key {key}: the HA token is only allowed in header values")]
    TokenOutsideHeader {
        /// Page id.
        page: String,
        /// Button key.
        key: u8,
    },
    /// An http action with a method other than GET, POST, PUT or DELETE.
    #[error("page '{page}' key {key}: method must be GET, POST, PUT or DELETE")]
    Method {
        /// Page id.
        page: String,
        /// Button key.
        key: u8,
    },
    /// An http action URL that does not parse.
    #[error("page '{page}' key {key}: the action URL is not a valid URL")]
    InvalidUrl {
        /// Page id.
        page: String,
        /// Button key.
        key: u8,
    },
    /// An http action with CR, LF or NUL in its URL, a header name or a header
    /// value (header injection).
    #[error("page '{page}' key {key}: line break or NUL in the URL or a header")]
    ControlChar {
        /// Page id.
        page: String,
        /// Button key.
        key: u8,
    },
    /// An entity field (`state_entity`, `label_entity`, `blink_entity` or an
    /// entry of `count_entities`) that is not an HA entity id.
    #[error(
        "page '{page}' key {key}: {field} is not an HA entity id \
         (domain.object_id of lowercase letters, digits and underscores)"
    )]
    EntityId {
        /// Page id.
        page: String,
        /// Button key.
        key: u8,
        /// Name of the config field.
        field: &'static str,
    },
    /// [`resolve_http`]: CR, LF or NUL in the URL, a header name or a header
    /// value (also after the token was filled in); no request is built.
    #[error("line break or NUL in the request URL or a header")]
    RequestControlChar,
    /// [`resolve_http`]: the token was requested for a URL outside the HA
    /// origin; no request is built.
    #[error("the HA token is only allowed for the HA origin")]
    TokenScope,
    /// [`resolve_http`]: the token placeholder appears in the URL or the
    /// body; no request is built.
    #[error("the HA token is only allowed in header values")]
    RequestTokenOutsideHeader,
    /// [`resolve_http`]: the method is not GET, POST, PUT or DELETE; no
    /// request is built.
    #[error("method must be GET, POST, PUT or DELETE")]
    RequestMethod,
    /// [`resolve_http`]: the request URL does not parse.
    #[error("the request URL is not a valid URL")]
    RequestUrl,
    /// [`resolve_http`] was given an action that is not `http`.
    #[error("not an http action")]
    NotHttp,
    /// [`crate::ota::verify`]: the OTA image signature does not verify against
    /// the public key (or the key itself is invalid).
    #[error("OTA image signature does not verify")]
    Signature,
}

/// Scheme, host and port of the HA URL, the only origin the token may go to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HaOrigin {
    scheme: String,
    host: String,
    port: u16,
}

impl HaOrigin {
    /// Parse the HA URL from NVS.
    ///
    /// # Errors
    /// [`PanelError::HaUrl`] unless the URL parses, is `http` or `https`, has
    /// a host and carries no userinfo.
    pub fn parse(url: &str) -> Result<Self, PanelError> {
        let parsed = Url::parse(url).map_err(|_| PanelError::HaUrl)?;
        Self::from_url(&parsed).ok_or(PanelError::HaUrl)
    }

    fn from_url(url: &Url) -> Option<Self> {
        if !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        let scheme = url.scheme();
        if scheme != "http" && scheme != "https" {
            return None;
        }
        let host = url.host_str()?;
        // Domain names, IPv4 and bracketed IPv6 only: no quote or other
        // character that could break out of the TOML string `${HA_URL}` is
        // expanded into.
        if !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '[' | ']' | ':'))
        {
            return None;
        }
        Some(Self {
            scheme: scheme.to_string(),
            host: host.to_string(),
            port: url.port_or_known_default()?,
        })
    }

    /// `scheme://host:port`, the text `${HA_URL}` expands to. Built from the
    /// parsed parts, so it never carries a path, query or quote.
    pub(crate) fn prefix(&self) -> String {
        format!("{}://{}:{}", self.scheme, self.host, self.port)
    }

    /// Whether `url` parses to exactly this origin: same scheme, host and
    /// port (default ports normalized), and no userinfo.
    #[must_use]
    pub fn matches(&self, url: &str) -> bool {
        Url::parse(url).is_ok_and(|parsed| self.matches_url(&parsed))
    }

    fn matches_url(&self, url: &Url) -> bool {
        Self::from_url(url).as_ref() == Some(self)
    }

    /// HA's WebSocket API on this origin: `ws://host:port/api/websocket`
    /// (`wss` for an `https` origin).
    #[must_use]
    pub fn websocket_url(&self) -> String {
        let scheme = if self.scheme == "https" { "wss" } else { "ws" };
        format!("{scheme}://{}:{}/api/websocket", self.host, self.port)
    }
}

/// The HTTP methods an action may use; the firmware's HTTP client gets one
/// of these or no request at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    /// `GET`
    Get,
    /// `POST`
    Post,
    /// `PUT`
    Put,
    /// `DELETE`
    Delete,
}

impl HttpMethod {
    /// Map a method name from the config, ignoring ASCII case. Every other
    /// method (and any text with spaces or control characters) is `None`.
    #[must_use]
    pub fn parse(method: &str) -> Option<Self> {
        [
            ("GET", Self::Get),
            ("POST", Self::Post),
            ("PUT", Self::Put),
            ("DELETE", Self::Delete),
        ]
        .into_iter()
        .find_map(|(name, m)| method.eq_ignore_ascii_case(name).then_some(m))
    }

    /// The method name as sent.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Delete => "DELETE",
        }
    }
}

/// The HA long-lived access token. Deliberately has no `Debug`, `Display`,
/// `Clone` or `PartialEq`, so it cannot end up in a log line or an error.
pub struct HaToken(String);

impl HaToken {
    /// Wrap a token read from NVS.
    #[must_use]
    pub fn new(token: String) -> Self {
        Self(token)
    }

    /// The token text. Use it only to build the request that goes to HA
    /// (the `Authorization` header or the WebSocket auth message), never for
    /// logging or display.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

/// An http action ready to send, with the token filled in. No `Debug`,
/// `Display` or `Clone`: it may hold the token.
pub struct ResolvedRequest {
    /// HTTP method as written in the config.
    pub method: String,
    /// The URL in the normalized form that was checked against the origin.
    pub url: String,
    /// Headers sorted by name.
    pub headers: Vec<(String, String)>,
    /// Request body.
    pub body: Option<String>,
}

impl ResolvedRequest {
    /// The config's headers minus any `Content-Length` (any case): the
    /// firmware sends its own, [`ResolvedRequest::content_length`], so a
    /// config value cannot desync the body framing.
    pub fn headers_without_length(&self) -> impl Iterator<Item = (&str, &str)> {
        self.headers
            .iter()
            .filter(|(name, _)| !name.eq_ignore_ascii_case("content-length"))
            .map(|(name, value)| (name.as_str(), value.as_str()))
    }

    /// Length of the body in bytes, 0 without one.
    #[must_use]
    pub fn content_length(&self) -> usize {
        self.body.as_ref().map_or(0, String::len)
    }
}

/// Check a fetched config before it replaces the cached one.
///
/// `${HA_URL}` is expanded to the parsed HA origin (`scheme://host:port`; a
/// path in `ha_url` is dropped); `${HA_TOKEN}` stays a placeholder for
/// [`resolve_http`]. Size, encoding, the HA URL and the TOML parse are
/// checked first and stop the check; after that every error is collected.
/// A parse error reports line, column and the parser's message with every
/// quoted value redacted, never the config text itself.
///
/// # Errors
/// All reasons the config is unusable on the panel, each naming its page
/// and key where it has one.
pub fn check_panel_config(bytes: &[u8], ha_url: &str) -> Result<AppConfig, Vec<PanelError>> {
    if bytes.len() > MAX_CONFIG_BYTES {
        return Err(vec![PanelError::TooLarge { len: bytes.len() }]);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| vec![PanelError::NotUtf8])?;
    let origin = HaOrigin::parse(ha_url).map_err(|e| vec![e])?;
    let prefix = origin.prefix();
    let expanded = expand_vars(text, |name| (name == HA_URL_VAR).then(|| prefix.clone()));
    let cfg =
        parse(&expanded).map_err(|e| vec![PanelError::Parse(parse_message(&e, &expanded))])?;

    let mut errors = Vec::new();
    if cfg.deckd.layout != Layout::Grid4x4 {
        errors.push(PanelError::Layout {
            found: cfg.deckd.layout.name(),
        });
    }
    if !font_available(&cfg.deckd.defaults.font) {
        errors.push(PanelError::DefaultFontUnavailable {
            font: cfg.deckd.defaults.font.clone(),
        });
    }

    if cfg.deckd.defaults.border_width > MAX_BORDER_WIDTH {
        errors.push(PanelError::BorderWidth {
            width: cfg.deckd.defaults.border_width,
        });
    }

    let mut page_ids: Vec<&String> = cfg.pages.keys().collect();
    page_ids.sort();
    for page_id in page_ids {
        for button in &cfg.pages[page_id].buttons {
            check_button(page_id, button, &origin, &mut errors);
        }
    }

    if errors.is_empty() {
        Ok(cfg)
    } else {
        Err(errors)
    }
}

/// Message for a parse failure that never contains config text: the TOML
/// parser's `Display` quotes the offending source line (which may hold a
/// header value), so only its position and short message are used, and any
/// value serde quotes in that message is redacted.
fn parse_message(err: &CoreError, text: &str) -> String {
    match err {
        CoreError::Toml(e) => {
            let msg = redact_quoted(e.message());
            match e.span().and_then(|span| line_col(text, span.start)) {
                Some((line, col)) => format!("TOML error at line {line}, column {col}: {msg}"),
                None => format!("TOML error: {msg}"),
            }
        }
        // `validate` names only page ids, key numbers and brightness.
        CoreError::Config(msg) => format!("config error: {msg}"),
        CoreError::Render(_) | CoreError::Font(_) => "config error".to_string(),
    }
}

/// 1-based line and column (in characters) of byte offset `pos`.
fn line_col(text: &str, pos: usize) -> Option<(usize, usize)> {
    let before = text.get(..pos)?;
    let line = before.matches('\n').count() + 1;
    let col = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    Some((line, col))
}

/// Replace the content of every `"..."` and `` `...` `` span with `...`
/// (backslash escapes inside double quotes are honored; an unclosed quote
/// redacts to the end).
fn redact_quoted(msg: &str) -> String {
    let mut out = String::with_capacity(msg.len());
    let mut chars = msg.chars();
    while let Some(c) = chars.next() {
        out.push(c);
        if c != '"' && c != '`' {
            continue;
        }
        out.push_str("...");
        while let Some(inner) = chars.next() {
            if inner == c {
                out.push(c);
                break;
            }
            if inner == '\\' && c == '"' {
                chars.next();
            }
        }
    }
    out
}

/// HA's entity id rule: `domain.object_id`, both non-empty, lowercase ASCII
/// letters, digits and underscores, exactly one dot.
fn is_entity_id(id: &str) -> bool {
    let part = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    };
    id.split_once('.')
        .is_some_and(|(domain, object)| part(domain) && part(object))
}

/// CR, LF or NUL: header injection or C-string truncation in the HTTP client.
fn has_control(text: &str) -> bool {
    text.contains(['\r', '\n', '\0'])
}

fn check_button(
    page: &str,
    button: &ButtonConfig,
    origin: &HaOrigin,
    errors: &mut Vec<PanelError>,
) {
    let page = page.to_string();
    let key = button.key;
    let entity_fields = [
        (
            "state_entity",
            button.state_entity.iter().all(|id| is_entity_id(id)),
        ),
        (
            "label_entity",
            button.label_entity.iter().all(|id| is_entity_id(id)),
        ),
        (
            "blink_entity",
            button.blink_entity.iter().all(|id| is_entity_id(id)),
        ),
        (
            "count_entities",
            button.count_entities.iter().all(|id| is_entity_id(id)),
        ),
    ];
    for (field, valid) in entity_fields {
        if !valid {
            errors.push(PanelError::EntityId {
                page: page.clone(),
                key,
                field,
            });
        }
    }
    if button.icon.is_some() {
        errors.push(PanelError::Icon {
            page: page.clone(),
            key,
        });
    }
    if let Some(font) = &button.font {
        if !font_available(font) {
            errors.push(PanelError::FontUnavailable {
                page: page.clone(),
                key,
                font: font.clone(),
            });
        }
    }
    match &button.on_press {
        Some(ActionConfig::Shell { .. }) => errors.push(PanelError::ShellAction { page, key }),
        Some(action @ ActionConfig::Http { .. }) => {
            // Run the same resolution the panel runs at press time, with a
            // probe token, so the check and the runtime cannot disagree.
            let probe = HaToken::new("probe.token.value".to_string());
            match resolve_http(action, origin, &probe) {
                Ok(_) => {}
                Err(PanelError::TokenScope) => {
                    errors.push(PanelError::ForeignTokenUse { page, key });
                }
                Err(PanelError::RequestControlChar) => {
                    errors.push(PanelError::ControlChar { page, key });
                }
                Err(PanelError::RequestTokenOutsideHeader) => {
                    errors.push(PanelError::TokenOutsideHeader { page, key });
                }
                Err(PanelError::RequestMethod) => {
                    errors.push(PanelError::Method { page, key });
                }
                Err(_) => errors.push(PanelError::InvalidUrl { page, key }),
            }
        }
        Some(ActionConfig::Navigate { .. } | ActionConfig::Back | ActionConfig::Home) | None => {}
    }
}

/// Fill the token into an http action and build the request.
///
/// Both `${HA_TOKEN}` and `$HA_TOKEN` (deckd's variable syntax) count as a
/// token use. The token is filled into header values only; in the URL or
/// the body it is refused. A request with a token use is built only when
/// the URL before and after substitution both parse to the HA origin; the
/// URL is returned in its normalized serialization, so the HTTP client sends
/// exactly what was checked.
///
/// # Errors
/// [`PanelError::RequestMethod`] for a method other than GET, POST, PUT or
/// DELETE (any case), [`PanelError::RequestTokenOutsideHeader`] for the
/// token placeholder in the URL or body,
/// [`PanelError::RequestControlChar`] for CR, LF or NUL in the URL, a header
/// name or a header value (before or after the token is filled in),
/// [`PanelError::TokenScope`] for a token use outside the HA origin (also
/// when the URL does not parse), [`PanelError::RequestUrl`] for an
/// unparseable URL without a token use, [`PanelError::NotHttp`] for other
/// actions.
pub fn resolve_http(
    action: &ActionConfig,
    origin: &HaOrigin,
    token: &HaToken,
) -> Result<ResolvedRequest, PanelError> {
    let ActionConfig::Http {
        method,
        url,
        headers,
        body,
    } = action
    else {
        return Err(PanelError::NotHttp);
    };
    if HttpMethod::parse(method).is_none() {
        return Err(PanelError::RequestMethod);
    }
    if has_control(url)
        || headers
            .iter()
            .any(|(n, v)| has_control(n) || has_control(v))
    {
        return Err(PanelError::RequestControlChar);
    }
    // The token goes into header values only: a URL ends up in ESP-IDF log
    // lines when it cannot be parsed, and a body is echoed by some services.
    let outside = Cell::new(false);
    for text in std::iter::once(url.as_str()).chain(body.as_deref()) {
        expand_vars(text, |name| {
            (name == HA_TOKEN_VAR).then(|| {
                outside.set(true);
                String::new()
            })
        });
    }
    if outside.get() {
        return Err(PanelError::RequestTokenOutsideHeader);
    }

    let used = Cell::new(false);
    let fill = |text: &str| {
        expand_vars(text, |name| {
            (name == HA_TOKEN_VAR).then(|| {
                used.set(true);
                token.expose().to_string()
            })
        })
    };
    let filled_url = fill(url);
    let mut filled_headers: Vec<(String, String)> = headers
        .iter()
        .map(|(name, value)| (name.clone(), fill(value)))
        .collect();
    filled_headers.sort();
    let filled_body = body.as_deref().map(fill);
    let token_used = used.get();
    // The token itself must not smuggle a line break into the request.
    if has_control(&filled_url) || filled_headers.iter().any(|(_, v)| has_control(v)) {
        return Err(PanelError::RequestControlChar);
    }

    let Ok(parsed) = Url::parse(&filled_url) else {
        return Err(if token_used {
            PanelError::TokenScope
        } else {
            PanelError::RequestUrl
        });
    };
    if token_used && !(origin.matches(url) && origin.matches_url(&parsed)) {
        return Err(PanelError::TokenScope);
    }

    Ok(ResolvedRequest {
        method: method.clone(),
        url: parsed.into(),
        headers: filled_headers,
        body: filled_body,
    })
}

/// Every HA entity the config reads, over all pages: `state_entity`,
/// `label_entity`, `blink_entity` and `count_entities`.
#[must_use]
pub fn referenced_entities(cfg: &AppConfig) -> BTreeSet<String> {
    cfg.pages
        .values()
        .flat_map(|page| &page.buttons)
        .flat_map(|button| {
            button
                .state_entity
                .iter()
                .chain(&button.label_entity)
                .chain(&button.blink_entity)
                .chain(&button.count_entities)
        })
        .cloned()
        .collect()
}
