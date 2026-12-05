# Home build runner

CI, the server build and the deploy run on a box at home (wilson,
192.168.30.10) instead of GitHub-hosted machines, because this repo is
private and its free Actions minutes ran out. Every job in `ci.yml` and
`server.yml` asks for the label `climbid-home`.

## Set it up or update it

From a computer that can SSH to the box, in a clone of this repo, with `gh`
signed in:

```sh
deploy/runner/setup-runner.sh --check perry@192.168.30.10   # changes nothing
deploy/runner/setup-runner.sh perry@192.168.30.10           # installs; asks for your sudo password there
```

The check needs: Linux on x86_64 with glibc, apt and systemd, about 8 GB of memory with 4 GB
free right now, 40 GB of free disk, and a connection to GitHub.

`deploy/runner/remote-setup.sh` lists exactly what gets installed. In short:
build tools, age, caddy (its service disabled), Node.js 22, Chromium's system
libraries, rootless podman, a locked `climbid-ci` user that owns rustup,
cargo-deny and the runner, and the runner itself as a systemd service. Run the same command again
after the pinned Rust, cargo-deny or Playwright version changes; it needs no new
token once registered. `--uninstall` removes the runner and its user.

The registration token comes from `gh` on your computer and travels over SSH
stdin. Don't paste it anywhere else.

## Switch back to GitHub-hosted runners

```sh
gh variable set CI_RUNNER --body github -R perryqh/climbid   # GitHub-hosted (uses paid minutes)
gh variable delete CI_RUNNER -R perryqh/climbid              # back to the home runner
```

The next run picks it up. On GitHub-hosted runners the jobs install age, caddy
and Chromium's libraries with sudo, use rust-cache, and pass the server binary
through an Actions artifact, as before.

## How jobs differ at home

- Tests run natively, but the shipped binary is built in the official
  `rust:<pinned>-bookworm` image (Debian 12, glibc 2.36) with rootless podman
  (`deploy/runner/build-in-container.sh`), because wilson's own glibc (2.43)
  is newer than the Droplet's 2.39 and a binary built there wouldn't start on
  the Droplet. Every build, at home or on GitHub, then runs
  `deploy/runner/check-glibc.sh`, which fails if the binary needs a glibc
  newer than 2.39.

- One runner, so jobs queue and run one at a time. 8 GB fits one Rust link or
  one browser run, not both.
- `CARGO_TARGET_DIR` is `~climbid-ci/cargo-target` and stays between jobs, so
  builds are incremental and there's no cache to download. A weekly timer
  empties it once it passes 40 GB. Workflow steps use
  `${CARGO_TARGET_DIR:-target}` for paths into it.
- The build job hands the binary to the publish job through
  `~climbid-ci/climbid-builds/<run id>` (`deploy/runner/stash.sh`), not an
  Actions artifact, since artifact storage on a private repo is billed.
- The deploy key and the Droplet's host key are written to the job's temp
  folder and deleted when the job ends.

## Safety

- The runner is registered to this repo only. Never add it to a public repo:
  anyone could run code on it through a pull request.
- Jobs skip pull requests from forks. Pull-request jobs get no secrets; only
  the publish job on main gets the deploy key.
- Jobs run as `climbid-ci`: no password, no sudo, not in the docker group
  (its containers are rootless podman), niced so
  anything else on the box (TeslaMate) stays responsive. It needs only outbound
  HTTPS.
- The runner keeps state between jobs, so a malicious crate in a Dependabot
  update could tamper with later jobs on the box. Read Dependabot diffs before
  merging, as you would anyway.

## When something's wrong

- Jobs stuck on "Waiting for a runner": the box is off or the service stopped.
  `ssh perry@192.168.30.10 systemctl status 'actions.runner.*'`, or see the repo's Settings
  > Actions > Runners.
- Logs: `ssh perry@192.168.30.10 journalctl -u 'actions.runner.*' -e`.
- Out of disk: `sudo -u climbid-ci rm -rf ~climbid-ci/cargo-target/*`.
