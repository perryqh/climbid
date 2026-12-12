# Command line: desk, checks, evals and the identify API

The `climbid-engine` and `climbid-matcher` commands, run from a checkout. Paths like `~/Software/climbid-project/field/2026-12-02` are examples: use any folder of reference photos.

## Drawing route lines

On the Mac, with the field photos and a climbid-data pack:

```sh
cargo run --release -- desk ~/Software/climbid-project/field/2026-12-02 \
  --annotations climbid.db --pack path/to/pack.db
# open http://127.0.0.1:8787/
```

Pick a photo on the left and a climb on the right, then click up the route from its start. Climbs Edit Mode tagged on the photo are listed first, left to right. Press Keys in the tool for the shortcuts. Save writes the photo's sidecar into `annotations.db` (a SQLite file, created if missing) only when it passes the check.

Without `--pack` the tool still works, but the climb list is limited to the photo's Edit Mode tags and climb IDs aren't checked against OpenBeta.

The photo folder can be any folder of JPEGs, or one laid out like a field export (the server's photos and web captures are): its `inventory.json` supplies each photo's wall and climb tags, GPS fix, heading and shot type (format: [`field-export.md`](field-export.md)). A pack whose `schema_version` isn't one `crates/topo/src/pack.rs` supports is refused.

## Getting the annotations

Annotations aren't kept in this repo. The server's `climbid.db` is the master copy (see [the database](web-app.md), under "The database"); `deploy/pull.sh` copies a snapshot of it here, and every command below reads it with `--annotations` (default `climbid.db`, which git ignores). The copy also holds people's email addresses, so keep it private. `cargo run -- annotations export climbid.db <folder>` writes it out as plain JSON sidecars to read or diff.

## Checking sidecars

```sh
cargo run -- check climbid.db --photos ~/Software/climbid-project/field/2026-12-02 --pack path/to/pack.db
```

Exits 1 on any error. `--json` prints machine-readable results.

## Testing lines on other photos

```sh
cargo run --release --bin climbid-matcher -- eval-lines ~/Software/climbid-project/field/2026-12-02 --annotations climbid.db --out eval-lines
```

For every pair of annotated photos that share a climb, this projects the climb's line from one photo onto the other and measures how far it lands from the line drawn there (percent of the image diagonal). `eval-lines/report.md` has the summary by confidence tier, every pair and every line. `eval-lines/overlays/` shows each target photo with the hand-drawn lines in white and the projected ones in green (high), yellow (medium) or red (low), dashed where unsupported or hidden. Pairs with fewer than 40 photo-wide inliers count as different rock and are skipped.

`--hand-only` uses only lines a person drew, on both photos of every pair: carried, pre-filled and confirmed lines agree with a carry by construction, so they would flatter the score. The report's **By change of view** table groups lines by roughly how far the camera swung between the two photos (estimated from how much the photo-wide fit squashes one way), so you can see up to what angle lines carry well. Each pair's estimate is in the Pairs table too.

Add `--gold` to score only the gold test set: reference photos' lines projected onto held-out test photos, against the lines a person drew there. See [gold-set.md](gold-set.md).

XFeat ("Accelerated Features for Lightweight Image Matching", CVPR 2024, https://github.com/verlab/accelerated_features) is Apache-2.0; its licence is in `crates/extract/models/LICENSE-xfeat`. `crates/extract/models/xfeat.onnx` (2.6 MB) is built by `scripts/export_xfeat.py`, and `scripts/xfeat_reference.py` with `examples/xfeat_parity.rs` checks the Rust output against the Python original.

## Identifying a wall from one photo

```sh
cargo run --release --bin climbid-matcher -- identify new-photo.jpg --photos ~/Software/climbid-project/field/2026-12-02 \
  --annotations climbid.db --out identify
```

This compares the photo with every annotated reference photo taken within 150 m of it (`--radius`), using the photos' GPS. Phone fixes under the bluff can be kilometres off, so when nothing nearby matches it tries every reference. It picks the references that show the same rock and carries their lines over, one per climb, keeping the most confident.

A reference counts as the same rock only when all of these hold:

- at least 40 photo-wide RANSAC inliers, and at least 5% of the tentative matches;
- the inliers cover at least 15% of an 8 x 8 grid over both photos (chance agreements bunch on one patch);
- the homography is one two views of a wall can have: it doesn't mirror the reference or put the plane's horizon inside it (which would fold lines over), it scales by 1/6 to 6, and it stretches one way at most 4 times more than the other.

Below that, references with at least 15 inliers (5% of matches, no fold) make it say "not sure" and name up to three walls, best first, without drawing lines. Otherwise it's no match. It prints what it matched and writes `identify/identify.json` (lines as 0 to 1 fractions, with tier and source reference) and `identify/overlay.jpg`. A photo is held out from its own identification unless `--include-self` is given, so reference photos double as tests. Reference features are cached in `target/feature-cache`, keyed by each photo's hash. A reference's `rock_mask`, when drawn, limits its features to the rock.

## Measuring false matches

```sh
scripts/fetch_negatives.sh eval-negatives    # 23 public photos with no reference rock
cargo run --release --bin climbid-matcher -- eval-identify ~/Software/climbid-project/field/2026-12-02 \
  --labels eval/labels-2026-12-02.json --negatives eval-negatives --out eval-identify
```

This runs the real identify (GPS prior and fall-back to every reference included) on:

- every reference photo held out, expecting a reference that shares a climb with it;
- every reference photo again with all those references held out too, so it shows rock the index has never seen (any answer is wrong);
- the field photos in `--labels`, each listing which references' rock it shows (empty for none);
- every JPEG in `--negatives` (trees, other walls, buildings, textures).

`eval-identify/report.md` gives precision when answering, answer rate on reference rock, false matches on the rest, the strongest chance agreement seen between photos of different rock, and what an inliers-only rule would do at other thresholds. It takes about 3 minutes on 11 references.

## Checking a running server on its own photos

```sh
climbid-engine identify-check --url http://127.0.0.1:8092 --db climbid.db \
  --photos photos --captures captures --api-key-file key
```

Sends a few of the server's own photos that have lines to its `/v1/identify`, without a location, and prints `ok` or `MISS` with the reason for each. `--references N` (default 5) picks reference photos, one per wall first; each must come back as a match on its own wall with at least one of its climbs, or the command exits 1. `--gold N` (default 5) also sends gold-set photos (role Test, held out of matching); those are reported but don't fail the check. It reads a snapshot of the database, so it's safe while the server runs. Staging runs it on every new build before serving it (`deploy/staging/box-autoupdate.sh`), and every night with `--references 0` and a large `--gold` to measure the whole gold set (`deploy/staging/box-eval.sh`).

## Running the identify API

Scripts and the evals call `POST /v1/identify` with a JPEG and its GPS fix, and gets back the climbs on the photo with a line for each, as 0 to 1 fractions of the upright photo. The contract is `contracts/identify-v1.yaml`, owned here: change it in the same PR as the server.

```sh
CLIMBID_ENGINE_API_KEYS=dev-key cargo run --release -- serve \
  --photos ~/Software/climbid-project/field/2026-12-02 --db climbid.db
# listening on http://127.0.0.1:8080/v1/identify

curl -s http://127.0.0.1:8080/v1/identify -H 'Authorization: Bearer dev-key' \
  -F photo=@new-photo.jpg -F lat=43.4136 -F lng=-89.7124 | jq
```

- **Keys:** `CLIMBID_ENGINE_API_KEYS` (comma-separated) and/or `--api-keys-file` (one per line, `#` comments). The server refuses to start without one. Only their SHA-256 is held in memory.
- **Answers:** `match` (with `area_uuid` and `climbs`), `no_match` (references near the fix, none shows this rock) or `no_coverage` (no references near the fix). A bad fix still matches: when nothing near matches, every reference is tried. Tiers: `solid`, `dashed` (position approximate), `legend_only` (`line` is null). When it's not sure, `no_match` and `no_coverage` carry up to three `suggestions` (walls by `area_uuid`), with no lines (contract 1.1). A `match` that only just verified (every verified reference's inliers cover under twice the spread a match needs: a new angle or new light) says `new_view: true` (contract 2.1). The web answer then offers to send the photo as a reference photo with Identify's lines on it, as a suggestion with `reason=new_view` and no lines marked edited, so the guesses never overwrite other photos' lines. Nothing is sent until the climber ticks the keep-my-photo box, and the server still refuses it without `consent=true`. It counts toward the 20-waiting cap and stops on low disk like any suggestion; a crag admin's own goes in at once on their crags.
- **Sign in with Google (invite-only), for the web app:** start with `--google-client-id <web client ID>` (repeatable), `--allowed-emails FILE` (one email per line) and optionally `--db` (default `climbid.db`). The web app trades a Google ID token at `POST /web/session` for a session cookie. Emails not invited get `403 not_allowed`. Who is invited lives in the `users` table of `--db`; the file only adds emails not in it yet (see **Roles** below). The ID token is checked against Google's published keys (audience, issuer, expiry); only SHA-256 of session tokens is stored. A session ends after 90 days without use (`--session-max-idle-days`), and 90 days after sign-in however often it's used (`--session-max-age-days`). "Sign out on all devices" on the web home page ends every session of that account. Signing out also deletes what the phone keeps for that person (identify history, photos waiting for signal, the service worker's copy of `/web/me`); a waiting photo is tagged with who took it and is only ever sent as them. **Delete my data** (`DELETE /web/me`, on the home page) deletes the account's pending suggestions and their photos, its report photos, and its notes and location on reports, and ends all its sessions. Then it retires the account's row in `users` (the address is cleared, the id stays) and makes a fresh row with the same address, role and crags. Everything the old row did (lines drawn, checked or approved, photos uploaded, suggestions and reports decided, invite links made) stays and reads as a deleted account, with no address anywhere; the person can sign in again. On the server, `climbid-engine sessions --db FILE list` shows live sessions per email and `climbid-engine sessions --db FILE revoke EMAIL` ends all of one email's sessions, for a lost phone or a leaked token. Both are safe to run while the server runs. Sign-in attempts are limited per client address to a burst of 10, then 30 an hour, answering `503 busy` with `Retry-After`; behind Caddy the address is the last `X-Forwarded-For` entry (or `CF-Connecting-IP` behind Cloudflare; see **Flood limits**). IPv6 addresses share their /64's limit, since one customer gets a whole /64. Emailed links to addresses that aren't invited (the waiting list) are limited to 40 a day in all and 5 a day (burst of 3) per client network, so one person can't use up the day's links; the form answers the same either way. Google's keys are refetched for an unknown key id at most once a minute. Sessions don't open `/v1/identify`: it takes API keys only (contract 2.0.0 removed the Android app's `/v1/session`).
- **Features instead of the photo (contract 2.3):** a client may extract the photo's XFeat features itself (`crates/extract-wasm`, the same extraction the server runs) and send them in a `features` part instead of `photo`, as `XFD1` bytes (`crates/extract/src/wire.rs`, about 311 KB for 4,096 features). The server decodes and checks them (anything malformed gets `400`, more than 4,096 features' worth `413`) and only matches. Lines come back as fractions of the working image the features came from. Features carry no EXIF location and keep nothing, so `keep_photo` is ignored; the web page sends `photo_sha256` (the JPEG it would send) so a no-match answer can still offer to keep the photo, and the keep then sends the photo itself. The API takes features from any key. The web page uses them for every signed-in account (issue 161): `/web/me` says `phone_features: true`. A build without the browser module refuses features from the web page with `403`, and the page uploads photos. The page extracts with the browser build of the same code, which the release build builds into the binary (`CLIMBID_EXTRACT_WASM=target/extract-wasm/web/pkg`, after `scripts/build_extract_wasm.sh`) and serves at `/web/extract/<version>/`: gzipped once at build time (about 6 MB of 17 MB), cached for a year under a URL that changes with the module, and kept by the service worker in a cache of its own. A build without it never turns phone features on.
- **Look closer (contract 2.4):** after a photo matched nothing, the web page reads up to four zoomed-in crops of the full-resolution photo on the phone and sends their features as repeated `crop` parts, each with a `crop_rect` (`x,y,w,h`, fractions of the upright photo). The server identifies each crop against the references near the fix (no far fallback) and answers with the first that matches, its lines carried into fractions of the whole photo. Short of a match it answers `no_match`, never "not sure", since several crops give chance agreement several chances. Crops go on their own, without `photo` or `features`; a crop without its rect, a rect outside the photo, or more than four is refused with `400`.
- **Offline identify (issue 167):** `--offline-identify off|super-admins|everyone` (default `off`) says who may download a crag to identify on the phone with no signal; `everyone` means every signed-in account. `/web/me` says `offline_identify: true` to those. `GET /web/offline/crags` lists the crags with reference photos (version, reference count, size, where they are), and `GET /web/offline/crags/{uuid}` sends one crag's bundle (`crates/matcher/src/offline.rs`: the server's thresholds, each reference's GPS, wall and lines, and its features exactly as the server holds them; no photos, photo names, line notes or markers). Its `ETag` is the version, which changes whenever anything identify reads from the crag does; a phone that has it gets `304`. Downloads are limited per account (40 a day after a burst of 10; a `304` is free). Like phone features, it needs a build with the browser module.
- **Photos are not kept.** The upload stays in the request's memory and is dropped with the response. Only a request with `keep_photo=true`, on a server started with `--keep-dir DIR`, writes `DIR/<request_id>.jpg` plus a consent record `DIR/<request_id>.json`. On the web Identify page, an answer that finds no wall offers "Keep this photo to help improve ClimbID" (`keep_later_days` in the answer); if the climber ticks it and taps Keep, the page sends the same photo again to `POST /web/identify/keep` with the answer's `request_id`, and it's kept the same way (consent `keep_after_answer`). Until then the server holds only the photo's SHA-256, the account and the answer, for 24 hours, so only that account can keep that photo, once. Super admins see kept photos on `/kept` and can delete them early. Kept photos are deleted after 90 days (`--keep-days`); report photos 30 days after the report is resolved (`--report-photo-days`), and after `--keep-days` at most. The sweep runs at startup and every 6 hours. Uploads that write photos (captures, suggestions, kept and report photos) stop when the disk has under 2 GB free (`--min-free-mb`, 0 turns it off): captures and suggestions answer `507 storage_full` (the capture page keeps the photo and retries), identify answers as usual without keeping the photo, and a report goes in without its photo. A climber may have 20 suggestions waiting for review (`429 too_many_pending` after that). Logs carry the request id, status, climb count and time; no GPS, no image data.
- **Load:** `--max-inflight` (default 2) identifications run at once; more get `503 busy` with `Retry-After: 5`. Requests over 16 MB get `413`.
- **Rate limit:** each API key gets a burst of 10, then `--rate-per-hour` (default 120; 0 turns it off). Over that it also gets `503 busy`, with `Retry-After` set to the wait (the contract has no 429 yet).
- **Flood limits:** at most 4 photo uploads are read or held in memory at once across every route that takes one (identify, keep-photo, reports, suggestions, capture); a fifth waits up to 8 s, then gets `503 busy`. Writes (anything but GET, HEAD and OPTIONS) from callers without a working key or session may send at most 64 KB, with a length up front, else `401`; and each client network gets a burst of 20 such writes, then 120 an hour, then `503 busy`. The client address is the last `X-Forwarded-For` entry, or `CF-Connecting-IP` when that entry is one of Cloudflare's addresses (Cloudflare's proxy is in front). Caddy cuts off a request whose headers take over 15 s or body over 5 minutes.
- **Other flags:** `--host`/`--port` (default 127.0.0.1:8080; use `--host 0.0.0.0` to reach it from the phone on the same network), `--radius`, `--cache`.
- `GET /v1/health` answers `{"status":"ok"}` without a key.

Reference features are loaded from `--cache` (built on first start), so the first start after new photos is slow.

