#!/usr/bin/env bash
set -euo pipefail

temp=$(mktemp -d)
pid=
cleanup() {
    if [[ -n "$pid" ]]; then
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
    fi
    rm -r "$temp"
}
trap cleanup EXIT

archive=${1:?Usage: smoke.sh ZIP}
ditto -x -k "$archive" "$temp"
app="$temp/PingWatch.app/Contents/MacOS/PingWatch"
mkdir "$temp/data"
printf '{"router":"127.0.0.1","keep_days":7}\n' > "$temp/data/settings.json"

# Start the unpacked GUI executable and verify a successful sample gets saved.
# The router points at loopback so this assertion works without internet access.
"$app" --data "$temp/data" > "$temp/launch.log" 2>&1 &
pid=$!
for ((attempt=0; attempt<45; attempt++)); do
    if ! kill -0 "$pid" 2>/dev/null; then
        break
    fi
    if [[ -f "$temp/data/history.csv" ]] && awk -F, '$2=="router" && $3!="" { found=1 } END { exit !found }' "$temp/data/history.csv"; then
        sleep 2
        kill -0 "$pid" 2>/dev/null || break
        echo "Packaged app launched and recorded a loopback ping."
        exit 0
    fi
    sleep 1
done
cat "$temp/launch.log"
if [[ -f "$temp/data/error.log" ]]; then
    cat "$temp/data/error.log"
fi
echo "Packaged app did not record a loopback ping." >&2
exit 1
