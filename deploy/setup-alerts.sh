#!/usr/bin/env bash
# Once: turns on the hourly server checks (alerts.sh) and says where they email.
#   deploy/setup-alerts.sh <droplet-ip> <email>
# e.g. deploy/setup-alerts.sh 104.236.16.201 perry@hertler.org
#
# Mail goes through Resend with the sign-in key, so run deploy/setup-mail.sh
# first. Installs the check and its timer right away (deploys keep them up to
# date after that), runs it once and shows what it found. Running it again
# changes the address. For the Droplet being down altogether, which it can't
# report itself, also run deploy/setup-uptime.sh.
set -euo pipefail
HOST=${1:?droplet ip}
EMAIL=${2:?email to send alerts to}
case "$EMAIL" in *@*.*) ;; *) echo "$EMAIL doesn't look like an email address" >&2; exit 1 ;; esac
HERE=$(cd "$(dirname "$0")" && pwd)
SSH="ssh -o StrictHostKeyChecking=accept-new root@$HOST"

$SSH test -s /etc/climbid-engine/mail-api-key \
  || { echo "No Resend key on the Droplet yet: run deploy/setup-mail.sh $HOST first." >&2; exit 1; }
echo "$EMAIL" | $SSH "cat > /etc/climbid-engine/alert-email && chown root:climbid-engine /etc/climbid-engine/alert-email && chmod 640 /etc/climbid-engine/alert-email"
scp -q "$HERE/alerts.sh" "root@$HOST:/usr/local/sbin/climbid-engine-alerts"
scp -q "$HERE/climbid-engine-alerts.service" "$HERE/climbid-engine-alerts.timer" "root@$HOST:/etc/systemd/system/"
$SSH "chmod 755 /usr/local/sbin/climbid-engine-alerts && systemctl daemon-reload && systemctl enable --now climbid-engine-alerts.timer >/dev/null 2>&1 \
  && systemctl start climbid-engine-alerts.service; journalctl -u climbid-engine-alerts -n 10 --no-pager -o cat"
echo "Done. The Droplet checks itself hourly and emails $EMAIL when something needs attention."
