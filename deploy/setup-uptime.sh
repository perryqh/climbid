#!/usr/bin/env bash
# Once: a DigitalOcean Uptime check that emails when the site stops answering
# from outside (the Droplet down, Caddy or its certificate broken, DNS wrong):
# the cases the Droplet's own hourly check (setup-alerts.sh) can't report.
#   deploy/setup-uptime.sh <email> [url]
# e.g. deploy/setup-uptime.sh you@example.com
# The email must belong to the DigitalOcean account. url defaults to
# https://climbid.app/v1/health. Checks from the US east and west and Europe;
# alerts when it's down for 2 minutes, slow (over 5 s for 5 minutes), or the
# certificate has under 14 days left. Needs doctl signed in, like
# create-droplet.sh. Running it again keeps the check and adds any missing alert.
set -euo pipefail
EMAIL=${1:?email on the DigitalOcean account}
URL=${2:-https://climbid.app/v1/health}
NAME=climbid-health

ID=$(doctl monitoring uptime list --format ID,Name --no-header | awk -v n="$NAME" '$2 == n {print $1; exit}')
if [ -n "$ID" ]; then
  echo "Uptime check $NAME already exists ($ID); adding any missing alerts."
else
  ID=$(doctl monitoring uptime create "$NAME" --target "$URL" --type https \
    --regions us_east,us_west,eu_west --format ID --no-header)
fi
HAVE=$(doctl monitoring uptime alert list "$ID" --format Name --no-header)
# alert <name> <type> <period> <threshold> <comparison>. doctl insists on a
# comparison for every type, though down_global ignores it and the threshold.
alert() {
  if grep -qxF "$1" <<<"$HAVE"; then echo "  $1: already there"; return; fi
  doctl monitoring uptime alert create "$ID" --name "$1" --type "$2" --period "$3" \
    --threshold "$4" --comparison "$5" --emails "$EMAIL" >/dev/null
  echo "  $1: added"
}
alert "ClimbID is down" down_global 2m 1 greater_than
alert "ClimbID is slow" latency 5m 5000 greater_than
alert "ClimbID certificate expires soon" ssl_expiry 2m 14 less_than
echo "Uptime check $NAME on $URL, alerts to $EMAIL:"
doctl monitoring uptime alert list "$ID"
