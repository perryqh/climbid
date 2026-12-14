#!/usr/bin/env bash
# Installed on the Droplet as /usr/local/sbin/climbid-engine-alerts and run
# hourly by climbid-engine-alerts.timer. Emails the address in
# /etc/climbid-engine/alert-email (deploy/setup-alerts.sh) when:
#   - the server isn't running, or /v1/health doesn't answer on the Droplet;
#   - the server restarted since the last check (a crash or the memory cap);
#   - the data disk is 80% full or more;
#   - the server uses 80% or more of its MemoryMax, or the Droplet has under
#     10% of its memory free;
#   - last night's backup (or its off-site copy) failed, or the newest backup
#     is more than 2 days old.
# Each problem is emailed at most once a day; everything found in one run goes
# in one email. Mail goes through Resend with the sign-in key
# (/etc/climbid-engine/mail-api-key). Without an alert-email it only prints.
# An outside check (deploy/setup-uptime.sh) covers the Droplet being down.
#
# Paths and commands can be overridden for tests: CLIMBID_ENGINE_SRV,
# ALERTS_ETC, ALERTS_STATE, ALERTS_MEMINFO, ALERTS_HEALTH_URL.
set -euo pipefail
SRV=${CLIMBID_ENGINE_SRV:-/srv/climbid-engine}
ETC=${ALERTS_ETC:-/etc/climbid-engine}
STATE=${ALERTS_STATE:-/var/lib/climbid-engine-alerts}
MEMINFO=${ALERTS_MEMINFO:-/proc/meminfo}
HEALTH=${ALERTS_HEALTH_URL:-http://127.0.0.1:8080/v1/health}
DISK_PCT=80
MEM_PCT=80
mkdir -p "$STATE"
today=$(date -u +%Y-%m-%d)

problems=()  # "key|message"
add() { problems+=("$1|$2"); }

# The service.
active=$(systemctl is-active climbid-engine 2>/dev/null || true)
if [ "$active" != active ]; then
  add down "The climbid-engine service is $active."
elif ! curl -sf -m 10 "$HEALTH" >/dev/null; then
  add health "The server is running but $HEALTH doesn't answer."
fi
restarts=$(systemctl show -p NRestarts --value climbid-engine 2>/dev/null || echo 0)
result=$(systemctl show -p Result --value climbid-engine 2>/dev/null || echo unknown)
seen=$(cat "$STATE/restarts" 2>/dev/null || echo "$restarts")
if [[ $restarts =~ ^[0-9]+$ ]] && [[ $seen =~ ^[0-9]+$ ]] && [ "$restarts" -gt "$seen" ]; then
  # systemd resets Result when the service starts again, so after a restart it
  # says success; the journal keeps why the old process ended.
  why=$(journalctl -u climbid-engine --since -2h -o cat --no-pager 2>/dev/null \
    | sed -n "s/.*Failed with result '\([^']*\)'.*/\1/p" | tail -n 1 || true)
  why=${why:-$result}
  case $why in
    oom-kill) why="oom-kill: it hit its MemoryMax" ;;
    signal|core-dump) why="$why: it crashed (journalctl -u climbid-engine)" ;;
    exit-code) why="exit-code: it stopped with an error (journalctl -u climbid-engine)" ;;
  esac
  # A new restart is news every time, so it isn't held to once a day.
  add "restart-$restarts" "The server restarted $((restarts - seen)) time(s) since the last check (why: $why)."
fi
echo "$restarts" > "$STATE/restarts"

# Disk.
used=$(df -P "$SRV" | awk 'NR == 2 { sub("%", "", $5); print $5 }')
if [ "${used:-0}" -ge "$DISK_PCT" ]; then
  add disk "The data disk is ${used}% full ($(df -Ph "$SRV" | awk 'NR == 2 { print $4 }') left)."
fi

