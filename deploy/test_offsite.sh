#!/usr/bin/env bash
# Tests deploy/offsite.sh with real age and rclone stubbed by a folder that
# stands in for the bucket. Run by CI; needs `age` and `age-keygen`, no network.
#   deploy/test_offsite.sh
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

mkdir -p "$T"/{stub,bucket,srv/backups,srv/photos/files,srv/captures/photos}
age-keygen -o "$T/key.txt" 2>/dev/null
age-keygen -y "$T/key.txt" > "$T/recipients"
# rclone: `rcat offsite:<bucket>/<path>` writes stdin to $T/bucket/<bucket>/<path>.
# It logs its arguments and the remote settings it was given, and fails while
# $T/rclone-down exists.
cat > "$T/stub/rclone" <<EOF
#!/usr/bin/env bash
echo "args: \$*" >> "$T/rclone.log"
env | grep '^RCLONE_' | sort >> "$T/rclone.env"
[ -e "$T/rclone-down" ] && { cat >/dev/null; exit 1; }
[ "\$1" = rcat ] || exit 2
p=\${2#offsite:}
mkdir -p "$T/bucket/\$(dirname "\$p")"
cat > "$T/bucket/\$p"
EOF
# date: the weekday comes from $FAKE_DOW (1 = Monday ... 7 = Sunday).
cat > "$T/stub/date" <<'EOF'
#!/bin/sh
for a; do [ "$a" = +%u ] && { echo "${FAKE_DOW:-3}"; exit 0; }; done
exec /bin/date "$@"
EOF
chmod +x "$T"/stub/*

export CLIMBID_ENGINE_SRV="$T/srv" OFFSITE_RECIPIENTS="$T/recipients"
run() { PATH="$T/stub:$PATH" bash "$HERE/offsite.sh"; }
setup() {
  export OFFSITE_ENDPOINT=https://s3.us-west-004.backblazeb2.com OFFSITE_REGION=us-west-004
  export OFFSITE_BUCKET=climbid-backups OFFSITE_KEY_ID=key-id-123 OFFSITE_SECRET=very-secret-value
}
today=$(date -u +%Y%m%d)
echo "databases and inventories" > "$T/data.src"
tar -czf "$T/srv/backups/data-$today.tar.gz" -C "$T" data.src
touch -d '2 days ago' "$T/srv/backups/data-20000101.tar.gz"
echo jpeg-a > "$T/srv/photos/files/a.jpg"; echo '{}' > "$T/srv/photos/inventory.json"
echo jpeg-c > "$T/srv/captures/photos/web_1.jpg"; echo half > "$T/srv/captures/photos/web_2.jpg.tmp"

echo "-- not set up: says so, sends nothing, succeeds"
out=$(run) || fail "failed without off-site settings"
grep -q 'not set up' <<<"$out" || fail "didn't say off-site isn't set up"
[ -e "$T/rclone.log" ] && fail "called rclone without settings"

echo "-- refuses without a key to encrypt to"
setup
if OFFSITE_RECIPIENTS="$T/nothing" run 2>/dev/null; then fail "ran without recipients"; fi
[ -e "$T/rclone.log" ] && fail "uploaded without recipients"
if OFFSITE_SECRET='' run 2>/dev/null; then fail "ran without a secret"; fi

echo "-- a weekday sends tonight's data tarball, encrypted, and no photos"
run >/dev/null
obj="$T/bucket/climbid-backups/data/data-$today.tar.gz.age"
[ -f "$obj" ] || fail "tonight's tarball not uploaded: $(find "$T/bucket" -type f)"
[ "$(find "$T/bucket" -type f | wc -l)" = 1 ] || fail "sent more than tonight's tarball"
head -c 21 "$obj" | grep -q '^age-encryption.org/v1' || fail "upload isn't age-encrypted"
grep -q 'databases and inventories' "$obj" && fail "plaintext found in the upload"
age -d -i "$T/key.txt" "$obj" | cmp -s - "$T/srv/backups/data-$today.tar.gz" || fail "decrypted upload differs from the tarball"

echo "-- the secret stays off the command line, and the remote is set up for S3"
grep -q very-secret-value "$T/rclone.log" && fail "secret on rclone's command line"
grep -qx 'RCLONE_CONFIG_OFFSITE_SECRET_ACCESS_KEY=very-secret-value' "$T/rclone.env" || fail "secret not passed in the environment"
grep -qx 'RCLONE_CONFIG_OFFSITE_ACCESS_KEY_ID=key-id-123' "$T/rclone.env" || fail "key id not passed"
grep -qx 'RCLONE_CONFIG_OFFSITE_TYPE=s3' "$T/rclone.env" || fail "remote isn't S3"
grep -qx 'RCLONE_CONFIG_OFFSITE_ENDPOINT=https://s3.us-west-004.backblazeb2.com' "$T/rclone.env" || fail "endpoint not passed"
grep -qx 'RCLONE_CONFIG_OFFSITE_NO_CHECK_BUCKET=true' "$T/rclone.env" || fail "a write-only key would fail the bucket check"
grep -E '^args:' "$T/rclone.log" | grep -qv '^args: rcat ' && fail "rclone asked to do more than upload (a write-only key can't delete)"

echo "-- Sunday also sends every photo and capture, without half-written files"
rm -rf "$T/bucket"/*
FAKE_DOW=7 run >/dev/null
p="$T/bucket/climbid-backups/photos/photos-$today.tar.age"
[ -f "$p" ] || fail "Sunday photo upload missing"
age -d -i "$T/key.txt" "$p" | tar -t > "$T/list"
for f in photos/files/a.jpg photos/inventory.json captures/photos/web_1.jpg; do
  grep -qx "$f" "$T/list" || fail "photo backup is missing $f"
done
grep -q '\.tmp$' "$T/list" && fail "photo backup holds a half-written file"
[ -f "$T/bucket/climbid-backups/data/data-$today.tar.gz.age" ] || fail "Sunday skipped the data tarball"

echo "-- OFFSITE_PHOTOS_NOW=1 sends photos on any day"
rm -rf "$T/bucket"/*
OFFSITE_PHOTOS_NOW=1 run >/dev/null
[ -f "$p" ] || fail "OFFSITE_PHOTOS_NOW=1 sent no photos"

echo "-- a failed upload fails the run"
touch "$T/rclone-down"
if run >/dev/null 2>&1; then fail "a failed upload reported success"; fi
if FAKE_DOW=7 run >/dev/null 2>&1; then fail "a failed photo upload reported success"; fi
rm "$T/rclone-down"

echo "-- a recipients file age can't use fails the run"
echo not-a-key > "$T/bad-recipients"
if OFFSITE_RECIPIENTS="$T/bad-recipients" run >/dev/null 2>&1; then fail "a bad key reported success"; fi

echo "-- nothing to send fails the run"
rm "$T"/srv/backups/*.tar.gz
if run >/dev/null 2>&1; then fail "succeeded with no tarball to send"; fi

echo "all off-site tests passed"
