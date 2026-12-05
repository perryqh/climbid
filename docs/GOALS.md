# ClimbID goals and non-goals

What ClimbID is for, and what it deliberately isn't. Check new features against this page: if a feature doesn't serve a goal here, or it lands on the non-goals list, it needs Perry's say-so before anyone builds it. Change this page in the same PR as any decision that changes it.

Items marked **(open)** are guesses that Perry hasn't decided yet. Treat them as undecided, not as rules.

## What ClimbID is

**Point your phone at a wall and see its climbs.** A climber photographs a wall or boulder at the crag, the server works out which rock it is, and the app draws each route's line on the climber's own photo, with names, grades and a link to Mountain Project. When it can't be sure, it says so and offers up to three walls instead of guessing.

Everything else exists to make that answer right:

1. **Identify** (`/identify`): the product climbers use. Works with a poor GPS fix (as under East Bluff), and queues photos to send later when there's no signal. Auto-shoot takes the photo once the phone is steady on rock; an answer can be shared as one image (drawn on the phone), and its climbs marked as sent in a private list on the phone (`/sends`) that links to Mountain Project.
2. **Capture** (`/capture`): crag admins photograph walls on site to build the reference set, with GPS, heading, shot type and climb tags.
3. **The desk** (`/desk/`): crag admins draw each climb's line on reference photos. The newest approved line for a climb spreads to the other photos that show it.
4. **Suggestions and reports**: any signed-in climber can fix or add lines after an identify, or say "this is wrong". Crag admins approve them for their own crags.
5. **People and roles** (`/admin`): regular, crag admin and super admin, with crag admins scoped to the crags they know.

## How it's built (decided)

- **A web app first**, at https://climbid.app, installable on a phone's home screen (PWA) and served by the same Rust binary as the matcher.
- **Rust wherever possible.** Plain HTML, CSS and JavaScript only where the browser needs it (pages, pointer input, the service worker).
- **Cheap to run**: one $6 DigitalOcean Droplet, with merge to main deploying it. A feature that needs a bigger server, a GPU or a paid service has to justify it.
- **Invite-only**, through Google sign-in or an emailed link. No passwords, and nothing that needs a paid Apple developer account.
- **The matcher stays closed source** in this repo. The public climbid-data repo must not name or describe it; it says "a separate, closed-source service".
- **Climbers' photos are not kept** unless they opt in on that photo (sharing a report, sending a suggestion). Logs carry no GPS and no image data.
- **Open data in, links out.** Areas and climbs come from OpenBeta through climbid-data's `pack.db`. Mountain Project owns photos, comments and community; ClimbID links to it instead of competing with it.

## What ClimbID isn't

- **Not a guidebook or atlas.** No map of crags, no approach beta, no browsing or searching areas to plan a day out (cut in the 2026-12-04 pivot). The climb list exists to tag and draw lines, not to browse.
- **Not a native app.** The Android app is retired and its code isn't developed further. Electron was rejected.
- **Not offline matching** in v1. Identify needs the server; offline means "queue it and send when there's signal".
- **Not a community or social site.** No comments, public ticks, ratings or user profiles; Mountain Project does those. *(inferred from the "don't compete with Mountain Project" decision)* The sends list is the one exception Perry approved (2026-12-05): kept on the phone only, never on the server or shown to anyone, and each climb links to Mountain Project to log the tick there.
- **Not a photo host.** Climbers' photos are the input to one answer, not content to collect.
- **Not an open platform.** The identify API (`/v1/identify`) is for scripts and evals with API keys, not for third-party apps. *(inferred)*

## Open questions for Perry

1. **Where beyond Devil's Lake?** The reference set today is East Bluff and nearby walls. Is the aim other crags run by their own crag admins, or Devil's Lake done well first? This decides how much effort goes into tools for other people's crags versus accuracy here.
2. **Invite-only for good, or a public launch later?** Open sign-up changes rate limits, abuse handling and the cost ceiling.
3. **Is staying on one $6 Droplet a hard limit**, or a default until there are users?
4. **Bouldering and gyms?** Is a boulder problem a first-class target alongside routes, and are indoor gyms (walls reset every few weeks) explicitly out?
5. **Money?** Free hobby project, or should features keep a path to paying for itself open?
6. **iPhone users**: is the PWA enough for them, given no paid Apple account?
