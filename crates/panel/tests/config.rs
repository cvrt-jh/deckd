//! Panel config check and token scope (threat model A1, A2, A5).

use std::collections::{BTreeSet, HashMap};
use std::fmt::{Debug, Display};

use deckd_core::schema::{ActionConfig, AppConfig};
use deckd_panel_logic::config::{
    check_panel_config, referenced_entities, resolve_http, HaOrigin, HaToken, HttpMethod,
    PanelError, ResolvedRequest, MAX_CONFIG_BYTES,
};

const HA_URL: &str = "http://10.0.9.11:8123";
const TOKEN: &str = "secret-token-value";

const GOOD: &str = include_str!("fixtures/good.toml");
const SHELL: &str = include_str!("fixtures/shell.toml");
const FOREIGN_TOKEN: &str = include_str!("fixtures/foreign_token.toml");
const INTER_FONT: &str = include_str!("fixtures/inter_font.toml");

static_assertions::assert_not_impl_any!(ResolvedRequest: Debug, Display, Clone, PartialEq);
static_assertions::assert_not_impl_any!(HaToken: Debug, Display, Clone, PartialEq);

fn origin() -> HaOrigin {
    HaOrigin::parse(HA_URL).expect("HA origin parses")
}

fn token() -> HaToken {
    HaToken::new(TOKEN.to_string())
}

fn check(text: &str) -> Result<AppConfig, Vec<PanelError>> {
    check_panel_config(text.as_bytes(), HA_URL)
}

fn errors(text: &str) -> Vec<PanelError> {
    match check(text) {
        Ok(_) => panic!("config was accepted, expected errors"),
        Err(errs) => errs,
    }
}

fn action<'a>(cfg: &'a AppConfig, page: &str, key: u8) -> &'a ActionConfig {
    cfg.pages[page]
        .buttons
        .iter()
        .find(|b| b.key == key)
        .and_then(|b| b.on_press.as_ref())
        .expect("button with an action")
}

fn http(url: &str, headers: &[(&str, &str)], body: Option<&str>) -> ActionConfig {
    ActionConfig::Http {
        method: "POST".to_string(),
        url: url.to_string(),
        headers: headers
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect::<HashMap<_, _>>(),
        body: body.map(str::to_string),
    }
}

fn header<'a>(req: &'a ResolvedRequest, name: &str) -> Option<&'a str> {
    req.headers
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

/// A minimal 4x4 config with one button on page `home`, key 0.
fn one_button(button_fields: &str) -> String {
    format!(
        "[deckd]\nlayout = \"4x4\"\n\n[deckd.defaults]\nfont = \"jb-bold\"\n\n\
         [pages.home]\n\n[[pages.home.buttons]]\nkey = 0\n{button_fields}\n"
    )
}

#[test]
fn accepts_good_config() {
    let cfg = check(GOOD).expect("good config passes");
    assert_eq!(cfg.pages.len(), 2);
    let ActionConfig::Http { url, headers, .. } = action(&cfg, "home", 0) else {
        panic!("home key 0 is an http action");
    };
    assert_eq!(url, "http://10.0.9.11:8123/api/services/switch/toggle");
    // The token stays a placeholder in the checked config.
    assert_eq!(headers["Authorization"], "Bearer ${HA_TOKEN}");
}

#[test]
fn rejects_oversized() {
    let big = vec![b' '; MAX_CONFIG_BYTES + 1];
    assert_eq!(big.len(), 32_769);
    assert_eq!(
        check_panel_config(&big, HA_URL).err(),
        Some(vec![PanelError::TooLarge { len: 32_769 }])
    );

    // Exactly at the cap is still checked normally (padding is a TOML comment).
    let mut at_cap = GOOD.to_string();
    at_cap.push('#');
    while at_cap.len() < MAX_CONFIG_BYTES {
        at_cap.push('x');
    }
    assert_eq!(at_cap.len(), MAX_CONFIG_BYTES);
    assert!(check(&at_cap).is_ok(), "a config of exactly 32 KiB passes");
}

