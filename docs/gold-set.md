# The gold test set

A few photos per formation that ClimbID never learns from, with lines a person drew on them. They are the only honest way to score anything that makes lines for us: pre-filling new photos, naming lines by left-to-right order, lines that follow cracks, the rock mask, and Identify itself. Without them, a score measures lines against lines the same automation made.

The set only works if it's kept from the start. A photo that has had carried or guessed lines on it can't be made gold later, because nobody can tell which parts a person checked.

## What makes a photo gold

- **Its role is `test`** (`photo.role` in the `topo@1` sidecar). Test photos are never indexed, so Identify never matches against them. The matcher never carries lines onto them, and their own lines never spread to other photos.
- **It's taken the way a climber would**: standing at the base, phone in hand, no special framing.
- **Its lines are a person's own drawing.** Lines whose origin says they were carried (`redrawn`, method `carried` or `manual_aligned`), guessed (`identify`, `guess`, method `guess`) or accepted as guessed (`confirmed`) don't count; see `Origin::by_a_person` in `crates/topo/src/store.rs`. Hand-drawn, snapped and named-by-order lines count, and so do lines drawn before origins were recorded.
- **Two per formation** (`GOLD_PER_AREA`), ideally from different visits, so one day's light isn't the whole test.

## How to add one

1. At the crag, on `/capture`, pick the **Test** shot type before taking the photo. The photo reaches the desk already marked as a test photo.
   On the desk, the "Test photo (held out…)" box does the same for a photo taken earlier, as long as nothing has been carried onto it.
2. On the desk, draw its lines by hand. Don't use tools that carry lines from other photos on a test photo.
3. The desk's **Gold test set** panel (`GET /desk/api/gold`) lists each formation's reference photos, test photos, gold photos and gold lines. Formations short of two gold photos are listed first.

## Scoring

```sh
cargo run --release --bin climbid-matcher -- eval-lines <photos> --annotations annotations.db --gold --out eval-gold
```

`--gold` projects reference photos' lines onto test photos only, and scores them against the test photos' gold lines. Without it, `eval-lines` is the older hold-one-out test across all photos.

Features that make lines must leave test photos alone. Pre-filling, for example, skips any photo whose role is `test`.
