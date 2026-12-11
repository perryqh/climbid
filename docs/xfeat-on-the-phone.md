# XFeat on the phone (spike, issue 144)

**Question:** can a phone run ClimbID's feature extraction itself, in the browser, and
upload about 300 KB of features instead of the photo? The server would only match.
That would save server CPU, and on the normal path the photo would never leave the phone.

**Decision: go** (Perry, 2026-12-10). Parity, size and payload pass, and on a flagship
phone (Pixel 11 Pro XL) extraction takes **570 ms**, well under the 1.5 s target. Shipping
it is issue 151: the upload route behind a flag, a fallback to the photo on slow phones,
compression and service-worker caching, the eval run, and timing on a mid-range phone and
an iPhone before it's on for everyone.

**On for everyone** (Perry, 2026-12-11, issue 161). The eval run gave 48 of 48 answers
unchanged. Mid-range Android and iPhone timings were skipped, since there was no such
phone to hand: a phone that can't extract within 3 seconds sends the photo instead, so a
slow phone costs time, not answers. There is no flag any more; any build with the browser
module extracts on every phone.

## What was built

| Piece | Where |
|---|---|
| Extraction alone (upright and fit to the input sizes, the tract model, NMS, top-k, descriptors, `i8` quantization), with no tokio, database, filesystem or threads | `crates/extract` (the matcher now uses it) |
| Compact features for upload: 16-byte header, then 76 bytes a feature (`u16` pixel position, score, descriptor scale, 64 `i8` values), strictly checked on decode | `crates/extract/src/wire.rs` |
| Browser build: `extract_photo(jpeg)`, `extract_rgba(w, h, pixels)`, `warm_up_for(w, h)` | `crates/extract-wasm` |
| Build script, plus a LAN server for phones | `scripts/build_extract_wasm.sh [--serve]` |
| Timing page | `crates/extract-wasm/bench/` |
| Parity check, wasm against native (CI job `wasm`) | `crates/matcher/examples/wasm_parity.rs` |

The wire format carries the descriptors already quantized exactly as the matcher stores
them, and positions as whole pixels. So `Extracted::from_wire` gives the matcher the
same numbers bit for bit as extracting the same network output on the server. A unit test
checks this, and also checks that the matches and prescreen counts are identical.

## Results (2026-12-10)

### Parity: pass

The browser build was run under Node (the same wasm module) on 6 synthetic rock photos
(all four input sizes, square, and small) and on 8 field photos from 2026-12-02:

- 100% of keypoints at the same pixel, the top 200 in the same order, on every photo.
- Descriptor cosine similarity at least 0.999994 (the tolerance is 0.999).
- Scores within 0.0015% (the tolerance is 0.1%).
- On 6 pairs of field photos, matching the wasm features against a native reference gave
  **the same match count, the same inlier count and the same same-rock decision** as
  native against native (for example 919 matches and 442 inliers both ways).

The small float differences come from tract's wasm SIMD kernels against its AVX/FMA
kernels. They never moved a keypoint or changed a decision.

Not done yet: the full `eval-identify` run on the eval set with wasm features. That needs
the private eval data and a way to feed features in, which is step 5.

### Size: pass

The module, with the 2.6 MB model inside, is **17.3 MB, or 6.0 MB gzipped** (the target
is about 15 MB downloaded). `wasm-opt -O3` saved 1 MB raw but nothing gzipped, so it is
not used. The service worker would cache it after the first visit (not built yet).

### Payload: pass

4,096 features are **311 KB**. Today's upload of the same field photo (1600 px, JPEG 0.8)
was 451 KB, so features were 67% of it. The descriptors are nearly random bytes, so
compression barely helps. Fewer features would shrink it in proportion.

### Speed: passes on a flagship phone; mid-range not measured yet

On a **Pixel 11 Pro XL** (Android 17, Chrome 158, 7 cores reported), with the timing page
run over USB on two field photos at 1202 x 1600, three visits:

| Step | Time |
|---|---|
| Fetch the module, first visit over USB / cached | 519 ms / about 35 ms |
| Compile the module | 22 to 39 ms |
| Decode and shrink the photo (browser) | 135 to 158 ms |
| Compile the network for the photo's size (once a visit) | about 205 ms |
| **Extract from canvas pixels, p50 of 5** | **569 to 573 ms** (first run of each visit about 770 ms) |
| Extract from the JPEG in Rust instead | about 586 ms |

One run in the first visit took 1,103 ms, and so did the first visit's JPEG path. Later
visits didn't repeat it, so it was probably the phone warming up or throttling.

For comparison, earlier measurements on the cloud machine that built this:

Extraction of one 1600 x 1202 field photo, with the timing page in headless Chromium on the
4-core cloud machine that built this:

| | Compile the network (once a visit) | Extract, p50 of 5 |
|---|---|---|
| Desktop CPU | 233 ms | **1,026 ms** |
| Same, CPU throttled 4x | 996 ms | **4,857 ms** |

