# deckd panel: threat model

Date: 2026-11-23 (review fixes 2026-11-24). Scope: ESP32-S3 touch panel firmware
(`firmware/esp32-s3/`), per `2026-11-23-esp32-panel-design.md` and the plan
`docs/superpowers/plans/2026-11-23-panel-firmware.md`. Written before the
credential work (global rule 4). Each class has one invariant and proving tests;
later tasks implement them under the names given here.

Network: panel on IoT VLAN 9 (`cvrt-iot`), Home Assistant at
`http://10.0.9.11:8123` (plain HTTP, same as the Pi today). The UniFi firewall
allows IoT <-> Internal both ways, so every Internal host can reach the panel's
services and HA, not only VLAN 9 hosts. "On the network" below means both.

## Entry points

| # | Entry point | Who can reach it | Notes |
|---|---|---|---|
| E1 | Touch (GT911) | anyone at the panel | tap = `on_press`; physical presence |
| E2 | HTTP GET config, `http://<ha>/local/deckpanel/<name>.toml` | anyone on the network can read; whoever can write HA `www/` or MITM can change | no secrets in the file |
| E3 | HA WebSocket `/api/websocket` | HA (and a MITM) | entity state in, token out (auth message) |
| E4 | HTTP action POSTs (config-defined URLs) | the config author | may carry `${HA_TOKEN}` |
| E5 | OTA HTTP server, `POST /ota` on port 8080 | anyone on the network | no HTTP auth; the signature is the gate |
| E6 | USB serial/JTAG | physical access | plain reflash stays possible (no secure boot) |
| E7 | NVS (flash readout) | physical access | not encrypted |
| E8 | Wi-Fi association (`cvrt-iot`) | anyone with the PSK | WPA PSK shared by IoT devices |
| E9 | OTA server, any other method or path (HEAD, GET, ...) | anyone on the network | only `POST /ota` is registered; the rest get 404/405 with no side effects (device check, Task 10) |
| E10 | HTTP response parsing of E2 and E4 | whoever answers the request | status, headers, body from a possibly hostile server; bounded by A1, A2 |
| E11 | DHCP client | anyone on the L2 segment | on-path vector, see A6 |
| E12 | Config deploy path: `scp` to `homelab-ha:/config/www` | holder of the `homelab-ha` ssh key (`[ssh] homelab-home-assistant`, root on the HA host: can do far more than write the config) | the real trust anchor for E2 |
| E13 | Operator tools: `tools/provision.sh`, `tools/flash.sh`, `tools/ota.sh`, `deckpanel-sign`, `deckpanel-check` | a process running as jh on the Mac | handle secrets, see A5 |

The panel runs no mDNS responder and no other listener than E5.

## Credentials

| Credential | Stored | Who can read it | Rotation |
|---|---|---|---|
| Wi-Fi PSK | NVS namespace `deckpanel` (`wifi_psk`); also kept by the Wi-Fi driver in `nvs.net80211`; `~/Git/.env` `CVRT_IOT_WIFI_SSID`, `CVRT_IOT_WIFI_PSK`; 1Password `cvrt-iot` | E6/E7 access; the firmware; processes as jh on the Mac | change PSK on the UniFi SSID, update 1Password and `.env`, re-run `tools/provision.sh` on every panel |
| HA token (panel user `deckpanel-jh-desk`, non-admin) | NVS (`ha_token`); 1Password `[api] homeassistant-deckpanel-jh-desk`; `.env` `DECKPANEL_JH_DESK_HA_TOKEN` | E6/E7 access; the firmware; processes as jh | revoke in the HA user profile, create a new one, update 1Password and `.env`, re-provision that panel only |
| HA admin token `HA_TOKEN` (`[api] home-assistant`) | `.env`, 1Password | processes as jh | used once to create the panel user; never on a panel; rotate on HA if it leaks |
| OTA signing key (ed25519 seed) | private: 1Password Homelab `[api] deckpanel-ota-signing`, `.env` `DECKPANEL_OTA_SIGNING_KEY`; public: compiled into the firmware (`ota-pubkey.hex`) | seed: any process running as jh on the Mac; public: anyone | new key pair, new firmware flashed over USB (the old image only trusts the old key) |
| `ssh homelab-ha` key (1Password `[ssh] homelab-home-assistant`) | 1Password SSH agent | the agent's holder; root on the HA host (writes the config at E12, and far more) | rotate in 1Password and on the HA host |

HA has no scoped tokens: the panel token grants whatever a non-admin HA user can
do, which is almost every service and every state, including `button.kneipe_unlock`
(the door). The Pi's deckd already holds an admin token with the same or wider reach.

## Attack classes

### A1 Token exfiltration via spoofed config
- Threat: a forged `/local/` config points an action URL at a foreign host with
  `${HA_TOKEN}` in a header, or hides the host in userinfo (`http://<ha>@evil/`).
- Invariant: `${HA_TOKEN}` is allowed in header values only (in a URL or body
  the config check and `resolve_http` refuse it: ESP-IDF logs a URL it cannot
  parse in full). It is expanded only for URLs whose origin equals the HA
  origin in NVS, compared on a real URL parse that rejects userinfo; any other
  origin gets no token and fails the config check. Action requests and the config
  fetch never follow redirects; this is enforced by the HTTP client configuration
  and code review only (no failing check is possible against HA).
- Tests: `token_never_sent_to_foreign_origin`, `origin_rejects_userinfo`,
  `origin_match_is_exact` (Task 4); redirect config reviewed in Tasks 8 and 9.

### A2 Hostile config (size, encoding, TOML)
- Threat: huge, non-UTF-8 or malformed config exhausts memory or replaces a good
  config with garbage.
