# climbid

Source available under the [PolyForm Noncommercial License 1.0.0](LICENSE.md) (see [License](#license)). The repo was named climbid-engine until 2026-12-04; the server binary, systemd units, Linux user and `/srv/climbid-engine` paths keep the climbid-engine name. ClimbID: photo-based wall and climb identification, and the web app at https://climbid.app that climbers use it through.

A climber photographs a wall or boulder. The web app (installable on a phone's home screen) uploads the photo with its GPS fix, and climbid-engine sends back the climbs on it: names plus a line for each route. Crag admins add reference photos from the same app at `/capture` and draw lines at `/desk/`.

What ClimbID is and isn't, and how to judge whether a feature belongs: [`docs/GOALS.md`](docs/GOALS.md).

## What lives here

- **The web app**: landing page, sign-in, identify, capture and the desk, served by the same binary (`crates/server/web`).
- **Reference photos** captured on the web capture page, with their GPS, heading, shot type and climb tags.
- **Desk annotation tool** for drawing each climb's line on reference photos.
- **Index build:** global descriptors and local features for every reference photo.
- **Matcher:** GPS prior, global shortlist, geometric verification, then projecting route lines onto the climber's photo.
- **Identify API** (for scripts and evals; climbers use the web app): photo in, ranked walls and climbs with their lines out. Abstains with a top-3 list when it can't verify a wall.
- **Accuracy eval:** held-out test photos split by visit; precision when answering versus answer rate.

## What doesn't

- Public climb data: OpenBeta areas and climbs in a `pack.db` (climbid-data, open source).
- The old Android app (climbid, open source), retired in favour of the web app.

## Layout

| Path | What |
| --- | --- |
| `crates/topo` | Route-line sidecar format, validation, photo facts (EXIF orientation, hash, GPS), climb lookup in a climbid-data `pack.db` |
| `crates/matcher` | Feature matching (XFeat run in pure Rust with tract), homographies with RANSAC, route-line transfer, the hold-one-out evaluation, and the `climbid-matcher` command (`eval-lines`, `identify`, `eval-identify`) |
| `crates/server` | The identify API and the web app's routes: sign-in, roles, invites, desk, capture, suggestions, reports, rate limits |
| `crates/cli` | The `climbid-engine` command: `check`, `desk`, `serve` (runs `crates/server`), `annotations import/export` and `backup-db` |
| `eval/` | Labels for field photos without lines, used by `eval-identify` |
| `contracts/` | The identify API (`identify-v1.yaml`) and field export schema: this repo is their source. Plus pinned copies of climbid-data's `pack-v3.sql` and `pack-v2.sql`. Tests check against them |
| `crates/server/web` | The web app's pages (`app/`) and the desk tool's browser page (pointer input and drawing only; everything else is in Rust) |
| `docs/annotation-format.md` | The sidecar format and what the check enforces |

## Checks

The toolchain is pinned in `rust-toolchain.toml`; rustup installs it on first use. CI runs the same three checks on every PR:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
```

## Drawing route lines

On the Mac, with the field photos and a climbid-data pack:

```sh
cargo run --release -- desk ~/Software/climbid-project/field/2026-12-02 \
  --annotations climbid.db --pack path/to/pack.db
# open http://127.0.0.1:8787/
```

Pick a photo on the left and a climb on the right, then click up the route from its start. Climbs Edit Mode tagged on the photo are listed first, left to right. Press Keys in the tool for the shortcuts. Save writes the photo's sidecar into `annotations.db` (a SQLite file, created if missing) only when it passes the check.

Without `--pack` the tool still works, but the climb list is limited to the photo's Edit Mode tags and climb IDs aren't checked against OpenBeta.

The photo folder can be any folder of JPEGs, or one laid out like a field export (the server's photos and web captures are): its `inventory.json` supplies each photo's wall and climb tags, GPS fix, heading and shot type (format: [`docs/field-export.md`](docs/field-export.md)). A pack whose `schema_version` isn't one `crates/topo/src/pack.rs` supports is refused.

## Contracts

`contracts/identify-v1.yaml` and the field export schema and example are owned here; change them in the same PR as the code. `contracts/pack-v3.sql` and `pack-v2.sql` are byte-identical copies of climbid-data's `pack.db` schemas: `scripts/check_contracts.sh` compares them with climbid-data's main, and `--update` refreshes it. Tests read only local files, so CI never depends on the network for them.

## Getting the annotations

Annotations aren't kept in this repo. The server's `climbid.db` is the master copy (see **The database** below); `deploy/pull.sh` copies a snapshot of it here, and every command below reads it with `--annotations` (default `climbid.db`, which git ignores). The copy also holds people's email addresses, so keep it private. `cargo run -- annotations export climbid.db <folder>` writes it out as plain JSON sidecars to read or diff.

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

Add `--gold` to score only the gold test set: reference photos' lines projected onto held-out test photos, against the lines a person drew there. See [docs/gold-set.md](docs/gold-set.md).

XFeat ("Accelerated Features for Lightweight Image Matching", CVPR 2024, https://github.com/verlab/accelerated_features) is Apache-2.0; its licence is in `crates/matcher/models/LICENSE-xfeat`. `crates/matcher/models/xfeat.onnx` (2.6 MB) is built by `scripts/export_xfeat.py`, and `scripts/xfeat_reference.py` with `examples/xfeat_parity.rs` checks the Rust output against the Python original.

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
- **Photos are not kept.** The upload stays in the request's memory and is dropped with the response. Only a request with `keep_photo=true`, on a server started with `--keep-dir DIR`, writes `DIR/<request_id>.jpg` plus a consent record `DIR/<request_id>.json`. On the web Identify page, an answer that finds no wall offers "Keep this photo to help improve ClimbID" (`keep_later_days` in the answer); if the climber ticks it and taps Keep, the page sends the same photo again to `POST /web/identify/keep` with the answer's `request_id`, and it's kept the same way (consent `keep_after_answer`). Until then the server holds only the photo's SHA-256, the account and the answer, for 24 hours, so only that account can keep that photo, once. Super admins see kept photos on `/kept` and can delete them early. Kept photos are deleted after 90 days (`--keep-days`); report photos 30 days after the report is resolved (`--report-photo-days`), and after `--keep-days` at most. The sweep runs at startup and every 6 hours. Uploads that write photos (captures, suggestions, kept and report photos) stop when the disk has under 2 GB free (`--min-free-mb`, 0 turns it off): captures and suggestions answer `507 storage_full` (the capture page keeps the photo and retries), identify answers as usual without keeping the photo, and a report goes in without its photo. A climber may have 20 suggestions waiting for review (`429 too_many_pending` after that). Logs carry the request id, status, climb count and time; no GPS, no image data.
- **Load:** `--max-inflight` (default 2) identifications run at once; more get `503 busy` with `Retry-After: 5`. Requests over 16 MB get `413`.
- **Rate limit:** each API key gets a burst of 10, then `--rate-per-hour` (default 120; 0 turns it off). Over that it also gets `503 busy`, with `Retry-After` set to the wait (the contract has no 429 yet).
- **Flood limits:** at most 4 photo uploads are read or held in memory at once across every route that takes one (identify, keep-photo, reports, suggestions, capture); a fifth waits up to 8 s, then gets `503 busy`. Writes (anything but GET, HEAD and OPTIONS) from callers without a working key or session may send at most 64 KB, with a length up front, else `401`; and each client network gets a burst of 20 such writes, then 120 an hour, then `503 busy`. The client address is the last `X-Forwarded-For` entry, or `CF-Connecting-IP` when that entry is one of Cloudflare's addresses (Cloudflare's proxy is in front). Caddy cuts off a request whose headers take over 15 s or body over 5 minutes.
- **Other flags:** `--host`/`--port` (default 127.0.0.1:8080; use `--host 0.0.0.0` to reach it from the phone on the same network), `--radius`, `--cache`.
- `GET /v1/health` answers `{"status":"ok"}` without a key.

Reference features are loaded from `--cache` (built on first start), so the first start after new photos is slow.

## Deploying

The server runs on one $6 DigitalOcean Droplet (1 vCPU, 1 GB, Ubuntu 24.04): about 5 s and 150 MB per photo, one at a time. Caddy terminates HTTPS with a Let's Encrypt certificate and proxies to the server on localhost. The `server` GitHub workflow builds every push and, on main, publishes the Linux binary as the `server-latest` release once every `ci.yml` job has passed (format, clippy, tests, deploy-script tests, the restore drill, contracts, browser tests, dependency audit); nothing is built on the Droplet. CI and builds run on GitHub-hosted runners only: this repo is public, so no job may use a self-hosted runner.

**Merging to main deploys.** After publishing, the workflow pipes a bundle (binary, service, Caddyfile, backup timer) over SSH to the Droplet, where `deploy/remote-update.sh` installs it, stops the server, snapshots every database (`backup-db`, into `/var/lib/climbid-engine-deploy/prev/databases`), starts the new version and checks health. If the new version isn't healthy it puts the previous binary, config and database snapshots back (so a migration the old version can't read is undone) and the workflow fails. Caddy sends `Strict-Transport-Security` (one year) on every site. The deploy key can run only that one command. The binary carries the commit and build time it was built from: `GET /v1/health` answers `{"status":"ok","commit":"<first 12 of the commit>"}` (`dev` for a local build), the deploy waits until that shows the new commit, and the super admin health page shows it with the build time.

**The Droplet holds the master copy** of reference photos and annotations in `/srv/climbid-engine`. Deploys ship code and config only and never copy or delete data. DigitalOcean daily backups cover the whole Droplet (7 days), and a nightly timer keeps 14 days of the small data in `/srv/climbid-engine/backups`: a consistent copy of every database (annotations, accounts, reports, suggestions; taken with `climbid-engine backup-db`, safe while the server writes) and the photo inventories. Once off-site storage is set up, each night's copy also goes off the Droplet, encrypted, and every photo goes weekly (see **Backups and alerts**).

From the Mac, with `doctl` and `gh` signed in:

```sh
deploy/create-droplet.sh                       # once: makes the "climbid" project and Droplet, prints its IP
# Cloudflare: A record api.climbid.app -> that IP, DNS only (grey cloud)
deploy/deploy.sh <ip> api.climbid.app          # first install, or a manual update
deploy/seed.sh <ip> ~/Software/climbid-project/field/2026-12-02 <annotations-folder>   # new Droplet only
deploy/setup-deploy-key.sh <ip> api.climbid.app  # once: turns on deploy-on-merge
deploy/setup-mail.sh <ip>                      # once: turns on "Email me a sign-in link" (Resend key)
deploy/pull.sh <ip> ~/Software/climbid-project/field/server ~/Software/climbid-project/climbid.db   # copy the master data back here
deploy/setup-offsite.sh <ip>                   # once: encrypted off-site backups (bucket first, see below)
deploy/setup-alerts.sh <ip> <email>            # once: hourly checks on the Droplet email you (after setup-mail.sh)
deploy/setup-uptime.sh <email>                 # once: DigitalOcean checks the site from outside
deploy/setup-firewall.sh <ip>                  # once, after Cloudflare proxies the domains: only Cloudflare reaches 80/443
```

`seed.sh` refuses when the Droplet already has photos (pass `--force` to add and update; it never deletes). On first install `deploy.sh` makes an API key for `/v1/identify` in `/etc/climbid-engine/api-keys` and prints it once. Add keys there (one per line) and restart to rotate. Opted-in photos land in `/srv/climbid-engine/kept/`. Logs: `ssh root@<ip> journalctl -u climbid-engine`.

### Backups and alerts

**Off-site backups.** `deploy/offsite.sh` runs after the nightly backup. It encrypts that night's `data-YYYYMMDD.tar.gz` with [age](https://age-encryption.org) and uploads it as `data/data-YYYYMMDD.tar.gz.age`; on Sundays it also uploads every reference photo and capture as `photos/photos-YYYYMMDD.tar.age`. It works with any S3-compatible bucket (Backblaze B2, DigitalOcean Spaces) through rclone. Only the public half of the key is on the Droplet: the private key is `~/.config/climbid/offsite-backup-key.txt` on the Mac, made by `setup-offsite.sh`, and a copy belongs in a password manager. The script never deletes, so the Droplet's key can be write-only; the bucket's own lifecycle rule ages files out. A failed upload fails the backup unit, which the hourly check reports.

To set up, make the bucket and key first:
- **Backblaze B2:** a private bucket with lifecycle "Keep only the last version" plus a rule hiding files after 90 days; an application key for that bucket only, with read and write but no delete (`listBuckets`, `listFiles`, `readFiles`, `writeFiles`). The endpoint is on the bucket page (`https://s3.<region>.backblazeb2.com`).
- **DigitalOcean Spaces:** a Space in another region than the Droplet, a limited access key for that Space with read/write, and a lifecycle rule expiring objects after 90 days.

Then run `deploy/setup-offsite.sh <ip>`. It sends a first backup, photos included.

**Restoring.** `deploy/restore.sh [-i <age-key>] <empty-folder> <backup>...` takes nightly and weekly files, encrypted or not, and lays them out as the server expects (`<folder>/*.db`, `photos/`, `captures/`), checking each database opens. It refuses a folder that already holds databases. To restore the Droplet: stop `climbid-engine`, move its `*.db` aside, restore into `/srv/climbid-engine`, `chown -R climbid-engine: /srv/climbid-engine`, and start it. CI runs `deploy/test_restore.sh`, a drill with the real binary: it backs up a running server, encrypts and "uploads" the copy, restores it into an empty folder, and checks a server started there has the same annotations and people.

**Alerts.** `deploy/alerts.sh` runs hourly on the Droplet and emails (through Resend, from `alerts@climbid.app`) when the server is down or failing its health check, restarted (a crash or the memory cap), the disk is 80% full, the server uses 80% of its `MemoryMax` or the Droplet has under 10% memory free, or the nightly backup failed or is over 2 days old. Each problem is emailed at most once a day; a restart every time. `deploy/setup-uptime.sh` adds a DigitalOcean Uptime check of `https://climbid.app/v1/health` from three regions, for when the whole Droplet is down, plus slow-response and certificate-expiry alerts.

## Web app

With `--web-origin https://climbid.app` (plus Google sign-in) the same server also serves a small web app: the public landing page at `/`, the sign-in page at `/app`, and web identify at `/identify`. It is plain HTML, CSS and JavaScript in `crates/server/web/app/` (the landing page is `landing.html`), embedded in the binary. The landing page is public, so it says nothing about how identify works; a test checks it for engine terms. The browser keeps its session in an `HttpOnly`, `SameSite=Strict` cookie, and every request that changes something must carry an `Origin` from `--web-origin`. `--editors` lists the invited emails to add as crag admins.

**Roles.** Each invited person has one role, checked on the server on every request:

| Role | May |
| --- | --- |
| `regular` | Identify climbs (web and app). |
| `crag_admin` | Also add reference photos (`/capture`), draw lines (`/desk/`) and approve suggested lines, in their crags only. |
| `super_admin` | Also invite and remove people and give anyone any role, at `/admin` ("People" on the home page). |

The `users` table is the master list. `--allowed-emails` and `--editors` only add people who aren't in it yet (as regular and crag admin), so a role changed or a person removed at `/admin` stays that way across restarts and deploys. While nobody is a super admin, the `--editors` emails become super admins: that is how the first one is made. The server refuses any change that would leave no super admin. A role change counts on the person's next request; removing someone ends their sessions at once. On the server, `climbid-engine users --db FILE list | set EMAIL ROLE | crags EMAIL [AREA...] | remove EMAIL` does the same, safe while the server runs.

**Crags.** A super admin gives each crag admin their crags on the People page: OpenBeta areas from the pack (a whole crag like East Bluff, or one wall), or "All crags" (`*`). A crag admin sees and changes only the reference photos whose area is one of theirs or below it: on the desk (lines, name, wall, delete and restore), at capture (the photo's wall must be one of theirs), in suggestions (they see, approve and reject only those for their walls; their own lines elsewhere wait for review like anyone's), and in reports (they see, resolve and open the photo of only those whose wall, climbs or location fall in their crags). Crag admins from before crags existed keep all crags; new ones start with none. Super admins are never limited. Areas are kept in `user_areas` in the accounts database.

Each photo's area is, in order: the one set on the desk (`photo_areas` in the annotations database), the area it was tagged with when taken, the area of its first tagged climb the pack knows, of its first drawn climb, or the formation nearest where it was taken (within 400 m). The desk shows which, and its Wall box changes it; the sidecar's `area_uuid` follows. A photo with no area is for super admins only.

**Invite links.** Instead of typing each friend's email, a super admin makes a link on the People page (who it's for, regular or crag admin, 1/7/30 days or no end, 1 to unlimited uses) and shares it. Whoever opens `https://climbid.app/join#<code>` and signs in with Google is added with the link's role and lands signed in. The code is in the URL fragment, so it never reaches server logs; it is sent only with the sign-in (`invite` in `POST /web/session`), and only its SHA-256 is stored, so the link is shown once. A link never gives super admin. Someone already invited keeps their role and doesn't use up the link; someone removed can't come back through one. The People page lists each link with its uses, who joined and whether it still works, and a link can be turned off (people who joined stay). Tables: `invites` and `invite_uses` in `--accounts-db`.

**Sign in by email link.** With `--mail-api-key-file FILE` (a [Resend](https://resend.com) API key; mail comes from `--mail-from`, default `ClimbID <signin@climbid.app>`), the sign-in and invite pages also offer "Email me a sign-in link", for people without a Google account. No passwords. `POST /web/email-link {"email", "invite"?}` emails a link to an invited address, or to a new one when `invite` is the code of a working invite link; it answers `202` either way, so it can't be used to learn who is invited. The link opens `/signin#<token>`; opening the page spends nothing (mail scanners prefetch links), and its script trades the token at `POST /web/session/email` for the usual session cookie. Tokens are 32 random bytes kept as SHA-256, work once, last 15 minutes, and an address gets at most 3 per 15 minutes. Removed people get no link, and an invite is used up only when the emailed link is opened. Table: `email_links` in `--db`. Turn it on on the Droplet with `deploy/setup-mail.sh <ip>` after the domain is verified at Resend.

**Daily digest.** With a mail key, each crag admin and super admin gets one email a day at `--digest-hour` (UTC, default 14) about suggested lines and reports filed in their crags since their last digest, with how many are waiting in all and a button to `/reports`. A day with nothing new sends nothing, so it stays within Resend's free allowance. Each email's "Stop these emails" link opens a page with a button (mail scanners that open links don't opt anyone out), and the box at the top of `/reports` turns it off and on (`GET`/`PUT /web/digest`). A failed send is not retried that day; its news goes in the next digest. `--no-digest` turns it off for everyone. Table: `digest_prefs` in `--accounts-db`.

**Licence for contributed lines.** Lines a climber draws or changes and sends from `/suggest/` (anyone, crag admins too) come with a licence they tick beside the keep-my-photo box: ClimbID may use, change and share those lines, free and forever, in paid features and in open data such as OpenBeta; the photo stays inside ClimbID and the climber keeps their own rights. The page sends `licence=lines-v1` (`LICENCE_VERSION` in `crates/server/src/suggest.rs`, with the exact text in `LICENCE_TEXT`); without it the server answers `400` and keeps nothing. A new view with only Identify's lines (nothing edited) needs no grant. Each grant (photo, email, version, time) is kept in `licence_grants` in the suggestions database. A rejected photo's grant goes with it; **Delete my data** drops grants for waiting photos and takes the address off the rest, since those lines are in use. Changing the wording means a new version: a grant is to the text of its version.

**Suggestion decisions.** Approving a suggestion claims it first, so a second approve, or a reject, that arrives while its lines are applied gets `409` instead of racing it. If applying fails, or the request goes away part way, it goes back to waiting; a claim left by a restart is waiting again on the next start.

**Waiting list and crag admin requests.** Someone who signs in without an invite (Google, or an emailed link, which for an address not invited confirms it instead of signing in) goes on a waiting list and is told so: `403` with `"waitlisted": true` and a waiting-list token good for an hour. With that token (or as a signed-in regular user) they can ask to be a crag admin at `/help-out`, picking the crags they know and adding a note. Super admins see the list on the People page: Make crag admin (scoped to the crags asked for), Invite (regular), or Dismiss; a welcome email goes out when the server can send email. Kept: email, Google display name, how and when they tried and how often, and the request. Removed people never join the list. Addresses not invited get at most 40 emailed links a day between them. Table: `waitlist` in `--db`.

**The desk at `/desk/`** (crag admins and super admins) is the same desk tool, editing the server's master copy. Each save keeps the previous sidecar in the annotations database's history and swaps that photo's reference into the live index (waiting for the identify slot, so memory never doubles), so identify uses the new lines within seconds. A photo can be given a display name for the desk list (its id, file and sidecar don't change). Deleting a photo takes it off the desk and out of the live index at once; its sidecar moves into a trash record with who deleted it and when, the photo file stays put, and **Deleted photos** at the bottom of the photo list restores it, lines and all. Writes need our `Origin`. Each save carries the version it was made from (`If-Match`, or `If-None-Match: *` for a photo with no lines yet; `GET .../annotation` gives the version and an `ETag`), and a save made from an older copy (another admin saved, or a line was redrawn from another photo meanwhile) is refused with `409` and the page offers to reload; a save with no version saves as before. **Earlier versions** in the side panel lists the photo's newest 30 replaced versions (`GET /desk/api/photos/{id}/history`); picking one puts its lines and rock mask back as an unsaved edit, and Save restores it like any other save (checked, kept in history, redrawn on matching photos). The climb list uses `/srv/climbid-engine/pack.db` if it's there (`scp pack.db root@<ip>:/srv/climbid-engine/`); without it, the list falls back to the Edit Mode tags. The `/web/*` routes are not part of the identify API contract.

**The database.** The server keeps everything it writes in one SQLite file, `--db` (`/srv/climbid-engine/climbid.db`): people, sessions and invites, annotations, suggestions, reports and metrics. Each person is one row in `users` (`crates/topo/src/db.rs`) with an integer id, and every other table that names a person holds that id as an enforced foreign key (`PRAGMA foreign_keys` is on for every connection), never an email address. In the code a signed-in person is a `Who` carrying their `UserId`, and whatever they do is recorded by that id; a record that names someone holds a `Person` (the id, and the address to show, which is gone once the row is retired). Addresses are joined in when rows are read and sent out, and ids never leave the server, so the API and the pages are unchanged. SQLite refuses a write naming an id that isn't in `users`.

Before 2026-12 these were separate files (`accounts.db`, `annotations.db`, `suggestions.db`, `reports.db`, `metrics.db`) that stored addresses. `serve --merge-from DIR` (set in the unit) builds `--db` from those files once, when `--db` doesn't exist yet: it only reads them, builds the new file beside its final name, checks every row count and link, and renames it into place, so a failed merge leaves nothing behind. Addresses the old files named that aren't in `users` become one shared retired row. `climbid-engine db merge --from DIR --to FILE` does the same by hand. The old files stay where they are and are never written again. If they do change after the merge (a rolled-back deploy lets the old version write them), the server refuses to start rather than run on stale data, and says to move `climbid.db` aside so the merge runs again. The deploy's rollback removes a database the failed version created, for the same reason.

Annotations (`crates/topo/src/store.rs`): table `sidecars` (the `topo@1` JSON as saved), `sidecar_history` (each version a save replaced), `photo_names`, `photo_areas`, `trash`, `line_origins` (where each photo's line for a climb came from, and how it was made: `method`), `line_checks` (lines confirmed standing at the crag, with the line's shape when checked), `climb_aliases` (a `local:` climb and the OpenBeta id it later got; lines on that climb's crag move over and later saves are mapped), `photo_notes` and `photo_voice` (a note and a voice clip per photo from the capture page or the desk), and `photo_uploaders` (the signed-in account that uploaded each capture, or whose suggestion became the photo; first upload wins, shown only on that crag's desk, cleared by **Delete my data**; photos from before 2026-12-09 and field imports have none). `annotations export` leaves the last three out. A save and its history entry, a delete, and a restore are each one transaction. On its first start with no annotations in the database the server imports the older folder layout given by `--import-annotations` (`<id>.json`, `.history/`, `.desk/`) once and leaves that folder as it was. `climbid-engine annotations import <folder> <db>` and `annotations export <db> <folder>` do the same by hand, and `check`, `eval-lines` and `identify` read either a database or a folder.

To turn it on: `WEB_DOMAINS=climbid.app,getclimbid.com EDITORS=you@example.com deploy/deploy.sh <ip> api.climbid.app` (the first hostname serves the app, the rest redirect to it).

## Data

The code is here; the data is not. Reference photos, drawn lines, accounts and everything climbers upload live on the server (`/srv/climbid-engine`) and its backups, never in this repo. Don't commit photos, databases, annotation exports, keys or server addresses.

## License

Copyright 2026 Perry Hertler. ClimbID is source available under the [PolyForm Noncommercial License 1.0.0](LICENSE.md): you may read, run, change and share it for any noncommercial purpose. Commercial use needs a separate licence; ask. It is not "open source" in the OSI sense.

Third-party parts keep their own licences: the XFeat model in `crates/matcher/models/` is Apache-2.0 (`LICENSE-xfeat` beside it), and Rust dependencies are checked by `cargo deny` against `deny.toml`.

Contributions are welcome, but pull requests can only be merged after you agree that Perry may license your change under these terms or others.
