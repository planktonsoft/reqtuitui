#!/usr/bin/env bash
# Runs each fixture with reqtuitui and with JetBrains' ijhttp against a logging server,
# then compares what each sent and whether each passed.
#
# Usage: tests/ijhttp/run.sh REQTUITUI IJHTTP OUT_DIR
set -euo pipefail

reqtuitui=$(realpath "$1")
ijhttp=$(realpath "$2")
out=$(realpath -m "$3")
here=$(cd "$(dirname "$0")" && pwd)
port=8765
fixtures=(pass fail import import-fail lists)

mkdir -p "$out"

# Runs "$@" with a fresh server logging to $out/$name.jsonl; keeps its exit status in
# $out/$name.exit, as a failing run is a result here, not an error, and the responses its
# `>>` lines saved in $out/$name.saved.
run_one() {
    local name=$1
    shift
    : >"$out/$name.jsonl"
    python3 "$here/server.py" "$port" "$out/$name.jsonl" &
    local server=$!
    # Up once our server has logged a health check: a server left on the port by
    # something else would answer too, and the comparison would pass on empty logs.
    for _ in $(seq 50); do
        kill -0 "$server" 2>/dev/null || { echo "server for $name did not start" >&2; exit 1; }
        curl -fs "http://127.0.0.1:$port/health" >/dev/null && [ -s "$out/$name.jsonl" ] && break
        sleep 0.1
    done
    [ -s "$out/$name.jsonl" ] || { echo "server for $name did not answer" >&2; exit 1; }
    : >"$out/$name.jsonl" # drop the health checks
    # Each runner starts with no saved files, or `>>` would save beside the last one's.
    rm -rf "$here/saved"
    local status=0
    (cd "$here" && "$@") || status=$?
    echo "$status" >"$out/$name.exit"
    mkdir -p "$out/$name.saved"
    if [ -d "$here/saved" ]; then mv "$here/saved"/* "$out/$name.saved/" 2>/dev/null || true; rm -rf "$here/saved"; fi
    kill "$server"
    wait "$server" 2>/dev/null || true
}

for fixture in "${fixtures[@]}"; do
    run_one "reqtuitui-$fixture" "$reqtuitui" run "$fixture.http" --env ci \
        --report junit --report-file "$out/reqtuitui-$fixture/report.xml"
    run_one "ijhttp-$fixture" "$ijhttp" "$fixture.http" --env ci \
        --env-file http-client.env.json --report="$out/ijhttp-$fixture"
done

python3 "$here/compare.py" "$out" "${fixtures[@]}"