The server-side native build takes about 1.35 s on the same machine, including decoding
the full 12 MP JPEG. Wasm with SIMD is close to native, because tract runs single-threaded
either way. The Pixel was faster than this machine. A mid-range Android phone with older
cores could be 2 to 3 times slower than the Pixel, which would put it at about 1.2 to 1.7 s,
right at the target. That is the number still needed.

## Checking accuracy with features read on the phone

`eval-identify --phone-features DIR` runs every query twice: with the server's own
extraction from the photo, and with the features the identify page would have uploaded.
The report's **Features read on the phone** section says how many answers stayed the
same and lists each one that didn't. The features come from headless Chromium running
identify.js's own `shrink()` and the browser build, so they are read from the same
canvas pixels a phone reads them from:

```sh
scripts/build_extract_wasm.sh
node crates/extract-wasm/bench/browser_extract.cjs target/extract-wasm/web/pkg \
  target/phone-features <every query photo: the references, labelled and negative photos>
cargo run --release -p climbid-engine-matcher --bin climbid-matcher -- eval-identify \
  <photos> --annotations climbid.db --labels labels.json --negatives <negatives> \
  --phone-features target/phone-features --out eval-phone
```

The eval photos are private, so this runs where they are, not in CI. CI runs the
feature reader on synthetic photos so it keeps working.

## Field Mode photo check

Field Mode (`/capture`) uses the same module to check each reference photo right after
it's taken (issue 164), in `crates/server/web/app/photo-check.js`. A blurry photo, or one with little
rock in it, gets a warning with **Retake** and **Keep it**, and its upload waits for the
answer. It never blocks: Keep it, a new photo, or leaving the page sends it as usual.

Where the phone reads features, the check uses what the matcher will see. Elsewhere (the
flag off, the module not loaded yet, a phone slower than the 3 s budget) it measures
sharpness on the pixels: the variance of the Laplacian over the variance of the gray image,
so dim light isn't called blur.

| Signal | Warns when | Calibration (field photos at 1600 px, 2026-12-11) |
|---|---|---|
| Median feature score | under 0.10: "blurry" | sharp 0.14 to 0.19; 3 px blur 0.07 to 0.10; 60 px motion blur 0.06 to 0.09; 1.5 px blur and 25 px motion still 0.12 or more, and not flagged |
| Cells of an 8 x 8 grid with features | under 20: "little rock" | rock everywhere 64; two thirds sky 24; a thin strip of rock 16; a 60 px strip 8 |
| Feature count | under 400: "little rock" | 4096 on nearly anything with texture, so this only catches a blank frame |
| Sharpness (no features) | under 3: "blurry" | sharp 42 to 950; 3 px blur under 2.3 |

The calibration photos were downscaled phone photos, blurred and cropped on purpose.
The numbers have not yet been checked against full-size photos straight from a phone,
which should score sharper, so the warnings lean towards staying quiet.

## Measuring on a phone

On the Mac, with the phone on the same Wi-Fi:

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --locked --version 0.2.130
scripts/build_extract_wasm.sh --serve
```

Open the printed `http://<Mac address>:8144/` on the phone, pick a rock photo, tap
**Time extraction**, then **Copy results**. Over plain http the copy button selects the
text for you to copy by hand. Nothing is uploaded. Post the results in issue 144. The
target is a p50 of at most about 1.5 s for "Extract from canvas pixels" on a mid-range phone.

An Android phone on USB can run it hands-free: `adb reverse tcp:8144 tcp:8144`, copy a
photo into `target/extract-wasm/web/`, then open
`http://localhost:8144/?photo=<file>&auto` on the phone. The page title becomes `done`
when the results are in.

## If phones are too slow

Options, roughly cheapest first. Each needs the parity and eval checks again.

- **Threads.** tract can't use more than one core in the browser without
  `SharedArrayBuffer`, which needs cross-origin isolation headers on the site. This
  would be the biggest win on 8-core phones, and the most work.
- **A smaller input** (for example 1200 px on the long side) is about 1.8 times less work,
  but the features would no longer be at the scale of the references', so accuracy has to
  be measured.
- **Both paths.** Extract on fast phones, and upload the photo on slow ones or when
  extraction takes over a time budget. The server keeps the photo route anyway.

## Pass criteria (from the issue)

- [x] Parity: identical decisions on field photo pairs, and descriptors within tolerance.
  The full eval-set run is still to do, with step 5.
- [ ] Speed: at most about 1.5 s at p50 on a mid-range phone. A flagship Pixel takes 570 ms;
  a mid-range Android and an iPhone are still to measure.
- [x] Size: 6.0 MB gzipped (17.3 MB raw), under about 15 MB.
- [x] Payload: 311 KB, 67% of today's upload for the same photo.
