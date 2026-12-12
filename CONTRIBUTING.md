# Contributing to ClimbID

Thanks for looking. Bug reports, ideas and pull requests are all welcome. ClimbID is small and run by one person, so a short issue before a big change saves both of us time.

## Before you start

- Read [docs/GOALS.md](docs/GOALS.md). A feature that doesn't serve a goal there, or lands on the non-goals list, needs a yes from Perry before it's built.
- [AGENTS.md](AGENTS.md) has the repo's rules, for people and coding agents alike: what belongs here, the contracts with climbid-data, and what never gets committed.
- No data in pull requests: no photos, databases, annotation exports, keys or server addresses. Use example values in docs (`203.0.113.10`, `you@example.com`).

## Building and testing

The Rust toolchain is pinned in `rust-toolchain.toml`; rustup installs it on first use.

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
```

Each crate has one integration test binary, `tests/integration/main.rs`, with a module per area; unit tests sit in the file they test. Run one area with, say, `cargo test -p climbid-engine-server --test integration desk::`. CI runs the same tests with [cargo-nextest](https://nexte.st) (`cargo nextest run --workspace --all-targets --profile ci`), which runs every crate's tests in one pool and names any test slower than a minute.

To run the format and Clippy checks before every commit, turn on the checked-in hook once per clone. Tests stay in CI because they're slow; `git commit --no-verify` skips the hook for one commit.

```sh
git config core.hooksPath .githooks
```

The web app's browser tests use Playwright with headless Chromium and a faked server, one file per feature in `crates/server/web/tests/`:

```sh
npm install --no-save --no-package-lock playwright
npx playwright install chromium
node scripts/browser_tests.cjs                 # every test file, a few at a time
node scripts/browser_tests.cjs desk_save.cjs   # just one
```

`scripts/browser_tests.cjs` runs every `.cjs` file in that folder except the helpers and the two that need the built extraction module, so a new test file runs in CI with no change to the workflow.

CI also runs a few key tests in WebKit (Safari's engine), the ones that load the browser modules and walk the main flows. Any test that launches through `tests/browser.cjs` runs in WebKit the same way:

```sh
npx playwright install webkit
CLIMBID_BROWSER=webkit node crates/server/web/tests/lines_module.cjs
```

One test drives the real server instead of a fake one: `crates/server/web/tests/e2e/real_server.cjs` starts the `climbid-engine` binary on synthetic photos and walks sign-in, a desk save, Identify, a report and a Field Mode photo through it. It catches what the faked tests can't, such as a script the server doesn't serve or something the Content-Security-Policy blocks:

```sh
cargo build -p climbid-engine
cargo run -p climbid-engine-server --features testing --example e2e_fixture -- /tmp/e2e
node crates/server/web/tests/e2e/real_server.cjs target/debug/climbid-engine /tmp/e2e
```

The deploy scripts have shell tests (`deploy/test_*.sh`). CI runs all of the above, plus `cargo deny` and a backup restore drill, on every pull request: see `.github/workflows/ci.yml`.

## Pull requests

- Keep each one to a single change, with tests for the happy path and each refusal (bad input, wrong role, missing consent).
- Say in the description what the tests cover.
- If you change the identify API or the field export format, change `contracts/` and its docs in the same pull request.
- Rust wherever it can be; plain HTML, CSS and JavaScript only where the browser needs it.

## Licence of contributions

ClimbID is under the [PolyForm Noncommercial License 1.0.0](LICENSE.md). A pull request can only be merged after you agree, in the pull request, that Perry Hertler may license your change under these terms or others.

## Security

Please don't open a public issue for a security problem. See [SECURITY.md](SECURITY.md).
