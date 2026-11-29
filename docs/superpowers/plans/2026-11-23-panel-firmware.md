# deckd panel, plan 2: full firmware - Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Turn the plan 1 spike into the real `jh-desk` panel: it fetches its button config from HA, shows live entity state pushed over the HA WebSocket, runs actions on tap, and updates over Wi-Fi with signed images.

**Architecture:** All logic that does not touch hardware lives in a new host-testable crate `crates/panel` (`deckd-panel-logic`: config check, token scope, HA WebSocket protocol, state cache with optimistic hold, gestures, idle, OTA signature check). The firmware (`firmware/esp32-s3`) becomes thin glue: drivers, threads, HTTP, WebSocket, NVS, OTA. Page navigation moves into `deckd-core` so deckd and the panel share it.

**Tech Stack:** Rust (stable for crates, `esp-1.93` for firmware), esp-idf-svc 0.54 (HTTP client/server, WebSocket client, OTA, NVS), serde_json, sha2, ed25519-dalek.

**Spec:** `docs/superpowers/specs/2026-11-23-esp32-panel-design.md` (plan 1: `docs/superpowers/plans/2026-11-23-panel-core-and-spike.md`)

## Global Constraints

- Panel is standalone: talks to HA itself, never depends on the deckd Pi.
- Config source `http://<ha>/local/deckpanel/<panel-name>.toml`, fetched at boot and on a reload gesture, cached in flash; on failure keep the cache and show an error banner. The file holds no secrets.
- Device settings in NVS namespace `deckpanel` only: `panel_name` (existing key), `wifi_ssid`, `wifi_psk`, `ha_url`, `ha_token`. Never in the repo or the TOML.
- `${HA_TOKEN}` is only ever sent to the origin of `ha_url` from NVS (spec "Token scope"); origins are compared after a real URL parse that rejects userinfo; action requests never follow redirects.
- Threat model `docs/superpowers/specs/2026-11-23-panel-threat-model.md` is binding: every class's proving test lives in the task named there.
- While HA is disconnected every key holds its last known value; `unknown_text` only for a `label_entity` that never had a value; a status dot shows "disconnected".
- Optimistic flip on press, held 3 s (`HOLD_MS = 3000`), same as deckd.
- No `shell` action, no `icon` on the panel; layout must be `4x4`; fonts must be embedded (`font_available`).
- No flash encryption, no secure boot (Jay). OTA images must carry an ed25519 signature (this plan, threat model A3).
- No `#[allow]`, no swallowed errors, no `unwrap`/`expect`/panic in firmware non-test code; numeric conversions via `ToPrimitive`/`try_from`.
- Secrets never printed: no `Debug`/`Display` on secret-holding types; scripts load via `with-env`.
- Target dirs: `/Volumes/SAMSUNG-4TB/cargo-target/deckd` (host; the SanDisk until 2026-11-29), `.../deckd-esp` (firmware). Firmware toolchain `esp-1.93` (`~/export-esp-1.93.sh`).
- Only hyphen-minus dashes. No `Co-Authored-By`. Scoped tests per task; one `full-suite` at the merge point.
- Board on `/dev/cu.usbmodem103401`, IP 10.0.9.13, HA at `http://10.0.9.11:8123`, HA files via `ssh homelab-ha` (`/config/www/`).

## Review Focus

1. HA restarts or the WebSocket drops mid-use: keys keep their state, the dot turns "disconnected", reconnect re-authenticates and re-subscribes without a reboot - Task 5 test `disconnect_keeps_states`, Task 9 device check.
2. A tapped action fails (HA 401/timeout): the UI never blocks and the optimistic flip falls back to the real state after 3 s - Task 5 test `flip_reverts_after_hold_without_confirmation`.
3. The config URL returns 404, an HTML error page, bad TOML or a huge body: panel keeps the cached config and shows the banner - Task 4 tests `rejects_oversized`, `rejects_non_toml`, Task 8 device check with a 404.
4. Touching a dimmed screen: the first touch only wakes it, it never fires an action - Task 6 test `first_touch_after_idle_only_wakes`.
5. A finger resting, sliding between keys or bouncing: one action per deliberate tap, no action when the finger lifts on a different key - Task 6 tests `tap_fires_once_on_release`, `slide_to_other_key_cancels`.

