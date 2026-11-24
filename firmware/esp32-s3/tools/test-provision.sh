#!/usr/bin/env bash
# Test tools/provision.sh without ESP tooling or real secrets:
#   1. `--dry-run` never flashes, also when it loads the secrets by
#      re-executing itself under `with-env`.
#   2. Under `bash -x` (inherited by the re-exec through SHELLOPTS) neither
#      the PSK nor the HA token appears in the trace or the output, while
#      the trace demonstrably ran (known-answer line).
#   3. The NVS CSV carries ha_url (default and override) and ha_token.
#   4. A bad HA URL is refused without echoing a secret.
#
# Stubs: `with-env` (Python, so it leaves no trace of its own; sets fake
# values for the keys it is asked for), `espflash` (records that it was
# called and fails), and an ESP-IDF tree whose nvs_partition_gen.py copies
# the CSV aside and writes an empty image, with the system python3 as the
# ESP-IDF python env.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
python3=$(command -v python3) || {
	echo "test-provision: python3 not found" >&2
	exit 1
}

work=$(mktemp -d "${TMPDIR:-/tmp}/test-provision.XXXXXX")
trap 'rm -rf "$work"' EXIT

PSK=testsecret123
TOKEN=testtoken.eyJhbGciOi.abc-XYZ_789

gen_dir="$work/espressif/esp-idf/v5.5.3/components/nvs_flash/nvs_partition_generator"
mkdir -p "$work/bin" "$gen_dir" "$work/espressif/python_env/test_env/bin"

cat >"$work/bin/with-env" <<EOF
#!$python3
# Stub: set fake values for the requested keys, run the command after --.
import os, sys
fake = {
    "CVRT_IOT_WIFI_SSID": "testnet",
    "CVRT_IOT_WIFI_PSK": "$PSK",
    "DECKPANEL_JH_DESK_HA_TOKEN": "$TOKEN",
}
args = sys.argv[1:]
cut = args.index("--")
env = dict(os.environ)
for key in args[:cut]:
    if key not in fake:
        sys.exit("stub with-env: unknown key " + key)
    env[key] = fake[key]
with open("$work/with-env-keys", "w") as f:
    f.write(" ".join(args[:cut]))
os.execvpe(args[cut + 1], args[cut + 1:], env)
EOF

cat >"$work/bin/espflash" <<EOF
#!/usr/bin/env bash
echo called >"$work/espflash-called"
echo "stub espflash: must not be called in a dry run" >&2
exit 1
EOF

cat >"$gen_dir/nvs_partition_gen.py" <<EOF
import shutil, sys
# argv: generate <csv> <bin> <size>
shutil.copy(sys.argv[2], "$work/captured.csv")
open(sys.argv[3], "wb").close()
EOF

ln -s "$python3" "$work/espressif/python_env/test_env/bin/python"
chmod +x "$work/bin/with-env" "$work/bin/espflash"

fail=0
failed() {
	echo "FAIL: $*" >&2
	fail=1
}

# run <log> [VAR=value ...]: provision.sh --dry-run with a clean secret env.
run() {
	local log=$1
	shift
	rm -f "$work/captured.csv" "$work/with-env-keys"
	local status=0
	env -u CVRT_IOT_WIFI_SSID -u CVRT_IOT_WIFI_PSK -u DECKPANEL_JH_DESK_HA_TOKEN \
		-u DECKPANEL_HA_URL -u DECKPANEL_PROVISION_REEXEC -u IDF_PATH \
		PATH="$work/bin:$PATH" ESPRESSIF_HOME="$work/espressif" "$@" \
		"$here/provision.sh" --dry-run /dev/null jh-desk >"$log" 2>&1 || status=$?
	return $status
}

no_secrets() {
	local log=$1
	grep -qF -- "$PSK" "$log" && failed "the PSK appeared in $(basename "$log")"
	grep -qF -- "$TOKEN" "$log" && failed "the HA token appeared in $(basename "$log")"
	return 0
}

csv_value() {
	"$python3" -I -c '
import csv, sys
for row in csv.reader(open(sys.argv[1])):
    if row and row[0] == sys.argv[2]:
        print(row[3])
' "$work/captured.csv" "$1"
}

# 1. Dry run under the with-env re-exec.
run "$work/plain.log" || failed "provision.sh --dry-run exited non-zero"
[[ -e $work/espflash-called ]] && failed "espflash was called in a dry run"
[[ $(cat "$work/with-env-keys" 2>/dev/null) == "CVRT_IOT_WIFI_SSID CVRT_IOT_WIFI_PSK DECKPANEL_JH_DESK_HA_TOKEN" ]] ||
	failed "with-env was not asked for the SSID, PSK and DECKPANEL_JH_DESK_HA_TOKEN"
no_secrets "$work/plain.log"

# 3. CSV contents (default HA URL).
[[ $(csv_value ha_token) == "$TOKEN" ]] || failed "ha_token missing from the NVS CSV"
[[ $(csv_value ha_url) == http://10.0.9.11:8123 ]] || failed "ha_url is not the default"
[[ $(csv_value panel_name) == jh-desk ]] || failed "panel_name missing from the NVS CSV"

# 2. bash -x trace of both the first run and the re-exec.
run "$work/trace.log" SHELLOPTS=xtrace || failed "provision.sh under xtrace exited non-zero"
grep -qF -- '+ token_var=DECKPANEL_JH_DESK_HA_TOKEN' "$work/trace.log" ||
	failed "no xtrace output (known-answer line missing): the trace check would prove nothing"
[[ $(grep -cF -- '+ token_var=DECKPANEL_JH_DESK_HA_TOKEN' "$work/trace.log") -ge 2 ]] ||
	failed "the with-env re-exec ran without xtrace"
no_secrets "$work/trace.log"

# 3b. HA URL override.
run "$work/url.log" DECKPANEL_HA_URL=https://ha.example:8443 || failed "override run exited non-zero"
[[ $(csv_value ha_url) == https://ha.example:8443 ]] || failed "DECKPANEL_HA_URL override not written"

# 4. A bad HA URL is refused, before any image is built.
if run "$work/badurl.log" DECKPANEL_HA_URL='http://user@evil/' SHELLOPTS=xtrace; then
	failed "a userinfo HA URL was accepted"
fi
grep -qF 'DECKPANEL_HA_URL must be' "$work/badurl.log" || failed "no HA URL error message"
[[ -e $work/captured.csv ]] && failed "an NVS image was built for a bad HA URL"
no_secrets "$work/badurl.log"

if [[ $fail -ne 0 ]]; then
	for log in "$work"/*.log; do
		echo "--- $(basename "$log")" >&2
		sed 's/^/  | /' "$log" >&2
	done
	exit 1
fi
echo "ok: provision.sh dry run, no secret in output or bash -x trace, ha_url/ha_token in NVS"
