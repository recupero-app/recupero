#!/bin/sh
# End-to-end test of the configuration UI against the sandbox: starts the
# worker and the UI from the debug build, each on loopback, and runs
# `crates/recupero-web/tests/sandbox.rs` against them over HTTP.
#
# Needs RECUPERO_SANDBOX_URL, RECUPERO_SANDBOX_USER, RECUPERO_SANDBOX_PASSWORD
# and RECUPERO_WEB_SITE_DIR (the assembled site, see ui/scripts/assemble.sh).
set -eu

: "${RECUPERO_SANDBOX_PASSWORD:?}" "${RECUPERO_WEB_SITE_DIR:?}"
work=$(mktemp -d)
mkdir -p "$work/config" "$work/data" "$work/status" "$work/secrets" "$work/state"
printf '%s\n' "$RECUPERO_SANDBOX_PASSWORD" > "$work/secrets/sandbox_password"
# A login given as files; the test computes the TOTP codes itself.
token=$(od -An -N24 -tx1 /dev/urandom | tr -d ' \n')
totp=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ
printf '%s\n' "$token" > "$work/token"
printf '%s\n' "$totp" > "$work/totp"

cargo build --locked -p recupero -p recupero-web
pids=""
cleanup() {
  for pid in $pids; do kill "$pid" 2>/dev/null || true; done
  rm -rf "$work"
}
trap cleanup EXIT

RECUPERO_CONFIG_DIR="$work/config" RECUPERO_DATA_DIR="$work/data" \
RECUPERO_STATUS_DIR="$work/status" RECUPERO_SECRETS_DIR="$work/secrets" \
RECUPERO_HEALTH_ADDR=127.0.0.1:18080 RECUPERO_API_ADDR=127.0.0.1:18081 \
RECUPERO_POLL_INTERVAL=2 RECUPERO_API_KEY_FILE="$work/api-key/key" \
  target/debug/recupero worker > "$work/worker.log" 2>&1 &
pids="$pids $!"

RECUPERO_CONFIG_DIR="$work/config" RECUPERO_WEB_STATE_DIR="$work/state" \
RECUPERO_WORKER_URL=http://127.0.0.1:18081 RECUPERO_WEB_ADDR=127.0.0.1:18082 \
RECUPERO_WEB_TOKEN_FILE="$work/token" RECUPERO_WEB_TOTP_FILE="$work/totp" \
RECUPERO_API_KEY_FILE="$work/api-key/key" \
  target/debug/recupero-web serve > "$work/ui.log" 2>&1 &
pids="$pids $!"

ready=""
for _ in $(seq 1 30); do
  if target/debug/recupero-web healthcheck --addr 127.0.0.1:18082 2>/dev/null \
     && target/debug/recupero healthcheck --health-addr 127.0.0.1:18080 2>/dev/null; then
    ready=yes
    break
  fi
  sleep 1
done

status=0
if [ -n "$ready" ]; then
  RECUPERO_WEB_URL=http://127.0.0.1:18082 RECUPERO_WEB_TOKEN="$token" RECUPERO_WEB_TOTP="$totp" \
  RECUPERO_SANDBOX_SECRET_FILE=sandbox_password \
    cargo test --locked -p recupero-web --features sandbox-tests --test sandbox || status=$?
else
  echo "worker or UI did not start" >&2
  status=1
fi
# The logs hold no task contents; show them when something failed.
if [ "$status" -ne 0 ]; then
  echo "--- worker log"; cat "$work/worker.log"
  echo "--- UI log"; cat "$work/ui.log"
fi
exit "$status"
