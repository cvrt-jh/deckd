# deckd panel firmware (ESP32-S3-Touch-LCD-4)

Firmware for the Waveshare ESP32-S3-Touch-LCD-4 (480x480 ST7701S RGB panel, GT911 touch, CH32V003 helper, 16 MB flash, 8 MB octal PSRAM). It renders keys with `deckd-core` on a 4x4 grid. Status: in progress (screen, touch, Wi-Fi, settings, config fetch and flash cache, HA WebSocket state, actions, pages, idle dimming, signed OTA updates with rollback).

## Boot

The first log line names version, git sha, slot and OTA state, e.g. `deckd-panel 0.2.0 (2a1ee3a), slot ota_0, state valid` (`-dirty` when built with uncommitted changes).

Settings from NVS -> display -> cached config from flash (rendered at once) -> Wi-Fi driver -> OTA listener (port 8080) -> HA WebSocket thread, action worker -> UI loop. Once Wi-Fi is connected the running image is marked valid (see OTA). After the first Wi-Fi connect: `GET {HA origin}/local/deckpanel/{panel_name}.toml` -> `check_panel_config`. A config that passes is cached and rendered; on any failure the cached one stays and a dark red banner `config: <first error>` covers the top key row for 10 s (an error is never replaced by an info banner; the boot fetch shows no info banner when it works) (e.g. `config: HTTP 404`, `config: too large (over 32768 bytes)`).

The config fetch sends no token, follows no redirect (`follow_redirects_policy: FollowNone`; any status but 200 fails), stops one byte past 32 KiB whatever `Content-Length` says, rejects a body cut short of its `Content-Length`, and ends 10 s after the start: socket timeout = time left (at least 1 s), plus a watchdog thread that shuts the socket down at the deadline, because ESP-IDF's header and body reads loop over a server that drips bytes. Logging is pinned to INFO (`sdkconfig.defaults`), so client headers are never logged. The config lives on HA in `/config/www/deckpanel/<panel>.toml` and must set `[deckd.defaults] font` to an embedded weight (`jb-bold` or `jb-extrabold`).

## Runtime

Threads, joined by `std::sync::mpsc`:

| Thread | Stack | Job |
|---|---|---|
| UI (main task) | 32 KiB | 20 ms loop: touch (`PressTracker`), idle dimming, `PageStack`, `StateCache`, config fetch and long-press reload, key rendering |
| `wifi` | 8 KiB | connects, reconnects after 1, 2, 4 ... 60 s; power save off (`WIFI_PS_NONE`) |
| `ha` | 32 KiB | WebSocket `ws://<ha>/api/websocket`: auth, `subscribe_entities` for the referenced entities, state pushes and connection state to the UI; reconnect backoff as Wi-Fi |
| ESP-IDF WebSocket task | 8 KiB | only reassembles text messages (cap `ha::MAX_WS_MESSAGE`, 32 KiB; longer ones are dropped) and queues them without blocking |
| `actions` | 8 KiB | http actions of tapped keys |

