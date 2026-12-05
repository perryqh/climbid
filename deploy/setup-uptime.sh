#!/usr/bin/env bash
# Once: a DigitalOcean Uptime check that emails when the site stops answering
# from outside (the Droplet down, Caddy or its certificate broken, DNS wrong):
# the cases the Droplet's own hourly check (setup-alerts.sh) can't report.
#   deploy/setup-uptime.sh <email> [url]
# e.g. deploy/setup-uptime.sh perry@hertler.org
# The email must belong to the DigitalOcean account. url defaults to
# https://climbid.app/v1/health. Checks from the US east and west and Europe;
# alerts when it's down for 2 minutes, slow (over 5 s for 5 minutes), or the
# certificate has under 14 days left. Needs doctl signed in, like
# create-droplet.sh. Running it again leaves an existing check alone.
set -euo pipefail
EMAIL=${1:?email on the DigitalOcean account}
URL=${2:-https://climbid.app/v1/health}
NAME=climbid-health

ID=$(doctl monitoring uptime list --format ID,Name --no-header | awk -v n="$NAME" '$2 == n {print $1; exit}')
if [ -n "$ID" ]; then
  echo "Uptime check $NAME already exists ($ID):"
  doctl monitoring uptime alert list "$ID"
  exit 0
fi
ID=$(doctl monitoring uptime create "$NAME" --target "$URL" --type https \
  --regions us_east,us_west,eu_west --format ID --no-header)
# alert <name> <type> <period> [more flags]
alert() {
  doctl monitoring uptime alert create "$ID" --name "$1" --type "$2" --period "$3" \
    --emails "$EMAIL" "${@:4}" >/dev/null
}
alert "ClimbID is down" down_global 2m
alert "ClimbID is slow" latency 5m --threshold 5000 --comparison greater_than
alert "ClimbID certificate expires soon" ssl_expiry 2m --threshold 14 --comparison less_than
echo "Uptime check $NAME on $URL, alerts to $EMAIL:"
doctl monitoring uptime alert list "$ID"
