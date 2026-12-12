# Operations: deploying, backups and alerts


The server runs on one $6 DigitalOcean Droplet (1 vCPU, 1 GB, Ubuntu 24.04): about 5 s and 150 MB per photo, one at a time. Caddy terminates HTTPS with a Let's Encrypt certificate and proxies to the server on localhost. The `server` GitHub workflow builds every push and, on main, publishes the Linux binary as the `server-latest` release once every `ci.yml` job has passed (format, clippy, tests, deploy-script tests, the restore drill, contracts, browser tests, dependency audit); nothing is built on the Droplet. CI and builds run on GitHub-hosted runners only: this repo is public, so no job may use a self-hosted runner.

**Merging to main deploys.** After publishing, the workflow pipes a bundle (binary, service, Caddyfile, backup timer) over SSH to the Droplet, where `deploy/remote-update.sh` installs it, stops the server, snapshots every database (`backup-db`, into `/var/lib/climbid-engine-deploy/prev/databases`), starts the new version and checks health. If the new version isn't healthy it puts the previous binary, config and database snapshots back (so a migration the old version can't read is undone) and the workflow fails. Caddy sends `Strict-Transport-Security` (one year) on every site. The deploy key can run only that one command. The binary carries the commit and build time it was built from: `GET /v1/health` answers `{"status":"ok","commit":"<first 12 of the commit>"}` (`dev` for a local build), the deploy waits until that shows the new commit, and the super admin health page shows it with the build time.

**The Droplet holds the master copy** of reference photos and annotations in `/srv/climbid-engine`. Deploys ship code and config only and never copy or delete data. DigitalOcean daily backups cover the whole Droplet (7 days), and a nightly timer keeps 14 days of the small data in `/srv/climbid-engine/backups`: a consistent copy of every database (annotations, accounts, reports, suggestions; taken with `climbid-engine backup-db`, safe while the server writes) and the photo inventories. Once off-site storage is set up, each night's copy also goes off the Droplet, encrypted, and every photo goes weekly (see [Backups and alerts](#backups-and-alerts)).

From the Mac, with `doctl` and `gh` signed in:

```sh
deploy/create-droplet.sh                       # once: makes the "climbid" project and Droplet, prints its IP
# Cloudflare: A record api.climbid.app -> that IP, Proxied (orange cloud)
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

## Backups and alerts

**Off-site backups.** `deploy/offsite.sh` runs after the nightly backup. It encrypts that night's `data-YYYYMMDD.tar.gz` with [age](https://age-encryption.org) and uploads it as `data/data-YYYYMMDD.tar.gz.age`; on Sundays it also uploads every reference photo and capture as `photos/photos-YYYYMMDD.tar.age`. It works with any S3-compatible bucket (Backblaze B2, DigitalOcean Spaces) through rclone. Only the public half of the key is on the Droplet: the private key is `~/.config/climbid/offsite-backup-key.txt` on the Mac, made by `setup-offsite.sh`, and a copy belongs in a password manager. The script never deletes, so the Droplet's key can be write-only; the bucket's own lifecycle rule ages files out. A failed upload fails the backup unit, which the hourly check reports.

To set up, make the bucket and key first:
- **Backblaze B2:** a private bucket with lifecycle "Keep only the last version" plus a rule hiding files after 90 days; an application key for that bucket only, with read and write but no delete (`listBuckets`, `listFiles`, `readFiles`, `writeFiles`). The endpoint is on the bucket page (`https://s3.<region>.backblazeb2.com`).
- **AWS S3 (what production uses):** a bucket with Block Public Access on, versioning on, and a lifecycle rule expiring objects after 90 days (noncurrent versions after 30, incomplete multipart uploads after 7). The Droplet's IAM user has an access key and only this inline policy: `s3:PutObject`, `s3:PutObjectAcl`, `s3:GetObject`, `s3:GetObjectVersion`, `s3:AbortMultipartUpload`, `s3:ListMultipartUploadParts` on `arn:aws:s3:::<bucket>/*`, and `s3:ListBucket`, `s3:ListBucketMultipartUploads` on `arn:aws:s3:::<bucket>`. No delete. rclone reads back and lists after each upload; without the read and list permissions the upload succeeds but the job fails with 403. The endpoint is `https://s3.<region>.amazonaws.com`.
- **DigitalOcean Spaces:** a Space in another region than the Droplet, a limited access key for that Space with read/write, and a lifecycle rule expiring objects after 90 days.

Then run `deploy/setup-offsite.sh <ip>`. It sends a first backup, photos included.

**Restoring.** `deploy/restore.sh [-i <age-key>] <empty-folder> <backup>...` takes nightly and weekly files, encrypted or not, and lays them out as the server expects (`<folder>/*.db`, `photos/`, `captures/`), checking each database opens. It refuses a folder that already holds databases. To restore the Droplet: stop `climbid-engine`, move its `*.db` aside, restore into `/srv/climbid-engine`, `chown -R climbid-engine: /srv/climbid-engine`, and start it. CI runs `deploy/test_restore.sh`, a drill with the real binary: it backs up a running server, encrypts and "uploads" the copy, restores it into an empty folder, and checks a server started there has the same annotations and people.

**Alerts.** `deploy/alerts.sh` runs hourly on the Droplet and emails (through Resend, from `alerts@climbid.app`) when the server is down or failing its health check, restarted (a crash or the memory cap), the disk is 80% full, the server uses 80% of its `MemoryMax` or the Droplet has under 10% memory free, or the nightly backup failed or is over 2 days old. Each problem is emailed at most once a day; a restart every time. `deploy/setup-uptime.sh` adds a DigitalOcean Uptime check of `https://climbid.app/v1/health` from three regions, for when the whole Droplet is down, plus slow-response and certificate-expiry alerts.


## Starting the reference photos again

`deploy/archive-references.sh <ip> [name]` moves every reference photo and everything about one into an archive on the server, and leaves the server with none, for starting a crag's photos and lines again from nothing. What moves: the photos (field imports and captures, test shots included), their lines and line history, names, areas, trash, line origins and checks, notes and voice clips, rock pieces, uploaders, faces, suggestions with their photos, licence grants, and reports with their photos. What stays: people, roles, crag admins, invites, sign-in sessions, the waiting list, metrics, climb aliases, the climb data pack, and the photos climbers kept from Identify. Identify finds nothing until new references are taken, and phones keep a downloaded crag until they next check it.

It asks you to type the archive's name (today's date unless given), stops the server for a few seconds, runs `climbid-engine references archive` into `/srv/climbid-engine/archive/<name>` (the moved folders, a full copy of the database and `archive.json` saying what moved from where), and starts the server again. On production it also moves the files from before the one database (`annotations/` and the five separate `.db` files) into `<name>/legacy`, so nothing can bring the old lines back. Then it copies the archive to `~/climbid-archives/<name>` on the machine you ran it from, because the nightly backups don't include it and off-site copies expire after 90 days. The copy holds the whole database, emails included: keep it private.

`deploy/archive-references.sh --restore <ip> <name>` puts an archive back, into a server with no reference photos of its own (archive the new ones first). `--staging <user@box>` does either on the staging box. CI runs `deploy/test_archive_references.sh` with the real binary.
