#!/usr/bin/env bash
# Write the panel's device settings into its NVS partition.
#
# Usage: tools/provision.sh [--dry-run] <serial-port> <panel-name>
#   e.g. tools/provision.sh /dev/cu.usbmodem103401 jh-desk
#
# Reads from the environment:
#   CVRT_IOT_WIFI_SSID, CVRT_IOT_WIFI_PSK   Wi-Fi network
#   DECKPANEL_<NAME>_HA_TOKEN               the panel's HA token; <NAME> is
#                                           the panel name in upper case with
#                                           dashes as underscores
#                                           (jh-desk: DECKPANEL_JH_DESK_HA_TOKEN)
#   DECKPANEL_HA_URL                        optional, default
#                                           http://10.0.9.11:8123
# When a secret is unset and `with-env` is on PATH, the script re-runs
# itself under `with-env` to load the three secrets. Writes namespace
# `deckpanel` (wifi_ssid, wifi_psk, panel_name, ha_url, ha_token) with
# ESP-IDF's nvs_partition_gen.py and flashes it to the nvs partition
# (partitions.csv). --dry-run builds the image and stops before flashing.
# The CSV and the image live in a private temp dir that is removed on exit.
#
# Neither the PSK nor the token reaches a trace or a child process: the
# shell only tests whether the variables are set (`[[ -v ]]`, which
# `bash -x` prints without the value), validation and the CSV happen in
# Python reading the environment, and the secrets are unset before any
# other tool runs.
set -euo pipefail

# `[[ -v ]]` needs bash 4.2 (macOS /bin/bash is 3.2; use Homebrew bash).
if ((BASH_VERSINFO[0] < 4 || (BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] < 2))); then
	echo "provision: needs bash >= 4.2 (this is $BASH_VERSION)" >&2
	exit 1
fi

# Arguments as given, for the with-env re-exec below (option parsing shifts).
orig_args=("$@")

# nvs partition from partitions.csv.
NVS_OFFSET=0x9000
NVS_SIZE=0x6000
DEFAULT_HA_URL=http://10.0.9.11:8123

usage() {
	echo "usage: $0 [--dry-run] <serial-port> <panel-name>" >&2
	exit 2
}

dry_run=0
if [[ ${1:-} == --dry-run ]]; then
	dry_run=1
	shift
fi
[[ $# -eq 2 ]] || usage
port=$1
name=$2
[[ $name =~ ^[a-z0-9][a-z0-9-]{0,30}$ ]] || {
	echo "provision: panel name must be lowercase letters, digits and dashes (max 31)" >&2
	exit 2
}
# Name (not value) of the token variable, e.g. DECKPANEL_JH_DESK_HA_TOKEN.
upper=${name^^}
token_var="DECKPANEL_${upper//-/_}_HA_TOKEN"

if [[ ! -v CVRT_IOT_WIFI_SSID || ! -v CVRT_IOT_WIFI_PSK || ! -v $token_var ]]; then
	if [[ ! -v DECKPANEL_PROVISION_REEXEC ]] && command -v with-env >/dev/null; then
		export DECKPANEL_PROVISION_REEXEC=1
		exec with-env CVRT_IOT_WIFI_SSID CVRT_IOT_WIFI_PSK "$token_var" -- "$0" "${orig_args[@]}"
	fi
	echo "provision: CVRT_IOT_WIFI_SSID, CVRT_IOT_WIFI_PSK and $token_var must be set" >&2
	exit 1
fi

# ESP-IDF checkout and Python env installed by esp-idf-sys
# (ESP_IDF_TOOLS_INSTALL_DIR = "global" -> ~/.espressif).
espressif=${ESPRESSIF_HOME:-$HOME/.espressif}
idf_path=${IDF_PATH:-}
if [[ -z $idf_path ]]; then
	idf_path=$(find "$espressif/esp-idf" -mindepth 1 -maxdepth 1 -type d -name 'v5.*' | sort | tail -n 1)
fi
gen="$idf_path/components/nvs_flash/nvs_partition_generator/nvs_partition_gen.py"
[[ -f $gen ]] || {
	echo "provision: nvs_partition_gen.py not found under '$idf_path' (set IDF_PATH)" >&2
	exit 1
}
python=$(find "$espressif/python_env" -mindepth 3 -maxdepth 3 -path '*/bin/python' | sort | tail -n 1)
[[ -x $python ]] || {
	echo "provision: ESP-IDF python env not found under $espressif/python_env" >&2
	exit 1
}

umask 077
work=$(mktemp -d "${TMPDIR:-/tmp}/deckpanel-nvs.XXXXXX")
trap 'rm -rf "$work"' EXIT

# Validate and write the CSV from the environment. Error messages are fixed
# and never contain a secret. csv.writer quotes commas and quotes.
PANEL_NAME=$name TOKEN_VAR=$token_var HA_URL_DEFAULT=$DEFAULT_HA_URL "$python" -I -c '
import csv, os, re, string, sys

env = os.environ
ssid = env["CVRT_IOT_WIFI_SSID"]
psk = env["CVRT_IOT_WIFI_PSK"]
token = env[env["TOKEN_VAR"]]
ha_url = env.get("DECKPANEL_HA_URL") or env["HA_URL_DEFAULT"]
printable = string.printable[:95]
if not 1 <= len(ssid.encode()) <= 32:
    sys.exit("provision: CVRT_IOT_WIFI_SSID must be 1-32 bytes")
passphrase = 8 <= len(psk) <= 63 and all(c in printable for c in psk)
raw_key = re.fullmatch(r"[0-9a-fA-F]{64}", psk) is not None
if not (passphrase or raw_key):
    sys.exit("provision: CVRT_IOT_WIFI_PSK must be 8-63 printable ASCII characters or 64 hex digits")
# The firmware reads NVS strings into a 512-byte buffer (with the NUL).
if not (1 <= len(token) <= 500 and all(c in printable and c != " " for c in token)):
    sys.exit("provision: " + env["TOKEN_VAR"] + " must be 1-500 printable ASCII characters without spaces")
if not (re.fullmatch(r"https?://[A-Za-z0-9.\-\[\]:]+(:[0-9]+)?/?", ha_url) and len(ha_url) <= 200):
    sys.exit("provision: DECKPANEL_HA_URL must be http(s)://host[:port]")
with open(sys.argv[1], "w", newline="") as f:
    w = csv.writer(f)
    w.writerow(["key", "type", "encoding", "value"])
    w.writerow(["deckpanel", "namespace", "", ""])
    w.writerow(["wifi_ssid", "data", "string", ssid])
    w.writerow(["wifi_psk", "data", "string", psk])
    w.writerow(["panel_name", "data", "string", env["PANEL_NAME"]])
    w.writerow(["ha_url", "data", "string", ha_url])
    w.writerow(["ha_token", "data", "string", token])
' "$work/nvs.csv"
unset CVRT_IOT_WIFI_PSK CVRT_IOT_WIFI_SSID "$token_var"

"$python" "$gen" generate "$work/nvs.csv" "$work/nvs.bin" "$NVS_SIZE" >/dev/null
rm -f "$work/nvs.csv"
if ((dry_run)); then
	echo "provision: dry run, NVS image for panel '$name' built, not flashed"
	exit 0
fi
espflash write-bin --chip esp32s3 --port "$port" --non-interactive "$NVS_OFFSET" "$work/nvs.bin"
echo "provision: wrote NVS for panel '$name'"