- Invariant: cap `MAX_CONFIG_BYTES = 32_768` (NVS needs headroom to write the new
  blob before erasing the old one); the download aborts as soon as it exceeds the
  cap regardless of `Content-Length`; a parse or `check` failure keeps the cached
  config and shows the error banner. A valid but hostile config (thousands of
  entities) is bounded by the same 32 KiB cap.
- Tests: `rejects_oversized`, `rejects_non_toml`, `rejects_non_utf8` (Task 4);
  device check with a 100 KiB file (Task 8).

### A3 Unsigned or tampered firmware via OTA
- Threat: someone on the network pushes their own image to `POST /ota`.
- Invariant: an image is applied (`set_boot`) only after an ed25519 signature
  verifies over its SHA-256 against the compiled-in public key. Boot order: the
  listener binds first; while the running image is pending verification the
  handler answers 503 and writes nothing; only after the image is marked valid
  does `POST /ota` accept uploads.
- Tests: `tampered_image_rejected`, `wrong_key_rejected` (Task 5); device checks
  (Task 10), including an upload during the pending window -> 503.
- Accepted: an unsigned upload still erases the inactive slot (flash wear);
  bounded by one-at-a-time and the receive timeout.

### A4 Bricking update
- Threat: a signed but broken image leaves the panel unusable.
- Invariant: bootloader rollback is on; a new image is marked valid only once the
  display is up, Wi-Fi is connected and the OTA listener is bound, otherwise the
  next reset returns to the old slot.
- Test: device check with the `rollback-test` image (Task 10).

### A5 Secrets in logs
- Threat: PSK, HA token or signing seed printed on the console, in a build or
  shell trace, or in an error message.
- Invariant: `HaToken`, `ResolvedRequest` (Task 4) and `Settings` (Task 8) have no
  `Debug`, `Display` or `Clone` (compile-time checks); the signing tool never
  prints the key; HTTP, WebSocket and httpd log level is INFO or lower (debug logs
  headers); the boot log contains neither token nor PSK.
- Tests: `resolved_request_type_is_not_debug` (Task 4), `sign_never_prints_key`
  (Task 5), `tools/test-provision.sh` (extended in Task 8; no secret in a `bash -x` trace);
  log grep (count 0, never printed) in Task 8 and repeated in Task 9 with a wrong
  token and an HA 401.

### A6 MITM on the network (plain HTTP/WS, DHCP)
- Accepted (confirmed by Jay 2026-11-24). Same exposure as the Pi (HA on plain
  HTTP). An on-path attacker (including a rogue DHCP server) could read the token
  and state, or alter a config in flight. Blast radius: the non-admin token reaches
  nearly every service and state, including the door button. Revisit if HA gets TLS.

### A7 Physical USB or NVS readout
- Accepted (confirmed by Jay 2026-11-24; internal-only panels, no secure boot, no
  flash or NVS encryption). Worst case: the IoT PSK plus a non-admin HA token
  (same blast radius as A6), both rotatable. USB reflash with implant firmware is
  accepted too.

### A8 OTA endpoint abuse (oversize, parallel, slow)
- Threat: oversized upload, parallel uploads or a slow-loris client exhaust flash
  writes or RAM, or block updates.
- Invariant: `Content-Length` over the slot size or missing is rejected before any
  write; one update at a time (a parallel upload gets 409); 30 s receive timeout;
  at most 2 open sockets; only `POST /ota` is registered (E9).
- Test: device checks (Task 10).

### A9 Downgrade to an older signed image
- Threat: an old, validly signed image with a known flaw is pushed to `POST /ota`.
- Invariant: only a strictly greater `X.Y.Z` candidate is accepted
  (`ota::accept_version`, semver core only); an unparseable version fails closed.
  Both versions come from `esp_app_desc` (the firmware declares `esp_app_desc!()`);
  the candidate's is read from the received (hashed) bytes,
  checked after the signature verify, and both gate `set_boot`. A same-version
  reinstall goes over USB.
- Tests: `older_version_rejected`, `same_version_rejected`,
  `newer_version_accepted`, `unparseable_version_rejected` (Task 5); device check
  (Task 10).

### A10 Hostile WebSocket input
- Threat: a spoofed or compromised HA endpoint sends oversized messages or floods
  entity ids to exhaust memory.
- Invariant: `ha::MAX_WS_MESSAGE = 32_768`, longer input is dropped unparsed;
  `StateCache` ignores entity ids not referenced by the config; the firmware
  WebSocket buffer is limited to the same size.
- Tests: `oversized_message_dropped`, `unreferenced_entity_ignored` (Task 5);
  firmware buffer limit (Task 9), which also logs the size of the first
  `subscribe_entities` event to validate the 32 KiB cap.

## Not covered

- Denial of service by Wi-Fi jamming.
- Home Assistant itself compromised (it holds every device, the panel adds nothing).
- A compromised build Mac: the signing seed is readable by any process running as
  jh, so such a process can sign firmware the panels accept.

## Decisions

1. Forged config calling any HA service at the HA origin: accepted (confirmed by Jay
   2026-11-24). Same trust as A6 (anyone who can spoof HA can already MITM it);
   limited by the dedicated non-admin HA user, which still reaches nearly every
   service and `button.kneipe_unlock`, like the Pi's admin token; pinning the
   config hash would defeat editing without a reflash.
2. Downgrade: not accepted, see A9.
3. OTA endpoint has no auth beyond the signature: accepted. The signature is the
   authentication; the endpoint only accepts signed images and caps size and
   concurrency (A8).
4. Reach of config fetch and OTA from the whole IoT and Internal side: accepted;
   the signature is the OTA gate. Jay may later add a firewall rule limiting who
   reaches the panel.
