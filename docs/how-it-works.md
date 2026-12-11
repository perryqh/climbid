# How identify works

A climber at the crag takes a photo of a wall. ClimbID has to answer, in a few seconds on a one-CPU server, two questions: which wall is this, and where on this photo does each climb go? And it has to know when it doesn't know, because a confident wrong answer sends someone up the wrong route.

This page walks through the pipeline in `crates/matcher`, from the climber's photo to the lines drawn on it. Every number below is a constant in the code, named so you can find it.

```mermaid
flowchart LR
    A[Photo + GPS fix] --> B[Upright, fit to a fixed size, on the phone]
    B --> C[XFeat keypoints and descriptors]
    C --> D{References within 150 m}
    D -->|compare each| E[Mutual nearest neighbours]
    E --> F[RANSAC homography]
    F --> G{Checks pass?}
    G -->|yes| H[Carry lines over, grade each]
    G -->|none nearby| I[Prescreen far references, compare top 20]
    I --> G
    G -->|still none| S[Compare shrunk copies of the references]
    S --> G
    G -->|no, big photo| Z[Phone reads 4 zoomed crops, asks again]
    Z --> G
    G -->|close but not sure| J[Not sure: up to 3 walls]
    G -->|no| K[No match]
```

## 1. Reference photos, drawn once

Crag admins photograph each wall on site (`/capture`) and draw every climb's line on those reference photos at the desk (`/desk/`). A line is a list of points as 0 to 1 fractions of the upright photo, with optional hidden stretches (behind a roof, round an arête). The format is in [annotation-format.md](annotation-format.md). A reference can also carry a rock mask, a polygon around the rock, so features on trees and sky are left out.

Each reference photo's features are computed once and cached on disk by the photo's hash (`crates/matcher/src/matcher.rs`), so a server restart doesn't recompute them. So are the features of two shrunk copies of it (step 4).

## 2. Features: XFeat, in pure Rust

Local features come from [XFeat](https://github.com/verlab/accelerated_features) (CVPR 2024), a small network built for fast matching on modest hardware. ClimbID runs its ONNX export with [tract](https://github.com/sonos/tract), a pure-Rust inference engine, so there's no Python, no ONNX Runtime and no GPU on the server (`crates/extract/src/xfeat.rs`, its own crate so the same code also builds for the browser).

For a climber's photo this step runs on the phone. The Identify page extracts with the browser build of that crate (`crates/extract-wasm`, served gzipped and cached by the service worker) and sends the features, about 300 KB in the `XFD1` format (`crates/extract/src/wire.rs`), instead of the photo. The server checks them and goes straight to matching. On a phone too slow to finish within 3 seconds, or one without WebAssembly SIMD, the page uploads the photo and the server extracts as before. Run over the full eval set, features read in a browser gave the same answer as the server's own on every query ([xfeat-on-the-phone.md](xfeat-on-the-phone.md)).

- Each photo is turned upright from its EXIF orientation, capped at 1600 px (`WORK_SIZE`) and fitted to one of four network input sizes (`INPUT_SIZES`: 4:3 and 16:9, portrait and landscape). Fixed sizes mean the model is compiled at most four times, however varied the phones.
- Everything after the network (non-maximum suppression, the top 4,096 keypoints by score, sampling a 64-value descriptor at each) mirrors XFeat's Python `detectAndCompute`. `examples/xfeat_parity.rs` checks the Rust output against the Python original.

## 3. Matching two photos

Two photos are matched by mutual nearest neighbours: a pair counts when each descriptor is the other's best match and their cosine similarity is above 0.82 (`MIN_COSSIM`, XFeat's default).

Done naively that is 4,096 × 4,096 × 64 multiply-adds per pair. `crates/matcher/src/descriptors.rs` stores each photo's descriptors as one flat `i8` array with a scale per descriptor (80 bytes a feature instead of about 280), and scores them a block at a time with a pure-Rust matrix multiply that picks AVX or FMA at run time. That took a pair from 324 ms to 28 ms and cut memory per reference from about 1.2 MB to about 330 KB, which is what lets one 1 GB server hold a couple of thousand reference photos.

## 4. Which references to compare

Phone GPS under a cliff is poor: 50 m off is normal, and one field photo was 7 km off. So:

1. Every reference within 150 m of the fix (`RADIUS_M`) is compared in full.
2. If none of those verifies, the far references get a cheap prescreen: how many of the photo's best 256 features (`PRESCREEN_K`) have a close neighbour in the reference, about a sixteenth of the cost of a full match. The 20 most alike (`FALLBACK_MAX`) are then compared in full. This keeps a no-match, the usual answer at a crag with few references, from costing a full comparison against every photo.
3. If still nothing verifies, the photo may have been taken from farther back than the references were, so the wall shows smaller. XFeat finds features at one scale, so below about 0.6 of the reference's size matching fails, sooner when close rock (a boulder in front) takes keypoints from the wall. So every reference compared so far is compared again as copies shrunk to 0.7 and 0.5 of its size (`SCALES`), largest first, and the first copy that verifies counts. A copy keeps the full 4,096 features times its share of the area (`scaled_budget`), so both together cost about three quarters of one full comparison. A copy that only comes close is not kept: small copies have few features, so chance agreement there would put walls in "not sure" answers that aren't in the photo. A photo the references match as taken never pays for this step.
4. If the answer is still no match and the phone has the photo at 2,400 px or more on its long side, the Identify page looks closer (`lookCloser` in `identify.js`, contract 2.4). A wall far away fills few pixels once the photo is shrunk to 1600 px, so the phone reads four overlapping crops of the full-resolution photo (`CLOSER_CROPS`, each 0.55 of the width and height, top ones first), each at 1600 px, which shows the wall about 1.8 times larger and leaves out most of the rock in front of it. It sends their features in one request. `identify_crops` in `crates/matcher/src/identify.rs` compares each crop with the references near the fix, with their shrunk copies but without the far fallback, and the first crop that matches answers. Its lines are carried into fractions of the whole photo. Short of a match the answer is no match, never "not sure", since four crops give chance agreement four chances. A miss costs four more extractions on the phone (about 0.6 to 1.2 s each) and one more request of about 1.2 MB. Close photos don't pay any of it.