#[test]
fn rejects_non_toml() {
    let errs = check_panel_config(b"<html>404</html>", HA_URL).expect_err("HTML is no config");
    assert_eq!(errs.len(), 1);
    assert!(
        matches!(errs[0], PanelError::Parse(_)),
        "unexpected: {:?}",
        errs[0]
    );
}

#[test]
fn rejects_non_utf8() {
    assert_eq!(
        check_panel_config(&[0xff, 0xfe, 0x00], HA_URL).err(),
        Some(vec![PanelError::NotUtf8])
    );
}

#[test]
fn origin_rejects_userinfo() {
    let origin = origin();
    assert!(!origin.matches("http://10.0.9.11:8123@evil/x"));
    assert!(!origin.matches("http://user@10.0.9.11:8123/x"));
    assert!(!origin.matches("http://user:pw@10.0.9.11:8123/x"));
    assert!(HaOrigin::parse("http://user@10.0.9.11:8123").is_err());

    // `${HA_URL}@evil/x` expands to `http://10.0.9.11:8123@evil/x`.
    let text = one_button(
        "on_press = { action = \"http\", url = \"${HA_URL}@evil/x\", \
         headers = { Authorization = \"Bearer ${HA_TOKEN}\" } }",
    );
    assert_eq!(
        errors(&text),
        vec![PanelError::ForeignTokenUse {
            page: "home".to_string(),
            key: 0
        }]
    );
    let act = http(
        "http://10.0.9.11:8123@evil/x",
        &[("Authorization", "Bearer ${HA_TOKEN}")],
        None,
    );
    assert!(matches!(
        resolve_http(&act, &origin, &token()),
        Err(PanelError::TokenScope)
    ));
}

#[test]
fn resolved_request_type_is_not_debug() {
    // The real proof is the compile-time `assert_not_impl_any!` at the top of
    // this file; this test only keeps the name in the test list.
    let req = resolve_http(
        &http("http://10.0.9.11:8123/x", &[], None),
        &origin(),
        &token(),
    )
    .expect("resolves");
    assert_eq!(req.url, "http://10.0.9.11:8123/x");
}

#[test]
fn rejects_shell_action() {
    assert_eq!(
        errors(SHELL),
        vec![PanelError::ShellAction {
            page: "home".to_string(),
            key: 3
        }]
    );
}

#[test]
fn rejects_3x5_layout() {
    let text = "[deckd]\n\n[deckd.defaults]\nfont = \"jb-bold\"\n";
    assert_eq!(errors(text), vec![PanelError::Layout { found: "3x5" }]);
    let text = "[deckd]\nlayout = \"3x5\"\n\n[deckd.defaults]\nfont = \"jb-bold\"\n";
    assert_eq!(errors(text), vec![PanelError::Layout { found: "3x5" }]);
}

#[test]
fn rejects_icon() {
    let text = one_button("icon = \"rocket.png\"");
    assert_eq!(
        errors(&text),
        vec![PanelError::Icon {
            page: "home".to_string(),
            key: 0
        }]
    );
}

#[test]
fn rejects_unembedded_font() {
    let text = one_button("font = \"nope\"");
    assert_eq!(
        errors(&text),
        vec![PanelError::FontUnavailable {
            page: "home".to_string(),
            key: 0,
            font: "nope".to_string()
        }]
    );

    assert_eq!(
        errors(INTER_FONT),
        vec![PanelError::FontUnavailable {
            page: "home".to_string(),
            key: 5,
            font: "inter".to_string()
        }]
    );

    let text = "[deckd]\nlayout = \"4x4\"\n\n[deckd.defaults]\nfont = \"nope\"\n";
    assert_eq!(
        errors(text),
        vec![PanelError::DefaultFontUnavailable {
            font: "nope".to_string()
        }]
    );
}

