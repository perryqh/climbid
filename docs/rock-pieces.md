# Rock pieces (automatic rock mask)

A photo's rock mask tells identify which part of the photo is rock. Drawing
it by hand is slow, so a model splits each desk photo into pieces overnight
and guesses which pieces are rock. On the desk you fix the guess with taps.

## On the desk

When a photo has pieces, the mask row shows **Pick rock pieces**. In that
mode every piece is outlined; rock pieces are green. Tap or click a piece to
flip it (where pieces overlap, the smallest one under the tap flips). A
dashed outline shows the mask the rock pieces make, redrawn after every tap.
**Use as rock mask** puts that outline on the photo as an ordinary edit: one Undo takes it off, and Save
saves it like any other change. If the rock pieces don't touch, only the
biggest group is kept and the desk says how much of your pick that was.
Esc or Cancel leaves the mask as it was.

The joining runs in the browser: `crates/lines/src/mask.rs`, compiled into the
small route-line module (`lines.wasm`, issue 183), so taps cost no round trip
to the server. The server runs the same code for
`POST /desk/api/photos/{id}/pieces/mask`. Without the module (an old browser,
or the desk served without it) piece mode isn't offered.

## The nightly job

`.github/workflows/rock-pieces.yml` runs at 2:20 AM Central on a GitHub-hosted
runner (never on the Droplet, which has 1 GB of memory). It:

1. downloads MobileSAM (Apache-2.0) with `scripts/rock_pieces/fetch_model.sh`,
   which refuses any file whose sha256 differs from `model-files.sha256`;
2. asks the server for photos with no pieces from the current model
   (`GET /v1/batch/pieces/todo?model=...`);
3. for each photo: applies its EXIF orientation, scales the long side to 1024,
   runs automatic masks (16x16 points), gives each pixel to the smallest mask
   covering it, outlines each piece, guesses rock or not, and sends it with
   `PUT /v1/batch/pieces/{id}`.

About 35 s a photo on 4 cores. A run stops after 90 minutes so it doesn't
hold up pull request checks on the one runner; the rest wait a night.

The guess is simple: pieces touching the top that are bright, smooth and blue
or grey are sky, saturated green pieces are plants, and the rest are rock. It
finds sky well and misses bare trees, leaf litter and brush, which come out
as rock and need a tap.

Changing `MODEL` in `segment.py` (new settings or a better guess) makes the
next runs redo every photo. Pieces are kept per photo in the `rock_pieces`
table of `annotations.db`; a new run replaces them.

To try it on your own photos without sending anything:

    python -I scripts/rock_pieces/segment.py --model-dir DIR --local OUT photo.jpg

## Batch key

The batch routes need their own key, separate from the identify API keys.
`deploy/setup-batch-key.sh <droplet ip>` makes one, writes it to
`/etc/climbid-engine/batch-keys` on the Droplet, restarts the service, and
sets the GitHub secret `ROCK_PIECES_KEY`. It never prints the key. Until the
secret is set, the nightly job does nothing.