- Keys: tap runs the key's action. `navigate`, `back`, `home` move through the pages; an `http` action goes to the action worker, and a key whose `state_entity` is a `switch`, `light`, `input_boolean` or `fan` flips at once (held 3 s until HA confirms). Long press (3 s, anywhere): fetch the config again; a changed valid config renews the HA subscription (new id), resets to the home page and redraws. Feedback in a grey info banner (`#2a2a2a`, white text, same area as the error banner) over the top row: `config: reloading ...` at once (the fetch can take up to 10 s), then for 2 s `config: reloaded` (changed) or `config: up to date` (unchanged); a failure shows the red error banner instead. The decision (text, style, duration per outcome) is `deckd_panel_logic::banner`. Only keys whose visible state changed are redrawn.
- Idle: the backlight dims to 10 % after 60 s without touch and turns fully off after 5 min; the touch that wakes a dimmed or off panel does nothing else (no tap, no long press).
- Blinking: while a key's `blink_entity` is `on` (a door rings) the key alternates every 500 ms between its normal and its "on" look (steady "on" while its `state_entity` is on); the phase is global, only the blinking keys are redrawn, into the preallocated key pixmap. A key rings only while the HA WebSocket is up (a state kept over an outage is no ring: no blink, no wake). Any ringing `blink_entity` restarts the idle timer each loop, so the backlight is full; the next touch then acts normally. Taps work as always. Logs `ui: door ringing, backlight full, keys blink` and `ui: ringing ended`. The decision (ring, phase, wake) is `deckd_panel_logic::blink::Blinker`.
- Display: two RGB565 framebuffers in PSRAM (2 x 460,800 bytes, `num_fbs = 2`). Keys and banners are drawn into the back buffer and shown together with one buffer swap, which the driver applies at the next frame start, so a page change appears in one frame instead of key by key. Before the next draw the firmware waits for that frame (`on_frame_buf_complete`, normally already past) and copies the last batch into the other buffer, so both stay equal. A redraw of 4 or more keys logs `ui: page '<id>': N keys rendered off-screen in X ms, shown at once (present Y ms)`; a back buffer sync of a quarter screen or more logs `display: back buffer synced, P px copied in C ms after a W ms flip wait`.
- Memory: of the 8 MB PSRAM the XIP copy of code and rodata (`CONFIG_SPIRAM_FETCH_INSTRUCTIONS`/`RODATA`; mostly the two font weights, 2.4 MB each) takes about 6.9 MB and the framebuffers 900 KiB, so the heap is small. The release profile (`opt-level = "z"`, fat LTO, one codegen unit) shrinks that copy by 320 KiB against `"s"`. Nothing large is allocated at runtime: all keys render into one preallocated 114 x 114 pixmap (`render_button_into`), the banner text is blended straight into the RGB565 back buffer (`render_text_coverage`), and the config download buffer is allocated once (32 KiB + 1). A global allocator (`src/heapwatch.rs`) tracks the largest Rust allocation. After init: `heap after init: F bytes free (internal I, PSRAM P), largest PSRAM block B, largest Rust allocation so far A` at INFO when F >= 512 KiB and B >= 128 KiB, else `heap after init: budget missed ...` at ERROR. After each long-press reload (banner, fetch, result banner, page redraw): `heap: reload: largest Rust allocation A bytes (limit 65536), min free M, now F free, largest PSRAM block B`, at ERROR when A is over 64 KiB. ESP-IDF's own allocations (HTTP, NVS, Wi-Fi) are not in A, only in M and F.
- Status dot: 8 px in the top-right corner of key 3, green while HA is authenticated and subscribed, red otherwise. Touch I2C errors are logged at most once per 30 s.
- Actions: the token is filled in only by the action worker (`resolve_http`, HA origin only); methods GET, POST, PUT, DELETE (any case), anything else is refused without a request; redirects are not followed (`FollowNone`); 5 s socket timeout; the log names page, key, method and status, never the URL, a header or the body.
- WebSocket: the auth message is sent right after the upgrade and zeroized; ESP-IDF 5.5.3's WebSocket transport keeps HA's `auth_required` (it arrives in the same TCP segment as the 101 response) in its handshake buffer, which its `poll_read` ignores, so waiting for it would hit HA's 10 s auth timeout. The client follows a 3xx on the upgrade by itself (`esp_websocket_client` 1.8, no setting); the firmware creates one client per session with auto-reconnect off, and a second connect attempt on a client (a redirect) means the token is never sent on it. With no referenced entity nothing is subscribed (an empty `entity_ids` would subscribe to all). An event is applied only when its id is the current subscription's. The size of the first `subscribe_entities` event is logged.
- The WebSocket client is the managed component `espressif/esp_websocket_client` (`Cargo.toml` `extra_components`, resolved version pinned in `components_esp32s3.lock`).

Pins, the ST7701S init sequence and the helper protocol come from Waveshare's official BSP `waveshare/esp32_s3_touch_lcd_4` 3.0.0 (demo repo <https://github.com/waveshareteam/ESP32-S3-Touch-LCD-4>); each constant carries its source in `src/board.rs`, `src/display.rs`, `src/touch.rs`.

## Toolchain

The Xtensa Rust toolchain is pinned to **1.93.0.0** (`rust-toolchain.toml`, channel `esp-1.93`):

