# deckd panel: threat model

Date: 2026-11-23. Scope: ESP32-S3 touch panel firmware (`firmware/esp32-s3/`), per
the design `2026-11-23-esp32-panel-design.md`. Written before the credential work
(global rule 4). Each class has one invariant and one proving test; later tasks
implement the tests under the names given here.

Network: panel on IoT VLAN 9 (`cvrt-iot`), Home Assistant at
`http://10.0.9.11:8123` (plain HTTP, same as the Pi today).

## Entry points

| # | Entry point | Who can reach it | Notes |
|---|---|---|---|
| E1 | Touch (GT911) | anyone at the panel | tap = `on_press`; physical presence |
| E2 | HTTP GET config, `http://<ha>/local/deckpanel/<name>.toml` | anyone on VLAN 9 can read; whoever can write HA `www/` or MITM can change | no secrets in the file |
| E3 | HA WebSocket `/api/websocket` | HA (and a MITM on VLAN 9) | entity state in, token out (auth message) |
| E4 | HTTP action POSTs (config-defined URLs) | the config author | may carry `${HA_TOKEN}` |
| E5 | OTA HTTP server, `POST /ota` on port 8080 (new listener) | anyone on VLAN 9 | no HTTP auth; protection is the signature check |
| E6 | USB serial/JTAG | physical access | plain reflash stays possible (no secure boot) |
| E7 | NVS (flash readout) | physical access | not encrypted |
| E8 | Wi-Fi association (`cvrt-iot`) | anyone with the PSK | WPA PSK network shared by IoT devices |

## Credentials

| Credential | Stored | Who can read it | Rotation |
|---|---|---|---|
| Wi-Fi PSK | NVS namespace `deckpanel` (`wifi_psk`); also kept by the Wi-Fi driver in `nvs.net80211` | anyone with E6/E7 access; the firmware | change PSK on the UniFi SSID, update 1Password `cvrt-iot`, re-run `tools/provision.sh` on every panel |
| HA token | NVS (dedicated non-admin HA user `deckpanel-jh-desk`; 1Password `[api] homeassistant-deckpanel-jh-desk`, vault Homelab) | anyone with E6/E7 access; the firmware | revoke the token in the HA user profile, create a new one, update 1Password, re-provision that panel only |
| OTA signing key (ed25519) | private: 1Password Homelab `[api] deckpanel-ota-signing`; public: compiled into the firmware | private: Jay and the build machine; public: anyone | new key pair, new firmware flashed over USB (a key change cannot go over OTA, the old image only trusts the old key) |

HA has no scoped tokens: the token grants whatever the non-admin user can do.

## Attack classes

### A1 Token exfiltration via spoofed config
- Threat: a forged `/local/` config points an action URL at a foreign host with
  `${HA_TOKEN}` in a header, sending the token away.
- Invariant: `${HA_TOKEN}` is expanded only for URLs whose origin equals the HA
  origin in NVS; any other origin gets no token and fails the config check.
- Test: `token_never_sent_to_foreign_origin` (Task 4).

### A2 Hostile config (size, encoding, TOML)
- Threat: huge, non-UTF-8 or malformed config exhausts memory or replaces a good
  config with garbage.
- Invariant: 64 KiB cap on the download; a parse or `check` failure keeps the
  cached config and shows the error banner.
- Tests: `rejects_oversized`, `rejects_non_toml` (Task 4).

### A3 Unsigned or tampered firmware via OTA
- Threat: someone on VLAN 9 pushes their own image to `POST /ota`.
- Invariant: an image is applied (boot partition switched) only after an ed25519
  signature verifies over its SHA-256 against the compiled-in public key.
- Tests: `tampered_image_rejected` (Task 5); device check on a real panel (Task 10).

### A4 Bricking update
- Threat: a signed but broken image leaves the panel unusable.
- Invariant: bootloader rollback is on; a new image is marked valid only after the
  display and Wi-Fi are up, otherwise the next boot returns to the old slot.
- Test: device check (Task 10).

### A5 Secrets in logs
- Threat: PSK or HA token printed on the serial console or in an error message.
- Invariant: secret types implement neither `Debug` nor `Display`; the boot log
  contains neither the token nor the PSK.
- Tests: boot-log grep for the token and PSK, device check (Task 8);
  `tools/test-provision.sh` (exists; covers the provisioning script's own output).

### A6 MITM on VLAN 9 (plain HTTP/WS)
- Accepted. Same exposure as the Pi (HA on plain HTTP). An on-path attacker could
  read the token and state, or alter a config in flight. Revisit if HA gets TLS.

### A7 Physical USB or NVS readout
- Accepted (Jay: internal-only panels, no secure boot, no flash or NVS
  encryption). Worst case is the IoT PSK plus a non-admin HA token, both
  rotatable (see Credentials).

### A8 OTA endpoint abuse (oversize, parallel, slow)
- Threat: oversized upload, several parallel uploads or a slow-loris client
  exhaust flash writes, RAM or block updates.
- Invariant: body size capped at the app slot size; one update at a time (a second
  concurrent request is refused); 30 s receive timeout.
- Test: device check (Task 10).

## Not covered

- Denial of service by Wi-Fi jamming.
- Home Assistant itself compromised (it holds every device, the panel adds nothing).

## Open questions

1. Spoofed config against the HA origin: A1 stops the token leaving, but a forged
   config can still make the panel POST any HA service to the HA origin with the
   token (e.g. unlock a door button), since that origin is allowed. Whoever can
   write HA `www/` or MITM E2 can do this. Not in the brief; accept, or restrict
   action URLs to an allowlist/path prefix?
2. Downgrade: the signature check does not stop pushing an older, validly signed
   image with a known flaw to `POST /ota`. Is a monotonic version check wanted?
3. OTA is reachable by anyone on VLAN 9 (unauthenticated; only the signature
   gates it). A repeated valid upload can still reboot the panel. Accept, or add
   an HTTP auth secret?
4. The Wi-Fi PSK is shared by all IoT devices, so E8 alone gives access to E5 and
   E2. Accepted implicitly; confirm.
