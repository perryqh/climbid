# The operator MCP server

`climbid-engine mcp` is an [MCP](https://modelcontextprotocol.io) server for the people who run ClimbID: Perry and crag admins. An AI agent such as Claude Code uses it to run identify on a photo and say why it abstained, run the accuracy eval, see coverage and health, and work through the review queues.

It is not a public API, and it doesn't open identify to other apps ([GOALS.md](GOALS.md): ClimbID is not an open platform). It has no tools for browsing or planning climbs.

It runs over stdio on the operator's own machine, against the same data folder `serve` uses, and calls the matcher, the stores and the server's own logic in process (`crates/mcp`, built on `rmcp`, the official MCP Rust SDK). It never calls the HTTP API. Streamable HTTP at `/mcp`, behind the server's sign-in and roles, is a separate follow-up.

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

Approving changes the data folder it was given. A `serve` running on that same folder doesn't see the new reference photo until it restarts (it keeps its index in memory), and approving on a copy pulled to the Mac changes only that copy. Review on the web while the server is up; use the write tools on the server's folder when it's stopped, or on a local copy for trying things out.

## Tools

Each answers JSON (also as MCP structured content). Errors, such as a missing file or a refusal, come back as tool errors the agent can read.

| Tool | What it does |
| --- | --- |
| `identify_photo(path, lat?, lng?, accuracy_m?, image?)` | Runs the real identify on a JPEG. Returns the verdict (`match`, `not_sure`, `no_match`), the answer as `/v1/identify` gives it (wall, climbs with tier, lines, grade, retake hint), the trace (references compared and skipped, and per candidate: inliers, ratio, spread, homography, verified, plausible), the runner-up walls and why in plain words. With `image` (default on), also the photo at most 1024 px with the inliers in cyan and the lines drawn: green solid, yellow dashed, red legend only |
| `explain_abstain(path, lat?, lng?)` | Why a photo got Not sure or No match: the closest references, one per wall, with every check a match needs (inliers, inlier ratio, spread, and the homography's fold, scale and stretch), which failed, and by how much. The server keeps no photos or traces, so a past request id can't be explained: run it on the photo |
| `run_eval_identify(labels?, negatives?)` | Runs `eval-identify` with the current thresholds and returns precision when answering, answer rate on reference rock, false matches on other rock and the strongest chance agreement, with how each moved since the newest `report-*.md`. Writes nothing. Slow |
| `coverage(crag?)` | Walls with reference photos and lines, photos only, or nothing, as `/coverage` shows them. For crags the account can edit, the climbs still without a line and the help-draw queue |
| `health(window?)` | Answer, no-match, no-coverage and busy rates and p50/p95 identify time for the last `hour`, `day` (default) or `week`, from the hourly counters only, plus reports per wall over 8 weeks. The running server writes its counters once a minute |
| `pending_reports(crag?)` | Unresolved "this is wrong" reports for the account's crags, with wall and climb names |
| `pending_suggestions(crag?)` | Suggested lines waiting for approval in the account's crags |
| `approve_suggestion(id)` | **Write.** As on the review page: the photo becomes a reference photo with its lines, and the climber's lines spread to other photos of those climbs |
| `reject_suggestion(id)` | **Write.** Rejects it and deletes its photo |
| `lookup_climb(name, area?)` | Finds climbs in `pack.db` by part of the name, optionally in an area (uuid or part of its name): uuid, grade, wall, crag and Mountain Project link. At most 20 |
| `check_sidecar(path, photo?)` | Checks one route-line sidecar as `climbid-engine check` does, against its photo (`<id>.jpg` beside it, or `photo`) and the pack |

`crag` and `area` take an OpenBeta uuid, or part of a name (`pedestal`), and include everything below it.

## Resources

| URI | What |
| --- | --- |
| `climbid://contracts/identify-v1` | The identify API contract, [`contracts/identify-v1.yaml`](../contracts/identify-v1.yaml) |
| `climbid://docs/how-it-works` | [how-it-works.md](how-it-works.md), so the agent knows every threshold and why |
| `climbid://eval/latest` | The newest `eval-identify` report in the eval folder |
| `climbid://crag/{id}/coverage` | `coverage` for one crag |

## Privacy

The same rules as the server. Logs (stderr) name the tool and whether it worked, never a path, a location or photo data. Tool answers leave out locations: `identify_photo` says whether the photo had one, not where, and the review queues leave out where climbers stood. Photos are read where they are and never copied.
