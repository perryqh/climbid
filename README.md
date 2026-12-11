# ClimbID

[![Build](https://github.com/perryqh/climbid/actions/workflows/server.yml/badge.svg?branch=main)](https://github.com/perryqh/climbid/actions/workflows/server.yml)
[![License: PolyForm Noncommercial](https://img.shields.io/badge/license-PolyForm%20Noncommercial%201.0.0-blue)](LICENSE.md)

**Point your phone at a climbing wall and see its routes drawn on your photo.** ClimbID works out which wall you photographed, from GPS and image matching, and draws each climb's line on your own picture with its name and grade. When it can't be sure, it says so and offers up to three walls instead of guessing.

This repo is the whole service behind [climbid.app](https://climbid.app): the Rust server, the photo matcher and the web app climbers install on their phones.

<p align="center"><img src="docs/images/identify.png" alt="The ClimbID web app showing route lines drawn on a photo of Pedestal Buttress at Devil's Lake, next to the three steps: snap, identify, climb" width="720"></p>

## How it works

1. **Capture.** Crag admins photograph walls on site from the web app, with GPS, compass heading and the climbs in view.
2. **Draw.** On the desk (`/desk/`) they draw each climb's line on those reference photos once.
3. **Identify.** A climber uploads a photo. The server shortlists reference photos near the GPS fix (or all of them when the fix is bad, as it often is under a cliff), matches local features with [XFeat](https://github.com/verlab/accelerated_features) run in pure Rust with [tract](https://github.com/sonos/tract), and fits a homography with RANSAC.
4. **Check before answering.** A match must clear inlier, coverage and geometry checks (no mirrored or folded views, sane scale and stretch). Below that bar it abstains instead of drawing wrong lines.
5. **Project.** The verified homography carries each reference line onto the climber's photo.

Accuracy is measured, not guessed: `eval-identify` reports precision when answering against answer rate on held-out photos split by visit, plus false matches on photos of rock the index has never seen. The whole pipeline, with every threshold and why it's there, is in [docs/how-it-works.md](docs/how-it-works.md).

**Built with:** Rust (axum, tokio, SQLite through rusqlite, tract for the neural network), plain HTML, CSS and JavaScript for the installable web app, Playwright browser tests, and one $6 DigitalOcean Droplet behind Cloudflare and Caddy, deployed by GitHub Actions on every merge.

## Documentation

| Page | What's in it |
| --- | --- |
| [docs/GOALS.md](docs/GOALS.md) | What ClimbID is and isn't, and how to judge whether a feature belongs |
| [docs/how-it-works.md](docs/how-it-works.md) | How identify works, step by step, and how its accuracy is measured |
| [docs/command-line.md](docs/command-line.md) | The desk, sidecar checks, the matcher evals and the identify API, run locally |
| [docs/mcp.md](docs/mcp.md) | The operator MCP server: run and debug identify, evals, coverage, health and the review queues from an AI agent |
| [docs/web-app.md](docs/web-app.md) | Roles, crags, sign-in, invites, suggestions, reports and the database |
| [docs/operations.md](docs/operations.md) | Deploying, backups, restoring and alerts |
| [docs/annotation-format.md](docs/annotation-format.md) | The route-line sidecar format and what the check enforces |
| [docs/field-export.md](docs/field-export.md) | The reference photo inventory format |
| [docs/xfeat-on-the-phone.md](docs/xfeat-on-the-phone.md) | Spike: running feature extraction in the phone's browser (wasm), with results |
| [docs/gold-set.md](docs/gold-set.md) | The hand-drawn gold test set for line accuracy |
| [docs/faces.md](docs/faces.md) | Faces: draw the key photo once, carry its lines to other angles |
| [docs/rock-pieces.md](docs/rock-pieces.md) | Nightly rock segmentation for the desk's rock mask |
| [CONTRIBUTING.md](CONTRIBUTING.md) | Building, testing and sending a pull request |

## Layout

The server binary is called `climbid-engine`, the repo's name before 2026-12-04; its systemd units and `/srv/climbid-engine` keep that name too.

| Path | What |
| --- | --- |
| `crates/topo` | Route-line sidecar format, validation, photo facts (EXIF orientation, hash, GPS), climb lookup in a climbid-data `pack.db` |
| `crates/matcher` | Feature matching (XFeat run in pure Rust with tract), homographies with RANSAC, route-line transfer, the hold-one-out evaluation, and the `climbid-matcher` command (`eval-lines`, `identify`, `eval-identify`) |
| `crates/store` | What the server keeps, with no HTTP in it: accounts, sessions, invites, sign-in links, the waiting list, reports, suggestions, identify counters (SQLite) and captured photos |
| `crates/server` | The identify API and the web app's routes over those stores: sign-in, roles, invites, desk, capture, suggestions, reports, rate limits |
| `crates/mcp` | The operator MCP server (`climbid-engine mcp` over stdio, or `/mcp` in `serve --mcp`): identify with its trace, explained abstains, evals, coverage, health and the review queues, in process |
| `crates/cli` | The `climbid-engine` command: `check`, `desk`, `serve` (runs `crates/server`), `mcp` (runs `crates/mcp`), `annotations import/export` and `backup-db` |
| `eval/` | Labels for field photos without lines, used by `eval-identify` |
| `contracts/` | The identify API (`identify-v1.yaml`) and field export schema: this repo is their source. Plus pinned copies of climbid-data's `pack-v3.sql` and `pack-v2.sql`. Tests check against them |
| `crates/server/web` | The web app's pages (`app/`) and the desk tool's browser page (pointer input and drawing only; everything else is in Rust) |
| `docs/` | The guides listed above |

## Build and test

The toolchain is pinned in `rust-toolchain.toml`; rustup installs it on first use. CI runs these on every PR, along with the deploy-script tests, a backup restore drill, `cargo deny` and the Playwright browser tests (see [CONTRIBUTING.md](CONTRIBUTING.md)):

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
```

To try the desk on your own photos, point it at any folder of JPEGs:

```sh
cargo run --release -- desk path/to/photos
# open http://127.0.0.1:8787/
```

## Contracts

`contracts/identify-v1.yaml` and the field export schema and example are owned here; change them in the same PR as the code. `contracts/pack-v3.sql` and `pack-v2.sql` are byte-identical copies of climbid-data's `pack.db` schemas: `scripts/check_contracts.sh` compares them with climbid-data's main, and `--update` refreshes it. Tests read only local files, so CI never depends on the network for them.

## Data

The code is here; the data is not. Reference photos, drawn lines, accounts and everything climbers upload live on the server (`/srv/climbid-engine`) and its backups, never in this repo. Don't commit photos, databases, annotation exports, keys or server addresses.

## License

Copyright 2026 Perry Hertler. ClimbID is source available under the [PolyForm Noncommercial License 1.0.0](LICENSE.md): you may read, run, change and share it for any noncommercial purpose. Commercial use needs a separate licence; ask. It is not "open source" in the OSI sense.

Third-party parts keep their own licences: the XFeat model in `crates/extract/models/` is Apache-2.0 (`LICENSE-xfeat` beside it), and Rust dependencies are checked by `cargo deny` against `deny.toml`.

Contributions are welcome, but pull requests can only be merged after you agree that Perry may license your change under these terms or others.