- 1.94.0.2 to 1.98.0.0 (LLVM 21) abort compiling `tiny-skia` with `Cannot select: XtensaISD::PCREL_WRAPPER` (esp-rs/rust#277, #282; espressif/llvm-project#127).
- 1.98.1.0 and later fix that, but silently miscompile bytes of a static's address (esp-rs/rust#283, open).

Move to the plain `esp` channel once #283 is fixed. Install the pinned toolchain next to any other:

```sh
espup install --toolchain-version 1.93.0.0 --name esp-1.93 --std --targets esp32s3 \
  --export-file ~/export-esp-1.93.sh
```

ESP-IDF v5.5.3 and its tools are fetched by `esp-idf-sys` into `~/.espressif` on the first build (about 4 GB, about 11 minutes).

With a git `url.<ssh>.insteadOf https://github.com/` rewrite, the managed checkout's remote never matches the URL esp-idf-sys expects, so it deletes and re-clones ESP-IDF each time its build script re-runs (e.g. after an `sdkconfig.defaults` change). Build with `IDF_PATH=$HOME/.espressif/esp-idf/v5.5.3` to use the existing checkout as is (its submodules must sit at the pinned commits: `git submodule status --recursive` shows no `+` or `-`).

## Build

```sh
cd firmware/esp32-s3
. ~/export-esp-1.93.sh
CARGO_TARGET_DIR=/path/to/target cargo build --release
CARGO_TARGET_DIR=/path/to/target cargo clippy --release
```

`.cargo/config.toml` sets `CARGO_WORKSPACE_DIR`, so `sdkconfig.defaults` is found even with a moved target dir (without it the defaults are silently ignored: no PSRAM, 160 MHz).

Only the fonts the panel uses are embedded (`deckd-core` features `font-jb-bold`, `font-jb-extrabold`); all weights would not fit the flash.

## Flash

```sh
ESPFLASH_PORT=/dev/cu.usbmodemXXXX CARGO_TARGET_DIR=/path/to/target cargo run --release
# or, for a built ELF, with extra espflash args:
ESPFLASH_PORT=/dev/cu.usbmodemXXXX tools/flash.sh \
  $CARGO_TARGET_DIR/xtensa-esp32s3-espidf/release/deckd-panel --erase-parts nvs
```

`tools/flash.sh` (the cargo runner) runs `espflash flash --monitor --chip esp32s3 --bootloader <bootloader.bin> --partition-table partitions.csv --flash-size 16mb --erase-parts otadata`. espflash always writes the app to `ota_0`; erasing `otadata` makes the bootloader boot it even after an OTA update moved to `ota_1` (a caller's `--erase-parts nvs` becomes `nvs,otadata`). The bootloader is the one esp-idf-sys built from `sdkconfig.defaults` (in its hashed build dir, which a static runner line cannot name); espflash's bundled one boots in DIO at 40 MHz. `--erase-parts nvs` wipes the device settings.

Partitions (`partitions.csv`): `nvs` 0x9000 (24 KB), `otadata` 0xf000, `ota_0` 0x20000 and `ota_1` 0x800000, 0x7E0000 (7.875 MiB) each, `panelcfg` 0xFE0000 (128 KB NVS, cached config: namespace `config`, key `toml`). The app image is 7.23 MB (88 % of a slot, 0.2.0). A changed partition table needs a full flash (`tools/flash.sh`) and a new `tools/provision.sh` run.

After `espflash write-bin` (provisioning) a following `espflash monitor` can hang at `Connecting...`; run `espflash board-info --port <port>` once, then the monitor connects. If it still hangs, `espflash reset --port <port>` before the monitor (needed once on 2026-11-24). `espflash monitor` (also with `--no-reset`) attached to a running panel tries to sync and leaves the chip in download mode (off the network until `espflash reset`); to log a running panel across OTA reboots, read the port with pyserial instead (DTR and RTS low; opening the port resets the chip once).

## OTA

```sh
. ~/export-esp-1.93.sh
CARGO_TARGET_DIR=/path/to/fw-target DECKPANEL_HOST_TARGET_DIR=/path/to/host-target \
  tools/ota.sh 10.0.9.13
```

`tools/ota.sh [--features <list>] <ip>` builds the release, saves the app image (`espflash save-image --chip esp32s3 --flash-size 16mb`) into a private temp dir, signs it with `deckpanel-sign` (seed from `DECKPANEL_OTA_SIGNING_KEY`, loaded with `with-env` when unset; the shell never sees it), uploads it with `curl` and deletes it. The panel only accepts a strictly newer `version` (`Cargo.toml`, carried in `esp_app_desc`); a same-version or older reinstall goes over USB (`tools/flash.sh`).

The panel side (`src/ota.rs`, threat model A3, A4, A8, A9):

- HTTP server on port 8080, only `POST /ota` registered (anything else, `HEAD` included, gets ESP-IDF's 404/405), at most 2 sockets with LRU purge (a new connection closes the least recently used idle one; ESP-IDF never purges the socket of a running upload), a socket that receives nothing for 30 s is closed (`recv_wait_timeout`), header limit 1024 bytes (`CONFIG_HTTPD_MAX_REQ_HDR_LEN`).
- Header `X-Deckpanel-Signature: <128 hex>`, body the app image. Refused from the headers, before anything is written: running image still pending verification (503), another upload running or done and rebooting (409), `Content-Length` missing or malformed or `Transfer-Encoding` set (400), `Content-Length` over the slot (0x7E0000, 413), signature header missing or malformed (400). A refused request is answered and its socket closed at once (the handler fails), so its body is never read.
- An accepted upload runs on the `ota` thread (ESP-IDF async request, so the server answers a parallel upload with 409). The gate is `deckd_panel_logic::ota::receive_image` (host-tested; the firmware gives it the request body and the slot as `BodySource`/`ImageSink`): it streams into the inactive slot (sectors erased as written) while hashing; the whole body must arrive within 120 s and from 10 s on at 16 KiB/s on average (else `408 ota: upload too slow`); then the ed25519 signature over the SHA-256 is verified against the compiled-in `ota-pubkey.hex`, then the version (`accept_version`, running `esp_app_get_description()` vs the candidate's descriptor read from the received bytes). Only when both pass does `complete()` check the image and set the boot partition; 200, reboot after 1 s. Any failure aborts the update (boot partition unchanged) with a fixed body (`ota: signature invalid`, `ota: version not newer than the running one`, `ota: image invalid`, 408 `ota: receive timeout`) and erases the first sector of the slot, so the rejected image cannot boot even as the bootloader's fallback (log `ota: aborted image erased, slot head now 0xffffffff`). The log names status and reason, never a header.
- Rollback (`CONFIG_BOOTLOADER_APP_ROLLBACK_ENABLE`, in the bootloader `tools/flash.sh` writes): an updated image boots as pending; it is marked valid once the display is up, the listener bound and Wi-Fi connected (`ota: running image marked valid, uploads open`), and uploads are accepted only after that. A reset before it returns to the previous slot.
- Test features (device checks only, never shipped): `rollback-test` parks before Wi-Fi (never marked valid), `pending-hold-test` keeps the image pending 30 s after Wi-Fi is up. Each test image needs a higher version than the running one. `tools/ota.sh --features` refuses them unless `DECKPANEL_OTA_ALLOW_TEST=1`; cargo, espflash and curl run under `env -u DECKPANEL_OTA_SIGNING_KEY`.

An upload of the 7.23 MB image took 48 s over Wi-Fi (2026-11-24, panel at RSSI -45). A client that sends the headers but no body byte is closed by ESP-IDF itself after 30 s (408, the handler never runs); one that stalls mid-body gets `408 ota: receive timeout` and the update is aborted.

## Provision

Writes namespace `deckpanel` (`wifi_ssid`, `wifi_psk`, `panel_name`, `ha_url`, `ha_token`) into the `nvs` partition. Reads from the environment `CVRT_IOT_WIFI_SSID`, `CVRT_IOT_WIFI_PSK`, the panel's HA token `DECKPANEL_<NAME>_HA_TOKEN` (panel name upper case, dashes as underscores: `jh-desk` -> `DECKPANEL_JH_DESK_HA_TOKEN`) and optionally `DECKPANEL_HA_URL` (default `http://10.0.9.11:8123`). When a secret is unset it re-runs itself under `with-env`; neither the PSK nor the token is ever printed.

```sh
tools/provision.sh /dev/cu.usbmodemXXXX jh-desk
tools/provision.sh --dry-run /dev/cu.usbmodemXXXX jh-desk   # build the image only
bash tools/test-provision.sh                                # stubbed test, no device
```

The SSID must be 1-32 bytes, the PSK 8-63 printable ASCII characters or 64 hex digits, the token 1-500 visible ASCII characters, the HA URL `http(s)://host[:port]`. The shell never expands a secret (safe under `bash -x`, which `test-provision.sh` checks), and the secrets are unset before `nvs_partition_gen.py` and `espflash` run.

Without settings the panel logs `settings: missing NVS deckpanel/<key> (run tools/provision.sh)`, shows it in the banner and keeps the screen up. `Settings` and `Credentials` have no `Debug`, `Display` or `Clone` (compile-time `static_assertions`).

## Touch orientation

`TOUCH_SWAP_XY`, `TOUCH_MIRROR_X`, `TOUCH_MIRROR_Y` in `crates/panel/src/hw.rs` (all false, as the BSP). Flip them if the corner keys log the wrong index.
