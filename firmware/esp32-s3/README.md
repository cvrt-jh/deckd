# deckd panel firmware (ESP32-S3-Touch-LCD-4)

Firmware for the Waveshare ESP32-S3-Touch-LCD-4 (480x480 ST7701S RGB panel, GT911 touch, CH32V003 helper, 16 MB flash, 8 MB octal PSRAM). It renders keys with `deckd-core` on a 4x4 grid. Status: in progress (screen, touch, Wi-Fi, settings, config fetch and flash cache, HA WebSocket state, actions, pages, idle dimming; OTA follows).

## Boot

Settings from NVS -> display -> cached config from flash (rendered at once) -> Wi-Fi supervisor, HA WebSocket thread, action worker -> UI loop. After the first Wi-Fi connect: `GET {HA origin}/local/deckpanel/{panel_name}.toml` -> `check_panel_config`. A config that passes is cached and rendered; on any failure the cached one stays and a red banner `config: <first error>` covers the top key row for 10 s (e.g. `config: HTTP 404`, `config: too large (over 32768 bytes)`).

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

- Keys: tap runs the key's action. `navigate`, `back`, `home` move through the pages; an `http` action goes to the action worker, and a key whose `state_entity` is a `switch`, `light`, `input_boolean` or `fan` flips at once (held 3 s until HA confirms). Long press (3 s, anywhere): fetch the config again; a changed valid config renews the HA subscription (new id), resets to the home page and redraws. Only keys whose visible state changed are redrawn.
- Idle: the backlight dims to 10 % after 60 s without touch; the touch that wakes the panel does nothing else (no tap, no long press).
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

`tools/flash.sh` (the cargo runner) runs `espflash flash --monitor --chip esp32s3 --bootloader <bootloader.bin> --partition-table partitions.csv --flash-size 16mb`. The bootloader is the one esp-idf-sys built from `sdkconfig.defaults` (in its hashed build dir, which a static runner line cannot name); espflash's bundled one boots in DIO at 40 MHz. `--erase-parts nvs` wipes the device settings.

Partitions (`partitions.csv`): `nvs` 0x9000 (24 KB), `otadata` 0xf000, `ota_0` 0x20000 and `ota_1` 0x800000, 0x7E0000 (7.875 MiB) each, `panelcfg` 0xFE0000 (128 KB NVS, cached config: namespace `config`, key `toml`). The app image is 6.96 MB (84 % of a slot). A changed partition table needs a full flash (`tools/flash.sh`) and a new `tools/provision.sh` run.

After `espflash write-bin` (provisioning) a following `espflash monitor` can hang at `Connecting...`; run `espflash board-info --port <port>` once, then the monitor connects. If it still hangs, `espflash reset --port <port>` before the monitor (needed once on 2026-11-24).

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
