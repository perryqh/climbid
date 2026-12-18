# ClimbID goals and non-goals

What ClimbID is for, and what it deliberately isn't. Check new features against this page: if a feature doesn't serve a goal here, or it lands on the non-goals list, it needs Perry's say-so before anyone builds it. Change this page in the same PR as any decision that changes it.

## What ClimbID is

**Point your phone at a wall and see its climbs.** A climber photographs a wall or boulder at the crag, the server works out which rock it is, and the app draws each route's line on the climber's own photo, with names, grades and a link to Mountain Project. When it can't be sure, it says so and offers up to three walls instead of guessing.

## Scope

- **Outdoor routes and boulders.** A boulder problem is as much a target as a roped route.
- **Devil's Lake first, other crags later.** Get Devil's Lake right before spreading out. Other crags come later, run by their own crag admins, so the crag-scoped roles and tools should keep working for crags that aren't ours.

Everything else exists to make that answer right:

1. **Identify** (`/identify`): the product climbers use. Works with a poor GPS fix (as under East Bluff), and queues photos to send later when there's no signal. Auto-shoot takes the photo once the phone is steady on rock; an answer can be shared as one image (drawn on the phone), and its climbs marked as sent in a private list on the phone (`/sends`) that links to Mountain Project.
2. **Capture** (`/capture`): crag admins photograph walls on site to build the reference set, with GPS, heading, shot type and climb tags.
3. **The desk** (`/desk/`): crag admins draw each climb's line on reference photos. The newest approved line for a climb spreads to the other photos that show it.
4. **Suggestions and reports**: any signed-in climber can fix or add lines after an identify, or say "this is wrong". Crag admins approve them for their own crags.
5. **People and roles** (`/admin`): regular, crag admin and super admin, with crag admins scoped to the crags they know.
6. **Coverage and health**: `/coverage` shows anyone signed in which walls have reference photos with lines (so Identify works there), which have photos only, and which have nothing, as dots on a plain plot of crags ClimbID already has photos for (not a map for planning). `/health` shows super admins answer, no-match and busy rates and identify time, from counters only.
7. **An operator MCP server** (`climbid-engine mcp`, [mcp.md](mcp.md)): lets Perry and crag admins run, debug and maintain ClimbID from an AI agent: identify a photo with its full trace, explain why it abstained, run the accuracy eval, and see coverage, health and the review queues. Over stdio on their own machine, or at `/mcp` on the live server (`serve --mcp`, off by default) with a session token and the same crag-scoped roles as the web app.

## How it's built (decided)

- **A web app first**, at https://climbid.app, installable on a phone's home screen (PWA) and served by the same Rust binary as the matcher.
- **Rust wherever possible.** Plain HTML, CSS and JavaScript only where the browser needs it (pages, pointer input, the service worker).
- **Cheap to run**: one $6 DigitalOcean Droplet, with merge to main deploying it. That is a hard limit until real usage outgrows it: a feature that needs a bigger server, a GPU or a paid service doesn't get built before then. One exception, decided 2026-12-18: small per-request model calls (photo coaching after a miss, issue 230), opt-in per use and held to a hard monthly cap the server enforces.
- **Invite-only for now**, through Google sign-in or an emailed link. No passwords, and nothing that needs a paid Apple developer account. The installable web app is good enough for iPhone users for now; no iOS app.
- **The code is public, the data is not.** All of ClimbID, matcher included, is source available under PolyForm Noncommercial 1.0.0 (decided 2026-12-10). Reference photos, drawn lines and anything climbers send stay on the server.
- **The phone reads the photo, the server matches it.** The Identify page extracts the photo's features on the phone (the server's own extraction code, built for the browser) and sends those, about 300 KB, instead of the photo. The photo is uploaded only when the climber opts in to keeping it, or as the fallback when the phone can't extract within 3 seconds. Matching, and the reference photos, stay on the server.
- **Climbers' photos are not kept** unless they opt in on that photo (sharing a report, sending a suggestion, or keeping a photo Identify found no wall in). Logs carry no GPS and no image data.
- **Open data in, links out.** Areas and climbs come from OpenBeta through climbid-data's `pack.db`. Mountain Project owns photos, comments and community; ClimbID links to it instead of competing with it.

## What ClimbID isn't

- **Not a guidebook or atlas.** No map of crags, no approach beta, no browsing or searching areas to plan a day out (cut in the 2026-12-04 pivot). The climb list exists to tag and draw lines, not to browse.
- **Not for climbing gyms.** Indoor walls are out, routes and boulders alike.
- **Not a native app.** The Android app is retired and its code isn't developed further. Electron was rejected.
- **Offline matching only from downloaded crags** (issue 167, decided 2026-12-11). Signed-in climbers may download a crag on Wi-Fi (its reference features and lines, never photos). Identify then answers on the phone there, with the same matcher, and a match uploads nothing. Anywhere else, offline still means "queue it and send when there's signal". It went to super admins first and is now on for every signed-in account (2026-12-11), with downloads rate-limited per account.
- **Not a community or social site, for now.** No comments, public ticks, ratings or user profiles; Mountain Project does those. The sends list is the one exception Perry approved (2026-12-05): kept on the phone only, never on the server or shown to anyone, and each climb links to Mountain Project to log the tick there.
- **Not a photo host.** Climbers' photos are the input to one answer, not content to collect.
- **Not an open platform.** The identify API (`/v1/identify`) is for scripts and evals with API keys, not for other apps to identify climbs through. The MCP server is for operators (Perry and crag admins), on their own machine or at `/mcp` with a crag admin's session; it doesn't open identify to climbers or other apps (regular accounts and API keys are refused), and has no tools for browsing or planning climbs.

## Money

Ideally ClimbID pays for itself one day. Nothing charges yet, but don't make choices that close that door, such as promising every feature free forever or building on data whose licence forbids commercial use.