#[test]
fn token_never_sent_to_foreign_origin() {
    assert_eq!(
        errors(FOREIGN_TOKEN),
        vec![PanelError::ForeignTokenUse {
            page: "home".to_string(),
            key: 4
        }]
    );

    let origin = origin();
    let tok = token();
    let cases = [
        http(
            "http://evil:8123/x",
            &[("Authorization", "Bearer ${HA_TOKEN}")],
            None,
        ),
        http("http://evil:8123/x", &[], Some("{\"t\": \"${HA_TOKEN}\"}")),
        http("http://evil:8123/x?t=${HA_TOKEN}", &[], None),
        http("http://evil:8123/x", &[("X-Token", "$HA_TOKEN")], None),
        // The placeholder must not be able to build the host.
        http("http://${HA_TOKEN}.evil/x", &[], None),
        http("not a url ${HA_TOKEN}", &[], None),
    ];
    for act in &cases {
        assert!(
            matches!(
                resolve_http(act, &origin, &tok),
                Err(PanelError::TokenScope | PanelError::RequestTokenOutsideHeader)
            ),
            "token leaked for a foreign request"
        );
    }

    // A foreign request without the token is fine.
    let req = resolve_http(
        &http("http://evil:8123/x", &[("X-A", "b")], None),
        &origin,
        &tok,
    )
    .expect("no token, no scope check");
    assert_eq!(header(&req, "X-A"), Some("b"));
}

#[test]
fn token_resolved_for_ha_origin() {
    let cfg = check(GOOD).expect("good config passes");
    let origin = origin();
    let tok = token();

    let req = resolve_http(action(&cfg, "home", 0), &origin, &tok).expect("HA request");
    assert_eq!(req.method, "POST");
    assert_eq!(req.url, "http://10.0.9.11:8123/api/services/switch/toggle");
    assert_eq!(
        header(&req, "Authorization"),
        Some(format!("Bearer {TOKEN}").as_str())
    );
    assert_eq!(header(&req, "Content-Type"), Some("application/json"));
    assert_eq!(
        req.body.as_deref(),
        Some("{\"entity_id\": \"switch.desk_lamp\"}")
    );

    // Any header value may carry the token (here the bare `$HA_TOKEN` form),
    // and the method passes in any case.
    let req = resolve_http(action(&cfg, "lights", 0), &origin, &tok).expect("HA request");
    assert_eq!(req.url, "http://10.0.9.11:8123/api/services/light/toggle");
    assert_eq!(header(&req, "X-HA-Access"), Some(TOKEN));
    assert_eq!(req.method, "post");

    // The bare `$HA_TOKEN` form is substituted too (same expansion as deckd).
    let req = resolve_http(
        &http(
            "http://10.0.9.11:8123/x",
            &[("Authorization", "Bearer $HA_TOKEN")],
            None,
        ),
        &origin,
        &tok,
    )
    .expect("HA request");
    assert_eq!(
        header(&req, "Authorization"),
        Some(format!("Bearer {TOKEN}").as_str())
    );
}

#[test]
fn token_cannot_build_the_origin() {
    // The origin is decided by the config text, not by the token value: even a
    // token that would complete the HA origin does not count.
    let tok = HaToken::new("10.0.9.11:8123".to_string());
    assert!(matches!(
        resolve_http(
            &http("http://x/x", &[("Host", "${HA_TOKEN}")], None),
            &origin(),
            &tok
        ),
        Err(PanelError::TokenScope)
    ));
    // In the URL it is refused before any origin check.
    assert!(matches!(
        resolve_http(&http("http://${HA_TOKEN}/x", &[], None), &origin(), &tok),
        Err(PanelError::RequestTokenOutsideHeader)
    ));
}