---

### Task 1: Threat model

**Files:** Create `docs/superpowers/specs/2026-11-23-panel-threat-model.md`

Contents (decisions fixed here; the file states them with one proving test each, named so later tasks implement them):

- **Entry points:** touch; HTTP GET config from `/local/`; HA WebSocket (`/api/websocket`); HTTP action POSTs; OTA HTTP server (`POST /ota` on port 8080, new listener); USB serial/JTAG; NVS (physical); Wi-Fi association.
- **Credentials:** Wi-Fi PSK (NVS, also kept by the Wi-Fi driver in `nvs.net80211`); HA token of a dedicated non-admin HA user `deckpanel-jh-desk` (NVS); OTA signing key ed25519 (private: 1Password Homelab `[api] deckpanel-ota-signing`, public: compiled into firmware).
- **Classes, invariant, proving test:**
  - A1 token exfiltration via spoofed config -> token only to the NVS HA origin -> `token_never_sent_to_foreign_origin` (Task 4).
  - A2 hostile config (size, encoding, TOML) -> 64 KiB cap, parse/check failure keeps the cache -> `rejects_oversized`, `rejects_non_toml` (Task 4).
  - A3 unsigned/tampered firmware via OTA -> image applied only after ed25519 verify over its SHA-256 -> `tampered_image_rejected` (Task 5) + device check (Task 10).
  - A4 bricking update -> bootloader rollback; new image marked valid only after display + Wi-Fi up -> device check (Task 10).
  - A5 secrets in logs -> secret types without `Debug`/`Display`; boot log grep for the token/PSK -> device check (Task 8), `test-provision.sh` (exists).
  - A6 MITM on VLAN 9 (plain HTTP/WS) -> accepted, same as the Pi; revisit if HA gets TLS.
  - A7 physical USB/NVS readout -> accepted (Jay: internal only); tokens rotatable.
  - A8 OTA endpoint abuse (oversize, parallel, slow) -> size cap = slot size, one update at a time, 30 s receive timeout -> device check (Task 10).
- **Not covered:** denial of service by Wi-Fi jamming; HA itself compromised.

- [ ] **Step 1:** Write the file. **Step 2:** Commit `docs: panel threat model`.

### Task 2: `deckd-panel-logic` crate + host-tested hardware helpers

**Files:**
- Create: `crates/panel/Cargo.toml` (name `deckd-panel-logic`, deps `deckd-core` with `default-features = false, features = ["font-jb-bold", "font-jb-extrabold"]`, `serde`, `serde_json`, `thiserror`, `num-traits`), `crates/panel/src/lib.rs`, `crates/panel/src/hw.rs`
- Modify: root `Cargo.toml` members (+ `crates/panel`); `firmware/esp32-s3/Cargo.toml` (dep `deckd-panel-logic = { path = "../../crates/panel" }`); firmware `touch.rs`, `display.rs`, `board.rs`, `wifi.rs` (use the moved functions); `.github/workflows/ci.yml` (add `rustfmt --check --edition 2021 firmware/esp32-s3/src/*.rs`)

Note: in the root workspace, feature unification gives `deckd-core` all fonts for host tests; that is fine. Tests in this crate that depend on the panel font set use `font_available` results computed at runtime, not cfg.

**Interfaces (Produces):** in `deckd_panel_logic::hw`: `to_screen(raw_x: u16, raw_y: u16, screen: Size) -> (u16, u16)`, `rgb565(r: u8, g: u8, b: u8) -> u16`, `backlight_pwm(pct: u8) -> Result<u8, HwError>`, `format_mac(mac: [u8; 6]) -> String` - same signatures and behaviour as today's firmware versions (copy their current orientation constants).

