#!/usr/bin/env bash
# Once: turns on "Email me a sign-in link" on the web sign-in pages.
#   deploy/setup-mail.sh <droplet-ip>
# e.g. deploy/setup-mail.sh 104.236.16.201
#
# Asks for a Resend API key (https://resend.com, "Sending access" to the
# verified domain) without echoing it, for mail from ClimbID <signin@climbid.app>
# (serve's --mail-from default), stores it on the Droplet readable only by
# root and the service, and restarts the service. Running it again replaces the
# key. To turn email sign-in off: delete /etc/climbid-engine/mail.env and restart.
set -euo pipefail
HOST=${1:?droplet ip}
SSH="ssh -o StrictHostKeyChecking=accept-new root@$HOST"

read -r -s -p "Resend API key (starts with re_): " KEY
echo
case "$KEY" in re_*) ;; *) echo "That doesn't look like a Resend key." >&2; exit 1 ;; esac

printf '%s\n' "$KEY" | $SSH "umask 027; cat > /etc/climbid-engine/mail-api-key && chown root:climbid-engine /etc/climbid-engine/mail-api-key && chmod 640 /etc/climbid-engine/mail-api-key"
echo 'MAIL_ARGS="--mail-api-key-file /etc/climbid-engine/mail-api-key"' \
  | $SSH "cat > /etc/climbid-engine/mail.env && chown root:climbid-engine /etc/climbid-engine/mail.env && chmod 640 /etc/climbid-engine/mail.env"
$SSH "systemctl restart climbid-engine && sleep 2 && journalctl -u climbid-engine -n 40 --no-pager | grep -E 'email sign-in|error' || true"
echo "Done. The sign-in page at https://climbid.app/app should now offer 'Email me a sign-in link'."
