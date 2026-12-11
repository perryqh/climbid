# The operator MCP server

`climbid-engine mcp` is an [MCP](https://modelcontextprotocol.io) server for the people who run ClimbID: Perry and crag admins. An AI agent such as Claude Code uses it to run identify on a photo and say why it abstained, run the accuracy eval, see coverage and health, and work through the review queues.

It is not a public API, and it doesn't open identify to other apps ([GOALS.md](GOALS.md): ClimbID is not an open platform). It has no tools for browsing or planning climbs.

It runs two ways, with the same tools (`crates/mcp`, built on `rmcp`, the official MCP Rust SDK). Neither calls the HTTP API: both call the matcher, the stores and the server's own logic in process.

- **Over stdio** on the operator's own machine, against a data folder laid out as `serve` keeps it ([Setup](#setup)).
- **Over streamable HTTP at `/mcp`** on the live server, from inside `serve --mcp`, for crag admins and super admins who sign in with a session token ([Over HTTP](#over-http)). Tools act on the running server, so an approval reaches identify at once.

## Setup

Build the binary (`cargo build --release`), then add it to Claude Code:

```sh
claude mcp add climbid -- /path/to/climbid-engine mcp --data ~/Software/climbid-project/server
```

`--data` is the folder `serve` keeps (on the server, `/srv/climbid-engine`):

| Path | What | Needed |
| --- | --- | --- |
| `photos/` | Reference photos | Yes |
| `climbid.db` | The server's database: sidecars, people, reports, suggestions, counters | Yes. It isn't created: a wrong path is an error |
| `pack.db` | climbid-data's pack, for wall and climb names | For names, `lookup_climb` and the climb checks |
| `captures/` | Photos from the web capture page, read with `photos/` | For the suggestion tools |
| `kept/` | Opted-in photos; suggestions' photos are in `kept/suggestions/` | For approving suggestions |
| `cache/` | Reference features, made on first use | Created |

`deploy/pull.sh` copies the server's photos, captures and database to the Mac (see [operations.md](operations.md)), in its own layout, so name each part:

```sh
claude mcp add climbid -- /path/to/climbid-engine mcp --data ~/Software/climbid-project \
  --photos ~/Software/climbid-project/field/server --captures ~/Software/climbid-project/field/captures \
  --db ~/Software/climbid-project/climbid.db --pack path/to/pack.db
```

The copy holds people's email addresses: keep it private. Each part has its own flag (`--photos`, `--db`, `--pack`, `--cache`, `--captures`, `--keep-dir`) that takes the place of the one under `--data`. `--eval` is the folder of `eval-identify` reports (default `eval`, so run it from a checkout), and `--radius` the identify radius.

The first tool that needs the data opens it and builds the reference index. Features come from `cache/`, so only photos new since the last run cost time.

### Acting as someone

| Flag | What it does |
| --- | --- |
| (none) | Read everything (whoever has the database file has it all anyway); write nothing |
| `--as <email>` | Read as that invited account: coverage and the review queues show only its crags, as on the web |
| `--as <email> --allow-writes` | Also approve and reject suggestions as that account. It must be a crag admin of the suggestion's crag, or a super admin |

The write tools refuse without `--allow-writes`, without `--as`, for a regular account, and outside the account's crags.

Approving changes the data folder it was given. A `serve` running on that same folder doesn't see the new reference photo until it restarts (it keeps its index in memory), and approving on a copy pulled to the Mac changes only that copy. To review while the server is up, use the web or the tools [over HTTP](#over-http); use the stdio write tools on the server's folder when it's stopped, or on a local copy for trying things out.

## Over HTTP

`climbid-engine serve --mcp` serves the same tools at `/mcp` (MCP streamable HTTP). It is off by default: without the flag, `/mcp` is a 404.

### Turning it on

On the Droplet, the unit reads `MCP_ARGS` from `/etc/climbid-engine/mcp.env`:

```sh
echo 'MCP_ARGS=--mcp' > /etc/climbid-engine/mcp.env
chown root:climbid-engine /etc/climbid-engine/mcp.env && chmod 640 /etc/climbid-engine/mcp.env
systemctl restart climbid-engine
```

Remove the file and restart to turn it off. `--mcp` needs Google sign-in (`--google-client-id`), since callers sign in as an invited account. Nothing changes at Cloudflare or in Caddy: `/mcp` answers each POST with plain JSON (no long-lived event streams for either to buffer or time out), and Caddy's 16 MB body limit is above the endpoint's own.

### Signing in

Each request sends a session token as `Authorization: Bearer <token>`. Make one on the server for an invited crag admin or super admin:

```sh
climbid-engine sessions new you@example.com --db /srv/climbid-engine/climbid.db
```

It prints the token once (only its hash is kept). It is a session like a web sign-in: the same role, read fresh on every request, the same idle and age limits (90 days), and `sessions revoke <email>` ends it. Then:

```sh
claude mcp add --transport http climbid https://api.climbid.example/mcp \
  --header "Authorization: Bearer <token>"
```

| Caller | Answer |
| --- | --- |
| No token, an unknown or ended one, or an identify API key | 401. API keys belong to no one, so they carry no role and don't open `/mcp` |
| A regular account | 403 |
| A request with an `Origin` header (a browser) | 403. The web app's cookie isn't read either, so no page can call `/mcp` as its visitor |
| A crag admin or super admin | In |

### What each role may do

| Tools | Crag admin | Super admin |
| --- | --- | --- |
| `coverage`, `pending_reports`, `pending_suggestions` | Their crags, as on the web | Everything |
| `approve_suggestion`, `reject_suggestion` | In their crags. No `--allow-writes` or `--as`: the caller is who decides | Anywhere |
| `identify_photo`, `explain_abstain`, `check_sidecar`, `lookup_climb` | Yes | Yes |
| `health` | No: server-wide counters | Yes |
| `run_eval_identify` | Not served over HTTP: it identifies every reference photo, minutes of the server's CPU. Run it over stdio on a copy | Same |

The `climbid://eval/latest` resource isn't served over HTTP either (the reports are on the operator's machine).

### Photos

The server can't read the caller's disk, so over HTTP a tool refuses `path` and `photo` inputs. Send the photo itself as `photo_base64` (`identify_photo`, `explain_abstain`, `check_sidecar`), at most 8 MB before encoding, and the sidecar as `sidecar_json`. Larger photos are refused, and a request body over the endpoint's limit is answered 413 before any tool runs. Over stdio both forms work.

### Limits on the small server

- **Per account:** a burst of 60 MCP requests, then 600 an hour, whichever session or address they come from. Over it: 503 `busy` with `Retry-After`.
- **At once:** at most 2 MCP requests run at a time across everyone; another gets 503 `busy`.
- **Identify:** `identify_photo` and `explain_abstain` take one from the caller's identify allowance (the same one their web identify uses, `--rate-per-hour`), wait for an upload permit and an identify slot as `/v1/identify` does, and say busy when there's none. Operator identifies aren't counted on the health page.
- **No sessions:** each POST is answered on its own, so there is no per-client state to cap or expire.

## Tools

Each answers JSON (also as MCP structured content). Errors, such as a missing file or a refusal, come back as tool errors the agent can read.

| Tool | What it does |
| --- | --- |
| `identify_photo(path or photo_base64, lat?, lng?, accuracy_m?, image?)` | Runs the real identify on a JPEG. Returns the verdict (`match`, `not_sure`, `no_match`), the answer as `/v1/identify` gives it (wall, climbs with tier, lines, grade, retake hint), the trace (references compared and skipped, and per candidate: inliers, ratio, spread, homography, verified, plausible), the runner-up walls and why in plain words. With `image` (default on), also the photo at most 1024 px with the inliers in cyan and the lines drawn: green solid, yellow dashed, red legend only |
| `explain_abstain(path or photo_base64, lat?, lng?)` | Why a photo got Not sure or No match: the closest references, one per wall, with every check a match needs (inliers, inlier ratio, spread, and the homography's fold, scale and stretch), which failed, and by how much. The server keeps no photos or traces, so a past request id can't be explained: run it on the photo |
| `run_eval_identify(labels?, negatives?)` | Runs `eval-identify` with the current thresholds and returns precision when answering, answer rate on reference rock, false matches on other rock and the strongest chance agreement, with how each moved since the newest `report-*.md`. Writes nothing. Slow |
| `coverage(crag?)` | Walls with reference photos and lines, photos only, or nothing, as `/coverage` shows them. For crags the account can edit, the climbs still without a line and the help-draw queue |
| `health(window?)` | Answer, no-match, no-coverage and busy rates and p50/p95 identify time for the last `hour`, `day` (default) or `week`, from the hourly counters only, plus reports per wall over 8 weeks. The running server writes its counters once a minute |
| `pending_reports(crag?)` | Unresolved "this is wrong" reports for the account's crags, with wall and climb names |
| `pending_suggestions(crag?)` | Suggested lines waiting for approval in the account's crags |
| `approve_suggestion(id)` | **Write.** As on the review page: the photo becomes a reference photo with its lines, and the climber's lines spread to other photos of those climbs |
| `reject_suggestion(id)` | **Write.** Rejects it and deletes its photo |
| `lookup_climb(name, area?)` | Finds climbs in `pack.db` by part of the name, optionally in an area (uuid or part of its name): uuid, grade, wall, crag and Mountain Project link. At most 20 |
| `check_sidecar(path or sidecar_json, photo? or photo_base64?)` | Checks one route-line sidecar as `climbid-engine check` does, against its photo (`<id>.jpg` beside it, `photo`, or `photo_base64`) and the pack |

`crag` and `area` take an OpenBeta uuid, or part of a name (`pedestal`), and include everything below it.

## Resources

| URI | What |
| --- | --- |
| `climbid://contracts/identify-v1` | The identify API contract, [`contracts/identify-v1.yaml`](../contracts/identify-v1.yaml) |
| `climbid://docs/how-it-works` | [how-it-works.md](how-it-works.md), so the agent knows every threshold and why |
| `climbid://eval/latest` | The newest `eval-identify` report in the eval folder (stdio only) |
| `climbid://crag/{id}/coverage` | `coverage` for one crag |

## Privacy

The same rules as the server. Logs (stderr) name the tool and whether it worked, never a path, a location or photo data; over HTTP, a refusal is logged with its reason only, never the token or the account. Tool answers leave out locations: `identify_photo` says whether the photo had one, not where, and the review queues leave out where climbers stood. Photos are read where they are and never copied; a photo sent over HTTP lives only in that request's memory and is never kept, whatever the server's `--keep-dir`.