## 5. Geometry: is it really the same rock?

A wall is close enough to a plane that two photos of it are related by a homography. `crates/matcher/src/homography.rs` fits one with normalized DLT inside RANSAC, then the match has to pass every check in `crates/matcher/src/transfer.rs` (`Params`):

- **Enough inliers.** At least 40 matches agree with the homography (`min_global`), and they're at least 5% of all tentative matches (`min_ratio`). The ratio matters: 1,100 tentative matches between two unrelated textures still give about 18 chance inliers.
- **Spread out.** The inliers cover at least 15% of an 8 × 8 grid over both photos (`min_spread`). Chance agreements bunch on one patch of texture.
- **A homography two real views could have.** It doesn't mirror the image or put the plane's horizon inside the frame (either would fold lines over), it scales by between 1/6 and 6, and it stretches one way at most 4 times more than the other (`Warp::plausible`).

## 6. Answer, or say "not sure"

`decide` in `crates/matcher/src/identify.rs` gives one of three verdicts:

- **Match**: at least one reference passes every check.
- **Not sure**: none passes, but some come close (at least 15 inliers, 5% of matches, no fold). The climber sees up to three walls (`UNSURE_TOP`), one per wall, best first, and no lines. A wrong line is worse than no line.
- **No match**: nothing comes close.

When a match only just verifies (its inliers cover less than twice the spread a match needs), the photo shows the wall from an angle or in a light the references barely cover. The app then offers, with the climber's consent, to keep it as a new reference photo.

## 7. Carrying the lines over

For a match, lines come from up to three verified references (`MAX_SOURCES`). Each reference line is densified to about 1% of the photo diagonal and projected (`project_line`):

- The photo-wide homography is used when it explains nearly as many matches near the line as a fit made from those matches alone. Otherwise a local homography from matches within a corridor around the line takes over. That handles walls that aren't one flat plane.
- Each projected point is **supported** when an inlier lands within 5% of the diagonal of it. Unsupported stretches, and stretches drawn as hidden, are dashed.
- Each line gets a tier: **high** (25+ inliers, 70% supported, 70% in frame), **medium** or **low**, shown as the line's confidence.

When several references carry the same climb, the higher-tier line with more inliers wins, so each climb is drawn once. Lines are sorted left to right by where they start, the way a printed topo reads.

## Measuring it

Accuracy is measured with commands in [command-line.md](command-line.md), run against the real reference set (which stays private):

- **`eval-identify`** runs the full identify (GPS prior and fall-back included) on every reference held out from itself, on every reference with all photos of its rock held out (so any answer is wrong), on labelled field photos, and on public photos of other rock and other things. It reports precision when answering against answer rate, and the strongest chance agreement seen between photos of different rock, which is how the thresholds above were chosen.
- **`eval-lines`** projects every line onto every other photo of the same climb and measures how far it lands from the line a person drew there, as a percentage of the diagonal, by tier. `--gold` limits it to a hand-drawn gold test set ([gold-set.md](gold-set.md)).

## On the server

`crates/server` wraps this in the identify endpoint. Usually the photo never leaves the phone; when it is uploaded, it never touches disk unless the climber opts in to keeping it. The live server runs one identification at a time (`--max-inflight 1`), because it has one CPU, and the others wait up to 8 s before getting a "busy, retry" answer. Uploads are capped and rate limited per account. The reference index is held in memory and updated in place as crag admins add photos and lines, so a new reference counts from the next identify on, with no restart.

## On the phone, offline

The same matcher also builds for the browser (`crates/matcher` without its `native` feature, inside the extraction module of `crates/extract-wasm`). A phone can download one crag at a time from `/web/offline/crags/{uuid}` (`crates/server/src/offline.rs`). A crag's bundle (`crates/matcher/src/offline.rs`) holds each reference photo's features exactly as the server holds them, its GPS, wall and lines, and the server's thresholds. It holds no photos, photo names, line notes or markers. On the phone, `Offline::identify` runs steps 3 to 7 and shapes the answer with the server's own code (`crates/matcher/src/answer.rs`), so the answers are the same. Tests check that the server's and the bundle's answers are equal, in Rust, under Node and in Chromium. Looking closer (step 4.4) runs on the phone too (`Offline::identify_crops`), so it works with no signal. The one difference is the far fallback in step 4: on the phone it can only reach crags that are downloaded. That's why the Identify page asks the server whenever the phone finds no match and there's signal. A crag bundle is about 80 bytes a feature, up to 330 KB a reference photo, or about 570 KB with its shrunk copies. Matching one reference took about 0.17 s in wasm under Node on a desktop.
