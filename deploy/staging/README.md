# Staging copy

A second ClimbID, on a home box, for trying things without touching the real
data: Field Mode photos taken from home with "Pretend I'm at…", test lines,
notes, suggestions and reports. It runs main's build with `serve --staging`,
which shows a Staging badge on every page and takes uploads sent from a pretend
location (the real server refuses those).

It's reached at https://staging.climbid.app through a Cloudflare Tunnel, so the
box opens no ports. Its data is a copy of production's, made by `refresh.sh`
whenever you want a clean start.

| Step | Run from the Mac |
| --- | --- |
| Once: make a tunnel in the Cloudflare dashboard (Zero Trust > Networks > Tunnels), public hostname `staging.climbid.app` to `http://localhost:8091`, and copy its token | |
| Once: set up the box (asks for the token and your sudo password) | `GOOGLE_CLIENT_ID=... deploy/staging/setup.sh <user@box> staging.climbid.app` |
| Once: add `https://staging.climbid.app` to the Google OAuth web client's JavaScript origins | |
| Copy production's data in (again any time) | `deploy/staging/refresh.sh <droplet-ip> <user@box>` |
| Run main's latest build now (the box does it by itself within 5 minutes of each build) | `deploy/staging/update.sh <user@box>` |

Staging follows main on its own: `climbid-staging-update.timer` checks the
public `server-latest` release every 5 minutes and installs a new build, with
the same database snapshot and rollback as the Droplet's deploy. Before staging
serves a new build, the build runs once on a private port (8092) over staging's
data, and `climbid-engine identify-check` sends it up to 5 of staging's own
reference photos (one per wall) and up to 5 gold-set photos. Each reference
photo must come back as its own wall with one of its climbs; gold photos are
only reported. The photos never leave the box, and that run's API key is
thrown away afterwards. A build that fails its health check or misses a
reference photo is put back and skipped until main makes another, so it never
reaches production either. See
what it did with `sudo journalctl -u climbid-staging-update`.

Every night at about 3:30 the box also measures the build on the gold set:
photos drawn like references but held out of matching (role Test), so each is
a real "would this be recognised?" question. `climbid-staging-eval.timer`
starts the build a second time on a private port (8093) over a snapshot of
staging's data and sends it every gold photo. Reports are in
`/var/lib/climbid-staging-eval/<date>.txt` (the last 60), one line per photo
with the build's commit first. The run fails, so `systemctl --failed` shows
it, when a smaller share of the gold set matched than the night before. See
the latest with `sudo journalctl -u climbid-staging-eval -n 30`.

Production waits for it: after publishing a build, the server workflow waits
up to 12 minutes for staging's `/v1/health` to report that commit before
deploying to the Droplet (`deploy/wait-for-staging.sh`). If staging answers but
kept its old build (the new one wasn't healthy there), production isn't
deployed and the run fails. If staging doesn't answer at all, the run warns and
deploys anyway, so a home outage never holds production up. Set the repo
variable `STAGING_GATE=off` to skip the wait.

On the box: `sudo systemctl status climbid-staging`, logs with
`sudo journalctl -u climbid-staging -f`. Data is in `/srv/climbid-staging`,
settings in `/etc/climbid-staging`.

The copy holds what production's database does, people's emails and roles
included, so everyone signs in as they do on production. Keep the box and the
Mac's `~/.cache/climbid-staging` as private as the Droplet.
