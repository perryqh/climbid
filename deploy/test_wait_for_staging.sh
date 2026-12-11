#!/usr/bin/env bash
# Tests deploy/wait-for-staging.sh with a stub curl that answers what's in
# $T/answer (nothing, and a failure, when the file is missing).
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
export T
fail() { echo "FAIL: $*" >&2; exit 1; }
mkdir -p "$T/stub"
printf '#!/bin/sh\n[ -f "$T/answer" ] || exit 7\ncat "$T/answer"\n' > "$T/stub/curl"
chmod +x "$T/stub/curl"
run() { PATH="$T/stub:$PATH" STAGING_WAIT_S=1 STAGING_POLL_S=0 bash "$HERE/wait-for-staging.sh" 0123456789abcdef https://staging.test; }

echo "-- passes once staging reports the commit"
echo '{"status":"ok","commit":"0123456789ab"}' > "$T/answer"
run >/dev/null || fail "staging runs the build"

echo "-- fails when staging answers with another commit"
echo '{"status":"ok","commit":"fedcba987654"}' > "$T/answer"
if run >/dev/null; then fail "passed while staging kept the old build"; fi

echo "-- deploys anyway when staging doesn't answer"
rm "$T/answer"
out=$(run) || fail "a staging outage held up the deploy"
case "$out" in *"::warning::"*) ;; *) fail "no warning: $out" ;; esac

echo "all wait-for-staging tests passed"
