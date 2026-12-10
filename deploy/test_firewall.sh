#!/usr/bin/env bash
# Tests deploy/setup-firewall.sh with ssh, curl and ufw stubbed. Run by CI; no
# root or network needed.
#   deploy/test_firewall.sh
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
has() { grep -qF -- "$2" "$1" || fail "$1 lacks: $2"; }
lacks() { ! grep -qF -- "$2" "$1" || fail "$1 has: $2"; }

mkdir -p "$T"/{stub,cf}
# ssh runs the remote command here, with the stubbed ufw first on PATH.
cat > "$T/stub/ssh" <<EOF
#!/usr/bin/env bash
while [ "\$1" = -o ]; do shift 2; done
echo "\$1" >> "$T/ssh.log"; shift
PATH="$T/stub:\$PATH" "\$@"
EOF
cat > "$T/stub/ufw" <<EOF
#!/usr/bin/env bash
echo "ufw \$*" >> "$T/ufw.log"
EOF
# curl serves cf/<last part of the URL>, and fails when there is none.
cat > "$T/stub/curl" <<EOF
#!/usr/bin/env bash
for a; do u=\$a; done
f="$T/cf/\${u##*/}"
[ -f "\$f" ] && cat "\$f"
EOF
chmod +x "$T"/stub/*
run() {
  rm -f "$T/ufw.log"
  PATH="$T/stub:$PATH" SSH=ssh CF_IPS_URL=https://cf.test "$HERE/setup-firewall.sh" "$@" > "$T/out" 2>&1
}

for i in $(seq 15); do echo "198.51.$i.0/24"; done > "$T/cf/ips-v4"
for i in $(seq 7); do echo "2001:db8:$i::/48"; done > "$T/cf/ips-v6"

# Locks 80/443 to every range, keeps SSH, and only then closes the open rules.
run 203.0.113.10 || { cat "$T/out"; fail "setup failed"; }
has "$T/ssh.log" "root@203.0.113.10"
has "$T/ufw.log" "ufw allow OpenSSH"
has "$T/ufw.log" "ufw allow proto tcp from 198.51.1.0/24 to any port 80,443 comment cloudflare"
has "$T/ufw.log" "ufw allow proto tcp from 198.51.15.0/24 to any port 80,443 comment cloudflare"
has "$T/ufw.log" "ufw allow proto tcp from 2001:db8:7::/48 to any port 80,443 comment cloudflare"
[ "$(grep -c 'comment cloudflare' "$T/ufw.log")" = 22 ] || fail "expected 22 range rules"
last_allow=$(grep -n 'comment cloudflare' "$T/ufw.log" | tail -1 | cut -d: -f1)
first_delete=$(grep -n 'delete allow' "$T/ufw.log" | head -1 | cut -d: -f1)
[ "$first_delete" -gt "$last_allow" ] || fail "closed the open rules before letting Cloudflare in"
has "$T/ufw.log" "ufw --force delete allow 80/tcp"
has "$T/ufw.log" "ufw --force delete allow 443/tcp"
has "$T/ufw.log" "ufw --force enable"
has "$T/out" "15 IPv4 and 7 IPv6"

# Windows line endings from the download are fine.
sed -i 's/$/\r/' "$T/cf/ips-v4"
run 203.0.113.10 || { cat "$T/out"; fail "CRLF list refused"; }
lacks "$T/ufw.log" $'\r'
sed -i 's/\r$//' "$T/cf/ips-v4"

# A garbled, short or missing list changes nothing.
cp "$T/cf/ips-v4" "$T/v4.good"
echo "<html>oops</html>" >> "$T/cf/ips-v4"
if run 203.0.113.10; then fail "accepted a garbled list"; fi
has "$T/out" "unexpected lines"
[ ! -e "$T/ufw.log" ] || fail "touched ufw with a garbled list"
head -3 "$T/v4.good" > "$T/cf/ips-v4"
if run 203.0.113.10; then fail "accepted a short list"; fi
has "$T/out" "looks short"
[ ! -e "$T/ufw.log" ] || fail "touched ufw with a short list"
cp "$T/v4.good" "$T/cf/ips-v4"; rm "$T/cf/ips-v6"
if run 203.0.113.10; then fail "went on without the IPv6 list"; fi
[ ! -e "$T/ufw.log" ] || fail "touched ufw without the IPv6 list"

# --undo opens 80 and 443 to everyone again.
run --undo 203.0.113.10 || { cat "$T/out"; fail "undo failed"; }
has "$T/ufw.log" "ufw allow 80/tcp"
has "$T/ufw.log" "ufw allow 443/tcp"
lacks "$T/ufw.log" "delete"

echo "test_firewall: ok"