# Memory: the service against its cap, and the Droplet as a whole.
cur=$(systemctl show -p MemoryCurrent --value climbid-engine 2>/dev/null || true)
max=$(systemctl show -p MemoryMax --value climbid-engine 2>/dev/null || true)
if [[ $cur =~ ^[0-9]+$ ]] && [[ $max =~ ^[0-9]+$ ]] && [ "$max" -gt 0 ] \
   && [ $((cur * 100 / max)) -ge "$MEM_PCT" ]; then
  add memory "The server uses $((cur / 1048576)) MB of its $((max / 1048576)) MB cap."
fi
total=$(awk '/^MemTotal:/ { print $2 }' "$MEMINFO")
avail=$(awk '/^MemAvailable:/ { print $2 }' "$MEMINFO")
if [ -n "$total" ] && [ -n "$avail" ] && [ $((avail * 100 / total)) -lt 10 ]; then
  add host-memory "The Droplet has only $((avail / 1024)) MB of $((total / 1024)) MB memory free."
fi

# Backups.
if systemctl is-failed --quiet climbid-engine-backup.service 2>/dev/null; then
  add backup-failed "Last night's backup failed: journalctl -u climbid-engine-backup"
fi
newest=$(ls -1t "$SRV"/backups/data-*.tar.gz 2>/dev/null | head -n 1 || true)
if [ -z "$newest" ]; then
  add backup-missing "There is no backup in $SRV/backups."
elif [ -n "$(find "$newest" -mmin +2880)" ]; then
  add backup-old "The newest backup, $(basename "$newest"), is more than 2 days old."
fi

# Keep problems not yet reported today; remember them.
fresh=()
for p in "${problems[@]+"${problems[@]}"}"; do
  key=${p%%|*}
  [ "$(cat "$STATE/sent-$key" 2>/dev/null || true)" = "$today" ] && continue
  fresh+=("${p#*|}")
  echo "$today" > "$STATE/sent-$key"
done
# A problem that cleared may be reported again the day it comes back.
for f in "$STATE"/sent-*; do
  [ -e "$f" ] || continue
  key=${f##*/sent-}
  printf '%s\n' "${problems[@]+"${problems[@]}"}" | grep -q "^$key|" || rm -f "$f"
done

if [ ${#problems[@]} -eq 0 ]; then echo "all clear"; exit 0; fi
printf 'problem: %s\n' "${problems[@]#*|}"
[ ${#fresh[@]} -gt 0 ] || { echo "(already emailed today)"; exit 0; }

to=$(sed -n 1p "$ETC/alert-email" 2>/dev/null || true)
key=$(cat "$ETC/mail-api-key" 2>/dev/null || true)
if [ -z "$to" ] || [ -z "$key" ]; then
  echo "no $ETC/alert-email or mail-api-key: not emailed (deploy/setup-alerts.sh)"
  # Forget them so they're emailed once mail is set up.
  rm -f "$STATE"/sent-*
  exit 0
fi
# JSON strings: escape backslashes and quotes; messages hold no other specials.
esc() { local s=${1//\\/\\\\}; printf '%s' "${s//\"/\\\"}"; }
body="Problems on $(hostname) at $(date -u '+%Y-%m-%d %H:%M') UTC:"
for m in "${fresh[@]}"; do body="$body\\n- $(esc "$m")"; done
body="$body\\n\\nEach problem is emailed at most once a day. Checks: deploy/alerts.sh."
# The key goes in a header file, not on the command line where `ps` shows it.
hdr=$(umask 077; mktemp)
printf 'Authorization: Bearer %s\n' "$key" > "$hdr"
subject="ClimbID server: ${fresh[0]}"
[ ${#fresh[@]} -eq 1 ] || subject="ClimbID server: ${#fresh[@]} problems"
printf '{"from":"ClimbID alerts <alerts@climbid.app>","to":["%s"],"subject":"%s","text":"%s"}' \
  "$(esc "$to")" "$(esc "$subject")" "$body" \
  | curl -sf -m 30 https://api.resend.com/emails -H @"$hdr" \
      -H 'Content-Type: application/json' --data-binary @- >/dev/null \
  || { echo "sending the alert email failed" >&2; rm -f "$STATE"/sent-* "$hdr"; exit 1; }
rm -f "$hdr"
echo "emailed $to"
