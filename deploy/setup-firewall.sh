#!/usr/bin/env bash
# Once (and again whenever Cloudflare adds ranges): lets only Cloudflare reach
# the Droplet's web ports, so nobody who knows its address can go around the
# proxy's protection. SSH stays open.
#   deploy/setup-firewall.sh <droplet-ip>          lock 80 and 443 to Cloudflare
#   deploy/setup-firewall.sh --undo <droplet-ip>   open 80 and 443 to everyone again
#
# Cloudflare's ranges come from https://www.cloudflare.com/ips-v4 and ips-v6 on
# the machine running this, and are checked before anything changes. Let's
# Encrypt renewals keep working: they reach Caddy through Cloudflare too.
# Rules for ranges Cloudflare later drops are left in place; remove them with
# `ufw status numbered` and `ufw delete <n>` on the Droplet.
set -euo pipefail
UNDO=0
[ "${1:-}" = --undo ] && { UNDO=1; shift; }
HOST=${1:?droplet ip}
SSH=${SSH:-ssh -o StrictHostKeyChecking=accept-new}
CF=${CF_IPS_URL:-https://www.cloudflare.com}

if [ "$UNDO" = 1 ]; then
  $SSH "root@$HOST" bash -s <<'R'
set -euo pipefail
ufw allow 80/tcp >/dev/null
ufw allow 443/tcp >/dev/null
ufw status verbose
R
  echo "Done: 80 and 443 are open to everyone again."
  exit 0
fi

v4=$(curl -sfL "$CF/ips-v4") || { echo "couldn't fetch $CF/ips-v4" >&2; exit 1; }
v6=$(curl -sfL "$CF/ips-v6") || { echo "couldn't fetch $CF/ips-v6" >&2; exit 1; }
ranges=$(printf '%s\n%s\n' "$v4" "$v6" | tr -d '\r' | sed '/^$/d')
# Every line must be a CIDR, and there must be about as many as Cloudflare
# has had for years: a partial or garbled list would cut off real visitors.
bad=$(printf '%s\n' "$ranges" | grep -Ev '^([0-9]{1,3}\.){3}[0-9]{1,3}/[0-9]{1,2}$|^[0-9a-f:]+/[0-9]{1,3}$' || true)
[ -z "$bad" ] || { echo "unexpected lines in Cloudflare's list: $bad" >&2; exit 1; }
n4=$(printf '%s\n' "$v4" | grep -c / || true)
n6=$(printf '%s\n' "$v6" | grep -c / || true)
[ "$n4" -ge 10 ] && [ "$n6" -ge 5 ] || { echo "Cloudflare's list looks short ($n4 IPv4, $n6 IPv6); not changing anything" >&2; exit 1; }

# The script goes over stdin and the ranges as its arguments (checked above,
# so they hold nothing the remote shell would read specially).
# shellcheck disable=SC2086 # one argument per range
$SSH "root@$HOST" bash -s -- $ranges <<'R'
set -euo pipefail
ufw allow OpenSSH >/dev/null
for cidr in "$@"; do
  ufw allow proto tcp from "$cidr" to any port 80,443 comment cloudflare >/dev/null
done
# Only now, with Cloudflare let in, close the doors open to everyone.
ufw --force delete allow 80/tcp >/dev/null 2>&1 || true
ufw --force delete allow 443/tcp >/dev/null 2>&1 || true
ufw --force enable >/dev/null
ufw status verbose
R
echo "Done: only Cloudflare ($n4 IPv4 and $n6 IPv6 ranges) reaches 80 and 443; SSH is unchanged."
echo "Check: curl -sf https://climbid.app/v1/health should still answer, and"
echo "curl -m 5 -k https://$HOST/ should now time out."
