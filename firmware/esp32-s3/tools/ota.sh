#!/usr/bin/env bash
# Build the firmware, sign it and upload it to a panel over the air.
#
# Usage: tools/ota.sh [--features <list>] <panel-ip>
#   e.g. tools/ota.sh 10.0.9.13
#   --features   cargo features for the image. The OTA device-test features
#                (rollback-test, pending-hold-test) are refused unless
#                DECKPANEL_OTA_ALLOW_TEST=1 is set.
#
# Needs the esp toolchain in the environment (. ~/export-esp-1.93.sh).
# Environment:
#   CARGO_TARGET_DIR            firmware target dir (default: ./target)
#   DECKPANEL_HOST_TARGET_DIR   target dir for the host signer
#                               (default: <repo>/target)
#   DECKPANEL_OTA_SIGNING_KEY   the signing seed; when unset, the signer runs
#                               under `with-env DECKPANEL_OTA_SIGNING_KEY`
#   DECKPANEL_OTA_ALLOW_TEST    1 allows the test features above
#
# Steps: cargo build --release -> espflash save-image (app image, 16 MB
# flash) into a private temp dir -> deckpanel-sign (ed25519 over the image's
# SHA-256) -> POST http://<ip>:8080/ota with X-Deckpanel-Signature. The
# image is deleted on exit. The seed never reaches this shell: only its
# presence is tested (printenv's exit status), only the signer gets it, and
# cargo, espflash and curl run with it removed from their environment
# (`env -u`). The panel accepts only a strictly newer version.
set -euo pipefail

usage() {
	echo "usage: $0 [--features <list>] <panel-ip>" >&2
	exit 2
}

# Run a tool without the signing seed in its environment.
noseed() {
	env -u DECKPANEL_OTA_SIGNING_KEY "$@"
}

features=()
if [[ ${1:-} == --features ]]; then
	[[ $# -ge 2 ]] || usage
	if [[ $2 =~ (^|[ ,])(rollback-test|pending-hold-test)($|[ ,]) && ${DECKPANEL_OTA_ALLOW_TEST:-} != 1 ]]; then
		echo "ota: test feature in '$2' refused (set DECKPANEL_OTA_ALLOW_TEST=1 for a device test)" >&2
		exit 2
	fi
	features=(--features "$2")
	shift 2
fi
[[ $# -eq 1 ]] || usage
ip=$1
[[ $ip =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}$ ]] || {
	echo "ota: <panel-ip> must be an IPv4 address" >&2
	exit 2
}

here=$(cd "$(dirname "$0")/.." && pwd)
repo=$(cd "$here/../.." && pwd)
fw_target=${CARGO_TARGET_DIR:-$here/target}
host_target=${DECKPANEL_HOST_TARGET_DIR:-$repo/target}

scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
image="$scratch/deckd-panel.bin"

echo "ota: building firmware ${features[*]:-}" >&2
(cd "$here" && CARGO_TARGET_DIR=$fw_target noseed cargo build --release ${features[@]+"${features[@]}"})
noseed espflash save-image --chip esp32s3 --flash-size 16mb \
	"$fw_target/xtensa-esp32s3-espidf/release/deckd-panel" "$image"

echo "ota: building deckpanel-sign" >&2
# From the repo root: the firmware dir's .cargo/config.toml targets xtensa.
(cd "$repo" && CARGO_TARGET_DIR=$host_target noseed cargo build --release -q -p deckd-panel-logic --bin deckpanel-sign)
signer="$host_target/release/deckpanel-sign"

if printenv DECKPANEL_OTA_SIGNING_KEY >/dev/null; then
	sig=$("$signer" "$image")
else
	sig=$(with-env DECKPANEL_OTA_SIGNING_KEY -- "$signer" "$image")
fi
[[ $sig =~ ^[0-9a-f]{128}$ ]] || {
	echo "ota: signer returned no signature" >&2
	exit 1
}

echo "ota: uploading $(wc -c <"$image" | tr -d ' ') bytes to $ip" >&2
# `Expect:` off: the panel's server does not answer 100-continue.
noseed curl --fail-with-body -sS --max-time 600 \
	-H "Expect:" \
	-H "Content-Type: application/octet-stream" \
	-H "X-Deckpanel-Signature: $sig" \
	--data-binary @"$image" \
	"http://$ip:8080/ota"
