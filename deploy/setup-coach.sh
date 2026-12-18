#!/usr/bin/env bash
# Once: turns on "Ask what went wrong" after Identify finds no wall (issue 230).
#   deploy/setup-coach.sh <droplet-ip> [per-day] [monthly-usd]
# e.g. deploy/setup-coach.sh 203.0.113.10 5 2
#
# Asks for an Anthropic API key (https://console.anthropic.com) without echoing
# it, stores it on the Droplet readable only by root and the service, and
# restarts the service. The server holds each account to [per-day] answers in
# any 24 hours (default 5) and everyone to [monthly-usd] dollars a calendar
# month (default 2). Set a matching spend limit on the key's workspace in the
# Anthropic Console too, as a second fence. Running it again replaces the key
# and the caps. To turn coaching off: delete /etc/climbid-engine/coach.env and
# restart.
set -euo pipefail
HOST=${1:?droplet ip}
PER_DAY=${2:-5}
MONTHLY=${3:-2}
SSH="ssh -o StrictHostKeyChecking=accept-new root@$HOST"

case "$PER_DAY" in ''|*[!0-9]*) echo "per-day must be a whole number" >&2; exit 1 ;; esac
case "$MONTHLY" in ''|*[!0-9.]*) echo "monthly-usd must be a number of dollars" >&2; exit 1 ;; esac

read -r -s -p "Anthropic API key (starts with sk-ant-): " KEY
echo
case "$KEY" in sk-ant-*) ;; *) echo "That doesn't look like an Anthropic key." >&2; exit 1 ;; esac

printf '%s\n' "$KEY" | $SSH "umask 027; cat > /etc/climbid-engine/coach-api-key && chown root:climbid-engine /etc/climbid-engine/coach-api-key && chmod 640 /etc/climbid-engine/coach-api-key"
echo "COACH_ARGS=\"--coach-api-key-file /etc/climbid-engine/coach-api-key --coach-per-day $PER_DAY --coach-monthly-usd $MONTHLY\"" \
  | $SSH "cat > /etc/climbid-engine/coach.env && chown root:climbid-engine /etc/climbid-engine/coach.env && chmod 640 /etc/climbid-engine/coach.env"
$SSH "systemctl restart climbid-engine && sleep 2 && journalctl -u climbid-engine -n 40 --no-pager | grep -E 'photo coaching|error' || true"
echo "Done. A no-match answer on https://climbid.app/identify should now offer 'Ask what went wrong'."