#[test]
fn token_only_in_header_values() {
    let origin = origin();
    let tok = token();
    for act in [
        http("http://10.0.9.11:8123/x?t=${HA_TOKEN}", &[], None),
        http("http://10.0.9.11:8123/${HA_TOKEN}/x", &[], None),
        http("http://10.0.9.11:8123/x#$HA_TOKEN", &[], None),
        http(
            "http://10.0.9.11:8123/x",
            &[],
            Some(r#"{"token":"${HA_TOKEN}"}"#),
        ),
        http("http://10.0.9.11:8123/x", &[], Some("t=$HA_TOKEN")),
    ] {
        assert!(matches!(
            resolve_http(&act, &origin, &tok),
            Err(PanelError::RequestTokenOutsideHeader)
        ));
    }
    // Known-answer control: the same request with the token in a header
    // resolves.
    let ok = resolve_http(
        &http(
            "http://10.0.9.11:8123/x",
            &[("Authorization", "Bearer ${HA_TOKEN}")],
            Some(r#"{"a":1}"#),
        ),
        &origin,
        &tok,
    )
    .expect("token in a header value is fine");
    assert_eq!(ok.body.as_deref(), Some(r#"{"a":1}"#));
}

#[test]
fn check_rejects_token_in_url_or_body() {
    let config = |on_press: &str| {
        format!(
            "[deckd]\nlayout = \"4x4\"\n[deckd.defaults]\nfont = \"jb-bold\"\n\
             [pages.home]\nname = \"Home\"\n[[pages.home.buttons]]\nkey = 3\n\
             on_press = {on_press}\n"
        )
    };
    for on_press in [
        r#"{ action = "http", url = "${HA_URL}/api/x?token=${HA_TOKEN}" }"#,
        r#"{ action = "http", method = "POST", url = "${HA_URL}/api/x", body = "$HA_TOKEN" }"#,
    ] {
        assert_eq!(
            errors(&config(on_press)),
            vec![PanelError::TokenOutsideHeader {
                page: "home".to_string(),
                key: 3
            }],
            "{on_press}"
        );
    }
    // Known-answer control: a header value is accepted.
    check(&config(
        r#"{ action = "http", url = "${HA_URL}/api/x", headers = { Authorization = "Bearer ${HA_TOKEN}" } }"#,
    ))
    .expect("token in a header passes");
}

#[test]
fn check_rejects_unsupported_methods() {
    let config = |method: &str| {
        format!(
            "[deckd]\nlayout = \"4x4\"\n[deckd.defaults]\nfont = \"jb-bold\"\n\
             [pages.home]\nname = \"Home\"\n[[pages.home.buttons]]\nkey = 2\n\
             on_press = {{ action = \"http\", method = \"{method}\", url = \"${{HA_URL}}/api/x\" }}\n"
        )
    };
    for method in ["PATCH", "HEAD", "OPTIONS", "", "GET "] {
        assert_eq!(
            errors(&config(method)),
            vec![PanelError::Method {
                page: "home".to_string(),
                key: 2
            }],
            "method {method:?}"
        );
    }
    for method in ["GET", "post", "Put", "delete"] {
        check(&config(method)).expect("supported method passes");
    }
    assert!(matches!(
        resolve_http(
            &ActionConfig::Http {
                method: "PATCH".to_string(),
                url: "http://10.0.9.11:8123/x".to_string(),
                headers: HashMap::new(),
                body: None,
            },
            &origin(),
            &token()
        ),
        Err(PanelError::RequestMethod)
    ));
}

#[test]
fn resolved_url_is_the_checked_serialization() {
    // A backslash is a path separator for the URL parser; the request goes out
    // in the normalized form that was checked, so an HTTP client with a
    // different parser cannot read `\@evil` as userinfo plus host.
    let req = resolve_http(
        &http(
            "http://10.0.9.11:8123\\@evil/x",
            &[("Authorization", "Bearer ${HA_TOKEN}")],
            None,
        ),
        &origin(),
        &token(),
    )
    .expect("HA origin after normalization");
    assert_eq!(req.url, "http://10.0.9.11:8123/@evil/x");
}

#[test]
fn origin_match_is_exact() {
    let origin = origin();
    assert!(origin.matches("http://10.0.9.11:8123/api/states"));
    assert!(!origin.matches("http://10.0.9.11:8123.evil/x"));
    assert!(!origin.matches("https://10.0.9.11:8123/x"));
    assert!(!origin.matches("http://10.0.9.11:8124/x"));
    assert!(!origin.matches("http://10.0.9.11/x"));
    assert!(!origin.matches("http://10.0.9.12:8123/x"));
    assert!(!origin.matches("ws://10.0.9.11:8123/x"));
    assert!(!origin.matches("not a url"));

    // Default ports and host case are normalized by the URL parse.
    let named = HaOrigin::parse("http://ha.local").expect("parses");
    assert!(named.matches("http://ha.local:80/x"));
    assert!(named.matches("http://HA.local/x"));
    assert!(!named.matches("http://ha.local:8080/x"));

    assert!(HaOrigin::parse("ftp://10.0.9.11").is_err());
    assert!(HaOrigin::parse("10.0.9.11:8123").is_err());
    assert!(HaOrigin::parse("").is_err());
}

#[test]
fn rejects_bad_ha_url() {
    assert_eq!(
        check_panel_config(GOOD.as_bytes(), "http://u@10.0.9.11:8123").err(),
        Some(vec![PanelError::HaUrl])
    );
}

#[test]
fn rejects_unparseable_action_url() {
    let text = one_button("on_press = { action = \"http\", url = \"not a url\" }");
    assert_eq!(
        errors(&text),
        vec![PanelError::InvalidUrl {
            page: "home".to_string(),
            key: 0
        }]
    );
}

#[test]
fn referenced_entities_all_pages() {
    let cfg = check(GOOD).expect("good config passes");
    let expected: BTreeSet<String> = [
        "switch.desk_lamp",
        "sensor.office_temperature",
        "light.ceiling",
        "light.shelf",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    assert_eq!(referenced_entities(&cfg), expected);
}

#[test]
fn blink_entity_is_referenced() {
    let cfg = check(&one_button(
        "state_entity = \"binary_sensor.buro_unlocked\"\n\
         blink_entity = \"binary_sensor.buro_ringing\"",
    ))
    .expect("blink_entity passes the check");
    let refs = referenced_entities(&cfg);
    assert!(refs.contains("binary_sensor.buro_ringing"), "{refs:?}");
    assert!(refs.contains("binary_sensor.buro_unlocked"), "{refs:?}");
}

#[test]
fn invalid_entity_ids_are_rejected() {
    for bad in [
        "",
        "buro_ringing",
        "binary_sensor.",
        ".buro",
        "binary_sensor.Buro",
        "binary_sensor.buro ringing",
        "binary_sensor.buro.ringing",
        "binary-sensor.buro",
        "binary_sensor.buro\"",
    ] {
        let escaped = bad.replace('"', "\\\"");
        for field in ["blink_entity", "state_entity", "label_entity"] {
            assert_eq!(
                errors(&one_button(&format!("{field} = \"{escaped}\""))),
                vec![PanelError::EntityId {
                    page: "home".to_string(),
                    key: 0,
                    field,
                }],
                "{field} = {bad:?}"
            );
        }
        assert_eq!(
            errors(&one_button(&format!(
                "count_entities = [\"light.ok\", \"{escaped}\"]"
            ))),
            vec![PanelError::EntityId {
                page: "home".to_string(),
                key: 0,
                field: "count_entities",
            }],
            "count_entities with {bad:?}"
        );
    }
    for good in ["binary_sensor.buro_ringing", "sensor.t1", "light.a"] {
        assert!(
            check(&one_button(&format!("blink_entity = \"{good}\""))).is_ok(),
            "{good} is valid"
        );
    }
}

#[test]
fn errors_name_page_and_key() {
    let text = "[deckd]\nlayout = \"4x4\"\n\n[deckd.defaults]\nfont = \"jb-bold\"\n\n\
        [pages.tools]\n\n[[pages.tools.buttons]]\nkey = 7\n\
        on_press = { action = \"shell\", command = \"true\" }\n\n\
        [pages.home]\n\n[[pages.home.buttons]]\nkey = 2\nicon = \"x.png\"\nfont = \"nope\"\n\
        on_press = { action = \"http\", url = \"http://evil/x\", \
        headers = { Authorization = \"Bearer ${HA_TOKEN}\" } }\n";
    let errs = errors(text);
    let messages: Vec<String> = errs.iter().map(ToString::to_string).collect();
    assert_eq!(messages.len(), 4, "all errors collected: {messages:?}");
    // Pages in sorted order, every message names its page and key.
    assert!(messages[..3]
        .iter()
        .all(|m| m.contains("page 'home'") && m.contains("key 2")));
    assert!(messages[3].contains("page 'tools'") && messages[3].contains("key 7"));
    // No header value ever appears in an error.
    assert!(messages.iter().all(|m| !m.contains("Bearer")));
}

#[test]
fn parse_error_hides_header_values() {
    let cases = [
        // Syntax error right after the header value.
        one_button(
            "on_press = { action = \"http\", url = \"${HA_URL}/x\", \
             headers = { Authorization = \"Bearer SOMEHEADERVAL\" } ]",
        ),
        // Type error inside a headers table.
        one_button(
            "on_press = { action = \"http\", url = \"${HA_URL}/x\", \
             headers = { Authorization = \"Bearer SOMEHEADERVAL\", X = 5 } }",
        ),
        // A header value where the table should be (serde echoes the string).
        one_button(
            "on_press = { action = \"http\", url = \"${HA_URL}/x\", \
             headers = \"Bearer SOMEHEADERVAL\" }",
        ),
    ];
    for text in &cases {
        let errs = errors(text);
        assert_eq!(errs.len(), 1);
        let PanelError::Parse(msg) = &errs[0] else {
            panic!("expected a parse error, got {:?}", errs[0]);
        };
        assert!(msg.contains("line "), "names the line: {msg}");
        assert!(!msg.contains("SOMEHEADERVAL"), "echoed config text: {msg}");
        assert!(!errs[0].to_string().contains("SOMEHEADERVAL"));
    }
}

#[test]
fn ha_url_with_quote_cannot_inject() {
    // A quote in the path is dropped: only the origin is expanded.
    let cfg = check_panel_config(GOOD.as_bytes(), "http://10.0.9.11:8123/\"")
        .expect("only the origin is used");
    let ActionConfig::Http { url, .. } = action(&cfg, "home", 0) else {
        panic!("home key 0 is an http action");
    };
    assert_eq!(url, "http://10.0.9.11:8123/api/services/switch/toggle");

    // Anything that would put a quote into the origin is no HA URL.
    for bad in [
        "http://10.0.9.11:8123\"",
        "http://10.0.9.11\"/",
        "http://ha\"local/",
        "http://ha.local\", x = \"/",
    ] {
        assert_eq!(
            check_panel_config(GOOD.as_bytes(), bad).err(),
            Some(vec![PanelError::HaUrl]),
            "{bad}"
        );
    }
}

#[test]
fn crlf_in_header_rejected() {
    let cases = [
        r#"headers = { "X-A" = "b\r\nX-Evil: 1" }"#,
        r#"headers = { "X-A" = "b\nc" }"#,
        r#"headers = { "X-A\r\nX-Evil" = "1" }"#,
    ];
    for headers in cases {
        let text = one_button(&format!(
            "on_press = {{ action = \"http\", url = \"${{HA_URL}}/x\", {headers} }}"
        ));
        assert_eq!(
            errors(&text),
            vec![PanelError::ControlChar {
                page: "home".to_string(),
                key: 0
            }],
            "{headers}"
        );
    }
    let text = one_button(r#"on_press = { action = "http", url = "http://evil/x\r\nHost: y" }"#);
    assert_eq!(
        errors(&text),
        vec![PanelError::ControlChar {
            page: "home".to_string(),
            key: 0
        }]
    );

    let origin = origin();
    let tok = token();
    for act in [
        http(
            "http://10.0.9.11:8123/x",
            &[("X-A", "b\r\nX-Evil: 1")],
            None,
        ),
        http("http://10.0.9.11:8123/x", &[("X-A\nB", "1")], None),
        http("http://10.0.9.11:8123/x\r\nX: y", &[], None),
    ] {
        assert!(matches!(
            resolve_http(&act, &origin, &tok),
            Err(PanelError::RequestControlChar)
        ));
    }
    // A token containing a line break is refused as well.
    let bad_token = HaToken::new("abc\r\nX-Evil: 1".to_string());
    assert!(matches!(
        resolve_http(
            &http(
                "http://10.0.9.11:8123/x",
                &[("Authorization", "Bearer ${HA_TOKEN}")],
                None
            ),
            &origin,
            &bad_token
        ),
        Err(PanelError::RequestControlChar)
    ));
}

#[test]
fn http_method_maps_the_four_methods_in_any_case() {
    for (text, method) in [
        ("GET", HttpMethod::Get),
        ("get", HttpMethod::Get),
        ("Post", HttpMethod::Post),
        ("pUT", HttpMethod::Put),
        ("delete", HttpMethod::Delete),
    ] {
        assert_eq!(HttpMethod::parse(text), Some(method), "method {text}");
        assert!(method.as_str().eq_ignore_ascii_case(text));
    }
}

#[test]
fn http_method_refuses_everything_else() {
    for text in [
        "", "HEAD", "PATCH", "OPTIONS", "CONNECT", "TRACE", " GET", "GET ", "GET\r\n", "GE T",
        "GETX", "\0GET",
    ] {
        assert_eq!(HttpMethod::parse(text), None, "method {text:?}");
    }
}

#[test]
fn websocket_url_follows_the_origin() {
    assert_eq!(
        origin().websocket_url(),
        "ws://10.0.9.11:8123/api/websocket"
    );
    let tls = HaOrigin::parse("https://ha.example:8443/some/path").expect("parses");
    assert_eq!(tls.websocket_url(), "wss://ha.example:8443/api/websocket");
    let default_port = HaOrigin::parse("http://ha.local").expect("parses");
    assert_eq!(
        default_port.websocket_url(),
        "ws://ha.local:80/api/websocket"
    );
}

#[test]
fn request_drops_config_content_length() {
    let req = resolve_http(
        &http(
            "http://10.0.9.11:8123/api/services/switch/toggle",
            &[
                ("content-LENGTH", "999"),
                ("Content-Type", "application/json"),
            ],
            Some(r#"{"entity_id":"switch.x"}"#),
        ),
        &origin(),
        &token(),
    )
    .expect("resolves");
    let names: Vec<&str> = req.headers_without_length().map(|(n, _)| n).collect();
    assert_eq!(names, vec!["Content-Type"]);
    assert_eq!(req.content_length(), r#"{"entity_id":"switch.x"}"#.len());

    let no_body = resolve_http(
        &http("http://10.0.9.11:8123/x", &[], None),
        &origin(),
        &token(),
    )
    .expect("resolves");
    assert_eq!(no_body.content_length(), 0);
}

#[test]
fn border_width_up_to_four_is_accepted_and_five_rejected() {
    let with = |w: u32| {
        format!(
            "[deckd]\nlayout = \"4x4\"\n\n[deckd.defaults]\nfont = \"jb-bold\"\nborder_width = {w}\n"
        )
    };
    let cfg = check(&with(4)).expect("border_width 4 is accepted");
    assert_eq!(cfg.deckd.defaults.border_width, 4);
    assert_eq!(errors(&with(5)), vec![PanelError::BorderWidth { width: 5 }]);
    let msg = PanelError::BorderWidth { width: 5 }.to_string();
    assert!(msg.contains("border_width") && msg.contains('4'), "{msg}");
}