- [ ] **Step 1: Tests** in `hw.rs`: `to_screen_corners` (raw corners map to the screen corners the spike verified: top-left touch -> key 0 region, bottom-right -> key 15 region, using `Layout::Grid4x4.key_at`), `to_screen_clamps_out_of_range`, `rgb565_primaries` (`rgb565(255,0,0)==0xF800`, `(0,255,0)==0x07E0`, `(0,0,255)==0x001F`, `(255,255,255)==0xFFFF`), `backlight_pwm_bounds` (0 and 100 valid, 101 error), `format_mac_lowercase_colons` (`[0x44,0xbd,0x8d,0xf7,0x22,0xbc]` -> `"44:bd:8d:f7:22:bc"`).
- [ ] **Step 2:** `cargo test -p deckd-panel-logic` FAIL, move the code, PASS. Firmware builds (`. ~/export-esp-1.93.sh && cargo build --release` in `firmware/esp32-s3`).
- [ ] **Step 3:** Commit `refactor: host-tested panel helpers in deckd-panel-logic`.

### Task 3: Page stack in `deckd-core`

**Files:** Create `crates/core/src/page.rs`; modify `src/page/mod.rs` (re-export or thin wrapper keeping deckd's logging), `src/daemon.rs` imports.

**Interfaces (Produces):** `deckd_core::page::PageStack { pub fn new(home: &str) -> Self; pub fn current(&self) -> &str; pub fn navigate_to(&mut self, page: &str); pub fn back(&mut self) -> bool; pub fn home(&mut self); pub fn set_home(&mut self, home: &str); pub fn button_for_key<'a>(&self, cfg: &'a AppConfig, key: u8) -> Option<&'a ButtonConfig> }`. No logging in core; deckd logs around the calls as today.

- [ ] **Step 1:** Move deckd's `navigation_stack` test to core plus `back_at_home_is_noop` and `button_for_key_on_subpage`. **Step 2:** FAIL then PASS (`cargo test -p deckd-core && cargo test -p deckd`, goldens unchanged). **Step 3:** Commit `refactor: page stack in deckd-core`.

### Task 4: Panel config check and token scope

**Files:** Create `crates/panel/src/config.rs`; test fixtures `crates/panel/tests/fixtures/{good.toml,shell.toml,foreign_token.toml,inter_font.toml}`.

**Interfaces (Produces):**
- `pub const MAX_CONFIG_BYTES: usize = 32_768;` (deckd's config is ~8 KiB; 32 KiB leaves room for NVS to write the new blob before erasing the old one in the 128 KiB `panelcfg` partition)
- `pub struct HaOrigin` (scheme + host + port, parsed from `ha_url`; `HaOrigin::parse(url: &str) -> Result<HaOrigin, PanelError>`; `fn matches(&self, url: &str) -> bool`).
- `pub struct HaToken(String)` - no `Debug`/`Display`/`Clone` derive; `HaToken::new(String)`, `fn expose(&self) -> &str` (doc: only for the Authorization header).
- `pub fn check_panel_config(bytes: &[u8], ha_url: &str) -> Result<AppConfig, Vec<PanelError>>`: rejects size > MAX, non-UTF-8, TOML/validate errors (via `deckd_core::config::parse` after `expand_vars` with lookup `HA_URL -> ha_url`, `HA_TOKEN` left literal), layout other than 4x4, any `shell` action, any `icon`, fonts where `!font_available` (button `font` and `defaults.font`), and any `http` action whose headers/body/url contain `${HA_TOKEN}` while its expanded url origin does not match `HaOrigin`. Collects all errors, each naming page and key.
- `pub struct ResolvedRequest { pub method: String, pub url: String, pub headers: Vec<(String, String)>, pub body: Option<String> }` - no `Debug` (may hold the token).
- `pub fn resolve_http(action: &ActionConfig, origin: &HaOrigin, token: &HaToken) -> Result<ResolvedRequest, PanelError>`: substitutes `${HA_TOKEN}` only when `origin.matches(url)`, else returns `PanelError::TokenScope`.
- `pub fn referenced_entities(cfg: &AppConfig) -> BTreeSet<String>` over all pages (`state_entity`, `label_entity`, `count_entities`).

- [ ] **Step 1: Tests:** `accepts_good_config`, `rejects_oversized` (32_769 bytes), `rejects_non_toml` (`b"<html>404</html>"`), `rejects_non_utf8` (`[0xff, 0xfe, 0x00]`), `origin_rejects_userinfo` (`${HA_URL}@evil/x` expands to `http://10.0.9.11:8123@evil/x` -> not the HA origin; also `http://user@10.0.9.11:8123/x` rejected), `resolved_request_type_is_not_debug` (compile-time via `static_assertions::assert_not_impl_any!(ResolvedRequest: Debug, Display, Clone)` and the same for `HaToken`; dev-dep `static_assertions`), `rejects_shell_action`, `rejects_3x5_layout`, `rejects_unembedded_font` (font `"nope"`; the check must call `font_available`, so on the device build `jb-thin` is rejected too - host tests see all fonts through feature unification), `token_never_sent_to_foreign_origin` (url `http://evil:8123/x` with `${HA_TOKEN}` header -> error; `resolve_http` returns `TokenScope`), `token_resolved_for_ha_origin` (`ha_url = "http://10.0.9.11:8123"`, url `${HA_URL}/api/services/switch/toggle` -> header `Bearer <token>`), `origin_match_is_exact` (`http://10.0.9.11:8123.evil` and `https://10.0.9.11:8123` do not match), `referenced_entities_all_pages`, `errors_name_page_and_key`.
- [ ] **Step 2:** FAIL, implement, PASS (`cargo test -p deckd-panel-logic`). **Step 3:** Commit `feat(panel): config check and token scope`.

### Task 5: HA WebSocket protocol, state cache, OTA signature

**Files:** Create `crates/panel/src/ha.rs`, `crates/panel/src/state.rs`, `crates/panel/src/ota.rs`, `crates/panel/src/bin/deckpanel-sign.rs`; deps `sha2`, `ed25519-dalek` (default-features off, `std`).

**Interfaces (Produces):**
- `ha::auth_message(token: &HaToken) -> String`; `ha::subscribe_message(id: u32, entities: &BTreeSet<String>) -> String` (`{"id":id,"type":"subscribe_entities","entity_ids":[...]}`);
  `ha::parse(text: &str) -> HaMessage` with `enum HaMessage { AuthRequired, AuthOk, AuthInvalid, Result { id: u32, success: bool }, Entities(Vec<(String, Option<String>)>), Other }` - `Entities` from an `event` with `a` (`{"<id>":{"s":"on",...}}` -> Some), `c` (`{"<id>":{"+":{"s":"off"}}}` -> Some; a `c` without `+.s` is ignored), `r` (`["<id>"]` -> None).
- `ha::MAX_WS_MESSAGE: usize = 32_768`; `ha::parse` returns `HaMessage::Other` for longer input without parsing it (A10).
- `ota::accept_version(running: &str, candidate: &str) -> bool`: both `X.Y.Z` (semver core only); true only when candidate is strictly greater; unparseable either side -> false (fail closed). Same-version reinstalls go over USB (A9, Jay-visible ruling).
- `state::StateCache { pub fn new(referenced: BTreeSet<String>) -> Self; pub fn apply(&mut self, entity: &str, state: Option<&str>, now_ms: u64) -> bool; pub fn press(&mut self, entity: &str, now_ms: u64) -> String; pub fn tick(&mut self, now_ms: u64) -> bool; pub fn states(&self) -> &HashMap<String, String>; pub fn set_connected(&mut self, up: bool); pub fn connected(&self) -> bool }`. `press` flips `on`<->`off` (unknown -> `on`), records the confirmed value and a pending flip until `now + HOLD_MS`. `apply` during the hold: a push equal to the flip confirms it (pending cleared); a push that differs is stored as confirmed but the flip stays visible until the hold ends. `tick` ends expired holds and shows the confirmed value; returns whether anything visible changed. `apply(.., None, ..)` (entity removed) keeps the last value (hold-last-known). `apply` ignores entity ids not in `referenced` (A10, bounded memory). `set_referenced(BTreeSet<String>)` replaces the set on config reload and drops states no longer referenced.
- `ota::ImageHasher` (streaming SHA-256: `new`, `update(&mut self, &[u8])`, `finish(self) -> [u8; 32]`); `ota::verify(digest: &[u8; 32], sig: &[u8; 64], pubkey: &[u8; 32]) -> Result<(), PanelError>` (ed25519 over the 32-byte digest).
- Host bin `deckpanel-sign <image.bin>`: reads the 32-byte hex seed from env `DECKPANEL_OTA_SIGNING_KEY`, prints the 128-hex signature to stdout and nothing else; errors never include the key.

- [ ] **Step 1: Tests** (use payloads shaped exactly like HA's `subscribe_entities` events): `parse_auth_flow`, `parse_initial_add`, `parse_change_plus_s`, `parse_change_attributes_only_ignored`, `parse_remove`, `parse_garbage_is_other`, `subscribe_message_lists_sorted_entities`; state: `press_flips_unknown_to_on`, `confirming_push_ends_hold`, `contradicting_push_waits_for_hold` (press at 0, push old value at 100 -> visible stays flipped; `tick(3001)` -> visible = pushed value), `flip_reverts_after_hold_without_confirmation`, `disconnect_keeps_states` (`set_connected(false)` leaves `states()` unchanged), `remove_keeps_last_value`, `unreferenced_entity_ignored`, `oversized_message_dropped` (32_769-byte input -> `Other`); ota: `valid_signature_accepted` (keypair from a fixed test seed), `tampered_image_rejected` (one byte changed), `wrong_key_rejected`, `hasher_matches_one_shot`, `older_version_rejected` (`0.2.0` running, `0.1.9` candidate), `same_version_rejected`, `newer_version_accepted`, `unparseable_version_rejected` (`"0.2"`, `""`, `"v1.0.0"`); sign bin: `sign_never_prints_key` (run the bin via `std::process::Command` with a bad seed and with a missing file; stdout+stderr must not contain the seed string).
- [ ] **Step 2:** FAIL, implement, PASS. Clippy for the crate with `--all-targets`. **Step 3:** Commit `feat(panel): HA protocol, state cache with optimistic hold, OTA signature`.

### Task 6: Gestures and idle

**Files:** Create `crates/panel/src/input.rs`.

**Interfaces (Produces):** `pub const LONG_PRESS_MS: u64 = 3000; pub const IDLE_DIM_MS: u64 = 60_000; pub const DIM_PCT: u8 = 10;`
`PressTracker { pub fn new() -> Self; pub fn update(&mut self, touch: Option<(u16, u16)>, now_ms: u64) -> Option<Gesture> }` with `enum Gesture { Tap(u8), LongPress }` (uses `Layout::Grid4x4.key_at` on `SCREEN 480x480`): `Tap` on release when down and up are on the same key and held < LONG_PRESS_MS; `LongPress` once when held >= LONG_PRESS_MS anywhere (then no Tap on release).
`Idle { pub fn new(now_ms: u64) -> Self; pub fn on_touch(&mut self, now_ms: u64) -> TouchOutcome; pub fn brightness(&self, now_ms: u64, full: u8) -> u8 }` with `enum TouchOutcome { Wake, Pass }`: a touch while dimmed returns `Wake` (and resets), otherwise `Pass`.

- [ ] **Step 1: Tests:** `tap_fires_once_on_release`, `held_finger_no_repeat`, `slide_to_other_key_cancels`, `gap_release_cancels`, `long_press_fires_once_at_3000`, `long_press_suppresses_tap`, `first_touch_after_idle_only_wakes`, `brightness_dims_after_60s`.
- [ ] **Step 2:** FAIL, implement, PASS. **Step 3:** Commit `feat(panel): tap, long-press and idle logic`.

### Task 7: HA user, token and OTA key (controller with Jay)

Not code. Requires Jay's go before each credential is created.

- [ ] **Step 1:** Create HA user `deckpanel-jh-desk` (non-admin, local only) and a long-lived token for it; store as 1Password Homelab `[api] homeassistant-deckpanel-jh-desk`; add `DECKPANEL_JH_DESK_HA_TOKEN` to `~/Git/.env`; update `credentials.md`. Verify: `with-env DECKPANEL_JH_DESK_HA_TOKEN -- curl` to `http://10.0.9.11:8123/api/` returns `{"message":"API running."}` and calling `switch.toggle` on the Server switch works (then toggle back).
- [ ] **Step 2:** Generate the ed25519 OTA signing seed in 1Password Homelab `[api] deckpanel-ota-signing` (32 random bytes, hex), add `DECKPANEL_OTA_SIGNING_KEY` to `.env`, derive the public key and commit it as `firmware/esp32-s3/ota-pubkey.hex`.

### Task 8: Firmware settings, partitions and config fetch

**Files:** Modify `firmware/esp32-s3/partitions.csv`, `src/wifi.rs` -> `src/settings.rs` (all NVS reads), `tools/provision.sh` + `tools/test-provision.sh`; create `src/config_store.rs`, `src/fetch.rs`.

**Decisions:** partitions: `nvs 0x9000 0x6000`, `otadata 0xf000 0x2000`, `ota_0 0x20000 0x7E0000`, `ota_1 0x800000 0x7E0000`, `panelcfg data nvs 0xFE0000 0x20000` (cached config blob, namespace `config`, key `toml`). Provisioning adds `ha_url` (from env `DECKPANEL_HA_URL`, default `http://10.0.9.11:8123`) and `ha_token` (from `DECKPANEL_JH_DESK_HA_TOKEN`), same no-trace rules; `test-provision.sh` asserts the token never appears in a `bash -x` trace.

**Interfaces (Produces):** `settings::Settings { panel_name: String, ha_url: String, ha_token: HaToken, wifi: Credentials }` (no `Debug`/`Display`/`Clone`; enforced with `static_assertions::assert_not_impl_any!` in the firmware crate, checked at compile time) via `settings::load(nvs) -> Result<Settings>`; `config_store::{load_cached(part) -> Result<Option<Vec<u8>>>, store(part, &[u8]) -> Result<()>}`; `fetch::config(settings) -> Result<Vec<u8>>` (GET `{ha_url}/local/deckpanel/{panel_name}.toml`, status 200 required, no redirects, body read in chunks and aborted as soon as it exceeds `MAX_CONFIG_BYTES` regardless of `Content-Length`, 10 s timeout).

- [ ] **Step 1:** Implement; boot order: settings -> display -> cached config (render) -> Wi-Fi -> fetch -> `check_panel_config` -> on Ok store + render, on Err keep cache + red banner text "config: <first error>" across the top key row for 10 s.
- [ ] **Step 2:** Host: `cargo test -p deckd-panel-logic`, `bash tools/test-provision.sh`. Device: full flash (partition table changed) + provision; with no file on HA -> log `config: HTTP 404` + banner, no reboot; a 100 KiB file on HA -> `config: too large`, cached config kept; boot log contains neither the PSK nor the token (grep the 60 s monitor capture for both via `with-env`, count must be 0, never print them).
- [ ] **Step 3:** Commit `feat(firmware): settings, config fetch and flash cache`.

### Task 9: Firmware runtime: HA WebSocket, actions, pages, idle

**Files:** Create `src/ha_ws.rs`, `src/actions.rs`, `src/ui.rs`; modify `src/main.rs`, `src/wifi.rs`, `src/touch.rs`.

**Decisions:** three threads joined by `std::sync::mpsc`: UI (owns display, touch, `PressTracker`, `Idle`, `PageStack`, `StateCache`; 20 ms loop), HA WebSocket (esp-idf-svc `EspWebSocketClient` to `ws://<ha>/api/websocket`; auth -> subscribe `referenced_entities`; sends `Entities` and connection up/down to UI; reconnect with backoff 1, 2, 4 ... 60 s), action worker (receives `ResolvedRequest`, runs `EspHttpConnection` with 5 s timeout and redirects disabled, logs status, never the headers). WebSocket buffer/message limit `ha::MAX_WS_MESSAGE`; log the byte size of the first `subscribe_entities` event (if it exceeds the cap, raise the cap with a ruling rather than losing state); redirects disabled through the client config field (`disable_auto_redirect` / no follow), verified by code review and named in the task report; `StateCache::new(referenced_entities(cfg))`. ESP-IDF log level for `esp-http-client`, `websocket_client` and `httpd` stays at INFO or lower (debug logs headers). Wi-Fi: power save off; reconnect with the same backoff. Touch I2C errors logged at most once per 30 s. Rendering: only keys whose visible state changed; status dot = 8 px circle at the top-right corner of key 3's cell gap (green connected, red disconnected). Long-press: refetch config (Task 8 path). Navigate/back/home via `PageStack`; tap on a key with `state_entity` calls `StateCache::press` before queueing the action.

- [ ] **Step 1:** Implement. Host tests stay green (`cargo test -p deckd-panel-logic`); firmware clippy clean.
- [ ] **Step 2: Device checks with Jay** (controller): with the Task 11 config deployed: tapping Server toggles the switch and the key flips within 100 ms; a toggle made in the HA UI shows on the panel within 2 s; Plants folder opens and Back returns; Keller temperature shows a value; dim after 60 s, first touch only wakes; `ha core restart` -> dot red, keys keep state, dot green again after HA is back, toggles work again. A5 repeat: provision a wrong token once (`auth_invalid` path) and trigger an action that gets HTTP 401; grep the monitor capture for the real token and PSK via `with-env` (count 0, never printed); then re-provision the right token.
- [ ] **Step 3:** Commit `feat(firmware): HA WebSocket state, actions, pages and idle`.

### Task 10: Signed OTA updates

**Files:** Create `src/ota.rs` (firmware), `tools/ota.sh`; modify `sdkconfig.defaults` (`CONFIG_BOOTLOADER_APP_ROLLBACK_ENABLE=y`, `CONFIG_HTTPD_MAX_REQ_HDR_LEN=1024`), `src/main.rs`, README.

**Decisions:** HTTP server on port 8080, only `POST /ota` registered (every other method/path, HEAD included, gets the server's 404/405 with no side effects), 30 s receive timeout, at most 2 open sockets; boot order: bind the listener first, and while the running image is still pending verification the handler answers 503 without writing anything; then mark the running image valid once display is up, Wi-Fi connected and the listener bound; only then does `POST /ota` accept uploads. Versions come from `esp_app_desc` on both sides (the firmware declares `esp_app_desc!()` so the descriptor carries `CARGO_PKG_VERSION`); version check (`accept_version`, running descriptor vs the candidate's descriptor read from the received bytes) runs after the signature verify and both gate `set_boot`; header `X-Deckpanel-Signature: <128 hex>`, body = app image (`espflash save-image --chip esp32s3 --flash-size 16mb`); reject `Content-Length` > slot size or missing; one update at a time (second request gets 409); stream into `EspOta` while hashing with `ImageHasher`; verify with the compiled-in `ota-pubkey.hex` before `complete()`; on failure `abort()` and respond 400 with a fixed message; on success respond 200 and reboot after 1 s. An image that never gets marked valid is rolled back by the bootloader on the next reset. Every OTA test image (including `rollback-test`) needs a higher `version` in Cargo.toml than the running one. `tools/ota.sh <ip>` builds, saves the image, signs it with `with-env DECKPANEL_OTA_SIGNING_KEY -- deckpanel-sign`, and `curl`s it.

- [ ] **Step 1:** Implement; log the app version (`CARGO_PKG_VERSION` + git short sha from build.rs) at boot.
- [ ] **Step 2: Device checks:** `curl -I` and `GET /` and `GET /ota` on 8080 -> 404/405, nothing logged as an update; an upload sent to a signed image built with feature `pending-hold-test` (keeps the image pending for 30 s after the listener binds) -> 503, nothing written; two parallel uploads -> second gets 409; a client that sends headers then stalls -> closed after 30 s; same version re-signed -> rejected (A9); wrong signature (sign with a throwaway key) -> 400, panel keeps running the old version; correct signature -> reboot into the new version (log shows new sha); a 10 MB body -> rejected before any write; a signed test image built with feature `rollback-test` (parks before Wi-Fi, so it is never marked valid) -> after a reset the bootloader runs the previous version again.
- [ ] **Step 3:** Commit `feat(firmware): signed OTA updates with rollback`.

### Task 11: The jh-desk config (homelab repo)

**Files:** Create `~/Git/cvrt-jh/tech/homelab/configs/deckpanel/jh-desk.toml`, `configs/deckpanel/README.md`; create host bin `crates/panel/src/bin/deckpanel-check.rs` (`deckpanel-check <file> --ha-url <url>`: runs `check_panel_config`, prints errors or `config OK: N pages, M buttons`, exit 1 on error).

**Decisions:** copy every button from every page of `configs/deckd/config.toml`; `[deckd] layout = "4x4"`; same key indices (0-14 flow row by row on 4x4, key 15 empty); urls become `${HA_URL}/api/...`; font sizes x 1.58 rounded (keys 72 -> 114 px: 14->22, 20->32, 22->35, 56->88); colors unchanged. Deploy: `scp` to `homelab-ha:/config/www/deckpanel/jh-desk.toml`.

- [ ] **Step 1:** `deckpanel-check` test: `check_cli_ok_and_error` (good fixture exit 0, shell fixture exit 1).
- [ ] **Step 2:** Write the config; `cargo run -p deckd-panel-logic --bin deckpanel-check -- configs/deckpanel/jh-desk.toml --ha-url http://10.0.9.11:8123` -> `config OK`.
- [ ] **Step 3:** Deploy, long-press the panel, Jay checks every key against the Stream Deck; adjust font sizes if text clips (fix in the file, re-check, redeploy).
- [ ] **Step 4:** Commit in the homelab repo `feat(deckpanel): jh-desk config`; deckd repo commit for the bin.

### Task 12: Docs, CI, merge

- [ ] **Step 1:** README panel section (config URL, settings, provisioning, OTA), firmware README, deckd `CLAUDE.md`, CHANGELOG, deckd memory `panel-hardware.md` + `open-work.md` (remove done items), homelab `CLAUDE.md` + memory (`deckd-pi`/new `deckpanel` note), `configs/deckpanel/README.md`.
- [ ] **Step 2:** CI: `cargo test -p deckd-panel-logic`, firmware `rustfmt --check` (Task 2), `test-provision.sh`.
- [ ] **Step 3:** Merge point: `full-suite --reason "merge: panel firmware" -- cargo test --workspace`; PR; CI green; merge.

## Standards Compliance

Verified against `~/Git/cvrt-jh/standards/`:
- [x] repo-checklist.md - README, CHANGELOG, CI updated in Task 12. Pre-existing gaps (`.env.example`, `deny.toml`, cargo audit/deny in CI, `.gitignore` `.env`/`.DS_Store`) are a separate queued task (deckd memory `open-work.md`), not part of this plan (one subject per task).
- [x] saas-template.md - not applicable (embedded firmware + daemon, no web frontend).
- [x] security.md - threat model first (Task 1); strict clippy, no `allow`, `forbid(unsafe_code)` in the host crates (firmware keeps the documented `unsafe` FFI from plan 1); cargo audit is part of the queued standards task.
- [x] testing-fullstack.md - unit tests for every host-testable module (Tasks 2-6, 11), security tests for token scope and OTA signatures (Tasks 4, 5), device acceptance checks (Tasks 8-11); no frontend.
