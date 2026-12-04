#!/usr/bin/env bash
# Tests deploy/import-field-export.sh against a fake Droplet in a temp folder:
# ssh runs its command here, rsync copies locally, and systemctl, chown and
# journalctl are stubs.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/.." && pwd)
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

REAL_RSYNC=$(command -v rsync) || fail "rsync is not installed"
export REAL_RSYNC
S="$T/srv"
mkdir -p "$S/photos/files/photos" "$S/captures/photos" "$T/stub"
# The Droplet already has one of the example's two photos.
echo jpeg > "$S/photos/files/photos/2a82b15c-6cae-57d6-a74f-d83fd841eac0_1796228341498.jpg"

cat > "$T/stub/ssh" <<'EOF'
#!/usr/bin/env bash
for last; do :; done
bash -c "$last"
EOF
cat > "$T/stub/rsync" <<'EOF'
#!/usr/bin/env bash
args=()
for a; do args+=("${a#root@*:}"); done
exec "$REAL_RSYNC" "${args[@]}"
EOF
for c in systemctl chown journalctl; do printf '#!/bin/sh\necho "%s $*" >> "%s"\n' "$c" "$T/calls" > "$T/stub/$c"; done
printf '#!/bin/sh\nexit 0\n' > "$T/stub/curl"
chmod +x "$T"/stub/*

# An export like the app writes: inventory.json, photos/, and the legacy files.
X="$T/export"
mkdir -p "$X/photos"
cp "$ROOT/contracts/examples/field-export-inventory.json" "$X/inventory.json"
echo jpeg > "$X/photos/2a82b15c-6cae-57d6-a74f-d83fd841eac0_1796228341498.jpg"
echo jpeg > "$X/photos/legacy_1796228000000.jpg"
echo '[]' > "$X/photo_overrides.json"
(cd "$X" && zip -qr "$T/field_export.zip" .)

run() { PATH="$T/stub:$PATH" CLIMBID_ENGINE_SRV="$S" bash "$HERE/import-field-export.sh" 1.2.3.4 "$@"; }
NAME=android-20261203-010640

echo "-- a dry run counts and changes nothing"
OUT=$(run "$T/field_export.zip" --dry-run)
grep -q "2 photos, 1 not on the Droplet yet" <<<"$OUT" || fail "dry run said: $OUT"
[ -e "$S/imports/$NAME" ] && fail "dry run imported"
[ -e "$T/calls" ] && fail "dry run restarted"

echo "-- imports into its own folder and restarts"
run "$T/field_export.zip" >/dev/null
[ -f "$S/imports/$NAME/inventory.json" ] || fail "no inventory imported"
[ -f "$S/imports/$NAME/photos/legacy_1796228000000.jpg" ] || fail "photo not imported"
[ -e "$S/imports/$NAME/photo_overrides.json" ] && fail "legacy file copied"
[ -e "$S/imports/$NAME.tmp" ] && fail "temp folder left behind"
grep -q "systemctl restart climbid-engine" "$T/calls" || fail "no restart"
grep -q "chown -R climbid-engine:climbid-engine $S/imports" "$T/calls" || fail "no chown"

echo "-- importing the same export again does nothing"
OUT=$(run "$T/field_export.zip")
grep -q "Nothing to import" <<<"$OUT" || fail "second import said: $OUT"

echo "-- an export from before inventory.json is refused"
rm "$X/inventory.json" "$T/field_export.zip"
(cd "$X" && zip -qr "$T/field_export.zip" .)
if run "$T/field_export.zip" >/dev/null 2>&1; then fail "old export accepted"; fi

echo "all import tests passed"
