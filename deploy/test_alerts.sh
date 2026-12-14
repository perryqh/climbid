#!/usr/bin/env bash
# Tests deploy/alerts.sh with systemctl, df and curl stubbed. Run by CI; no root
# or network needed (python3 checks the email JSON).
#   deploy/test_alerts.sh
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

mkdir -p "$T"/{stub,sys,etc,state,mail,srv/backups}
# The machine's state, one file per value, which the stubs read.
healthy_machine() {
  rm -f "$T"/sys/*
  echo active > "$T/sys/active"; touch "$T/sys/healthy"
  echo 0 > "$T/sys/NRestarts"; echo success > "$T/sys/Result"
  echo $((200 * 1048576)) > "$T/sys/MemoryCurrent"; echo $((700 * 1048576)) > "$T/sys/MemoryMax"
  echo 40 > "$T/sys/disk"
  printf 'MemTotal:        1000000 kB\nMemAvailable:     400000 kB\n' > "$T/meminfo"
  touch "$T/srv/backups/data-$(date -u +%Y%m%d).tar.gz"
}
cat > "$T/stub/systemctl" <<EOF
#!/usr/bin/env bash
case "\$1" in
  is-active) cat "$T/sys/active"; [ "\$(cat "$T/sys/active")" = active ] ;;
  is-failed) [ "\$3" = climbid-engine-backup.service ] && [ -e "$T/sys/backup-failed" ] ;;
  show) cat "$T/sys/\${3}" ;;
  *) exit 2 ;;
esac
EOF
# journalctl: the service's journal is sys/journal, if there is one.
cat > "$T/stub/journalctl" <<EOF
#!/bin/sh
cat "$T/sys/journal" 2>/dev/null || true
EOF
cat > "$T/stub/df" <<EOF
#!/bin/sh
echo "Filesystem 1024-blocks Used Available Capacity Mounted on"
echo "/dev/vda1 25000000 1000 2000 \$(cat "$T/sys/disk")% /"
EOF
# curl: the Resend call saves its JSON body and header file as mail/<n>.json
# and .hdr (and fails while $T/mail-down exists); anything else is the health
# check, which answers while sys/healthy exists.
cat > "$T/stub/curl" <<EOF
#!/usr/bin/env bash
echo "\$*" >> "$T/curl.log"
case "\$*" in
  *api.resend.com*)
    [ -e "$T/mail-down" ] && exit 22
    n=\$(( \$(ls "$T/mail" | grep -c json) + 1 ))
    cat > "$T/mail/\$n.json"
    for a; do case \$a in @-) ;; @*) cat "\${a#@}" > "$T/mail/\$n.hdr";; esac; done ;;
  *) [ -e "$T/sys/healthy" ] ;;
esac
EOF
chmod +x "$T"/stub/*

export CLIMBID_ENGINE_SRV="$T/srv" ALERTS_ETC="$T/etc" ALERTS_STATE="$T/state" ALERTS_MEMINFO="$T/meminfo"
run() { PATH="$T/stub:$PATH" bash "$HERE/alerts.sh"; }
mails() { find "$T/mail" -name '*.json' | wc -l | tr -d ' '; }
last() { cat "$T/mail/$(mails).json"; }
field() { python3 -c "import json,sys; d=json.load(sys.stdin); print(d['$1'] if '$1' != 'to' else d['to'][0])"; }
echo perry@example.com > "$T/etc/alert-email"
echo re_test_key_123 > "$T/etc/mail-api-key"
healthy_machine

echo "-- a healthy machine sends nothing"
out=$(run) || fail "failed on a healthy machine"
grep -q 'all clear' <<<"$out" || fail "didn't say all clear"
[ "$(mails)" = 0 ] || fail "emailed about nothing"

echo "-- a full disk is emailed, once a day"
echo 85 > "$T/sys/disk"
run >/dev/null
[ "$(mails)" = 1 ] || fail "full disk not emailed"
last | python3 -m json.tool >/dev/null || fail "email body isn't valid JSON"
[ "$(last | field to)" = perry@example.com ] || fail "emailed the wrong address"
last | field subject | grep -q '85% full' || fail "subject doesn't name the problem"
last | field from | grep -q '@climbid.app' || fail "not sent from climbid.app"
grep -qx 'Authorization: Bearer re_test_key_123' "$T/mail/1.hdr" || fail "Resend key not sent as a header"
grep -q re_test_key_123 "$T/curl.log" && fail "Resend key on curl's command line"
run >/dev/null
[ "$(mails)" = 1 ] || fail "the same problem was emailed twice in a day"

echo "-- a problem that clears and comes back is emailed again"
echo 40 > "$T/sys/disk"; run >/dev/null
echo 90 > "$T/sys/disk"; run >/dev/null
[ "$(mails)" = 2 ] || fail "returning problem not emailed"
echo 40 > "$T/sys/disk"; run >/dev/null

echo "-- yesterday's report doesn't hold back today's"
echo 85 > "$T/sys/disk"; run >/dev/null
[ "$(mails)" = 3 ] || fail "disk problem not emailed"
echo 2000-01-01 > "$T/state/sent-disk"; run >/dev/null
[ "$(mails)" = 4 ] || fail "a problem reported yesterday wasn't emailed today"
healthy_machine; run >/dev/null

echo "-- a stopped server"
echo inactive > "$T/sys/active"; rm "$T/sys/healthy"
run >/dev/null
last | field text | grep -q 'service is inactive' || fail "stopped service not reported"
healthy_machine; run >/dev/null

echo "-- a running server whose health check fails"
rm "$T/sys/healthy"; run >/dev/null
last | field text | grep -q "doesn't answer" || fail "failed health check not reported"
healthy_machine; run >/dev/null

echo "-- restarts are reported every time, with the reason"
before=$(mails)
# As on a real machine: Result is the new process's, the journal has the kill.
echo 2 > "$T/sys/NRestarts"; echo success > "$T/sys/Result"
printf '%s\n' 'climbid-engine.service: Main process exited, code=killed, status=9/KILL' \
  "climbid-engine.service: Failed with result 'oom-kill'." > "$T/sys/journal"
run >/dev/null
[ "$(mails)" = $((before + 1)) ] || fail "restart not emailed"
last | field text | grep -q '2 time(s).*why: oom-kill: it hit its MemoryMax' \
  || fail "restart count or reason missing: $(last | field text)"
run >/dev/null
[ "$(mails)" = $((before + 1)) ] || fail "the same restarts were emailed again"
echo 3 > "$T/sys/NRestarts"; echo signal > "$T/sys/Result"; rm "$T/sys/journal"; run >/dev/null
[ "$(mails)" = $((before + 2)) ] || fail "a second restart the same day wasn't emailed"
last | field text | grep -q '1 time(s).*why: signal: it crashed' \
  || fail "second restart not counted, or Result not used without a journal: $(last | field text)"

echo "-- memory near the service cap, and the Droplet short on memory"
healthy_machine; echo 3 > "$T/sys/NRestarts"
echo $((600 * 1048576)) > "$T/sys/MemoryCurrent"
run >/dev/null
last | field text | grep -q '600 MB of its 700 MB cap' || fail "memory near the cap not reported"
healthy_machine; echo 3 > "$T/sys/NRestarts"
echo infinity > "$T/sys/MemoryMax"; run >/dev/null || fail "a unit without MemoryMax broke the check"
printf 'MemTotal:        1000000 kB\nMemAvailable:      50000 kB\n' > "$T/meminfo"
run >/dev/null
last | field text | grep -q 'only 48 MB of 976 MB memory free' || fail "low Droplet memory not reported: $(last | field text)"

echo "-- backups: failed, too old, missing"
healthy_machine; echo 3 > "$T/sys/NRestarts"; run >/dev/null
touch "$T/sys/backup-failed"; run >/dev/null
last | field text | grep -q "backup failed" || fail "failed backup not reported"
healthy_machine; echo 3 > "$T/sys/NRestarts"
rm "$T"/srv/backups/*; touch -d '3 days ago' "$T/srv/backups/data-20000101.tar.gz"
run >/dev/null
last | field text | grep -q 'data-20000101.tar.gz, is more than 2 days old' || fail "old backup not reported"
rm "$T"/srv/backups/*; run >/dev/null
last | field text | grep -q 'no backup' || fail "missing backup not reported"

echo "-- several problems go in one email"
healthy_machine; echo 3 > "$T/sys/NRestarts"; run >/dev/null
before=$(mails)
echo 95 > "$T/sys/disk"; touch "$T/sys/backup-failed"; echo failed > "$T/sys/active"
run >/dev/null
[ "$(mails)" = $((before + 1)) ] || fail "expected one email for three problems"
last | field subject | grep -q '3 problems' || fail "subject doesn't count the problems"
[ "$(last | field text | grep -c '^- ')" = 3 ] || fail "email doesn't list all three"

echo "-- without an address it prints, and emails once mail is set up"
healthy_machine; echo 3 > "$T/sys/NRestarts"; run >/dev/null
before=$(mails)
mv "$T/etc/alert-email" "$T/etc/alert-email.off"
echo 88 > "$T/sys/disk"
out=$(run) || fail "failed without an alert address"
grep -q 'not emailed' <<<"$out" || fail "didn't say it couldn't email"
grep -q '88% full' <<<"$out" || fail "didn't print the problem"
[ "$(mails)" = "$before" ] || fail "emailed with no address"
mv "$T/etc/alert-email.off" "$T/etc/alert-email"
run >/dev/null
[ "$(mails)" = $((before + 1)) ] || fail "problem not emailed once the address was set"

echo "-- a failed send fails the run and is retried next hour"
healthy_machine; echo 3 > "$T/sys/NRestarts"; run >/dev/null
before=$(mails)
echo 99 > "$T/sys/disk"; touch "$T/mail-down"
if run >/dev/null 2>&1; then fail "a failed send reported success"; fi
rm "$T/mail-down"
run >/dev/null
[ "$(mails)" = $((before + 1)) ] || fail "problem not retried after a failed send"

echo "-- the unit runs it hourly as the service user with its own state folder"
grep -qx 'OnCalendar=hourly' "$HERE/climbid-engine-alerts.timer" || fail "timer isn't hourly"
grep -qx 'User=climbid-engine' "$HERE/climbid-engine-alerts.service" || fail "alerts don't run as climbid-engine"
grep -qx 'StateDirectory=climbid-engine-alerts' "$HERE/climbid-engine-alerts.service" || fail "no state folder for the once-a-day memory"
grep -qx 'SupplementaryGroups=systemd-journal' "$HERE/climbid-engine-alerts.service" || fail "alerts can't read the journal for why the server restarted"

echo "all alerts tests passed"
