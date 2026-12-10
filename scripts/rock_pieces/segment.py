"""Splits desk photos into pieces with MobileSAM and sends them to the server,
each with a guess of rock / not rock. On the desk, an editor taps the wrong
guesses to flip them and uses the result as the photo's rock mask.

Runs nightly on a GitHub-hosted runner (.github/workflows/rock-pieces.yml):

    CLIMBID_BATCH_KEY=... python -I segment.py --model-dir DIR [--server URL] [--limit N]
    python -I segment.py --model-dir DIR --local OUT_DIR photo.jpg ...   # try it, sends nothing

The server lists photos with no pieces from this MODEL; changing MODEL (new
settings or a new guess) makes the next run redo every photo.
"""
import argparse
import io
import json
import os
import sys
import time
import urllib.error
import urllib.request

import cv2
import numpy as np
from PIL import Image, ImageFilter, ImageOps

MODEL = "mobile_sam-amg16-v1"
LONG_SIDE = 1024
# Pieces smaller than this share of the photo are dropped (they're noise to tap).
MIN_AREA = 0.0015
# The server takes at most 400 pieces and 40000 points.
MAX_PIECES = 400
MAX_POINTS = 40000


def load_model(model_dir):
    sys.path.insert(0, model_dir)
    import torch
    from mobile_sam import SamAutomaticMaskGenerator, sam_model_registry

    torch.set_num_threads(max(1, (os.cpu_count() or 2) - 1))
    sam = sam_model_registry["vit_t"](checkpoint=os.path.join(model_dir, "weights", "mobile_sam.pt"))
    sam.eval()
    return SamAutomaticMaskGenerator(
        sam, points_per_side=16, pred_iou_thresh=0.8, stability_score_thresh=0.85, min_mask_region_area=200
    )


def upright(data):
    """The photo upright (EXIF orientation applied), long side at most LONG_SIDE."""
    img = ImageOps.exif_transpose(Image.open(io.BytesIO(data))).convert("RGB")
    img.thumbnail((LONG_SIDE, LONG_SIDE))
    return img


def guess_rock(img_hsv, tex, m):
    """Rock unless it looks like sky (bright, smooth, low saturation or blue,
    touching the top) or plants (green, saturated). Weak on bare trees and leaf
    litter, which is why the desk lets you flip pieces."""
    h, s, v = (img_hsv[..., i][m].astype(float) / 255 for i in range(3))
    hue, sat, val = np.median(h) * 360, np.median(s), np.median(v)
    top = np.nonzero(m)[0].min() <= 2
    if top and tex[m].mean() < 6 and val > 0.5 and (sat < 0.25 or 180 < hue < 260):
        return False
    if 60 < hue < 170 and sat > 0.18:
        return False
    return True


def label_map(masks, h, w):
    """Each pixel goes to one piece: big masks are painted first, so smaller
    ones on top keep their own area."""
    labels = np.full((h, w), -1, np.int32)
    for i, mk in enumerate(sorted(masks, key=lambda d: -d["area"])):
        labels[mk["segmentation"]] = i
    return labels


def rings_of(region, w, h, eps):
    """Outlines (outer and holes) of a boolean region as 0-1 fractions."""
    contours, _ = cv2.findContours(region.astype(np.uint8), cv2.RETR_CCOMP, cv2.CHAIN_APPROX_SIMPLE)
    rings = []
    for c in contours:
        if cv2.contourArea(c) < 4:
            continue
        c = cv2.approxPolyDP(c, eps, True).reshape(-1, 2)
        if len(c) < 3:
            continue
        rings.append([[round(min(max(x / w, 0.0), 1.0), 5), round(min(max(y / h, 0.0), 1.0), 5)] for x, y in c])
    return rings[:50]


def pieces_of(img, gen):
    a = np.array(img)
    h, w = a.shape[:2]
    hsv = np.array(img.convert("HSV"))
    g = np.array(img.convert("L"))
    blur = np.array(Image.fromarray(g).filter(ImageFilter.GaussianBlur(3)))
    tex = np.abs(g.astype(float) - blur.astype(float))
    labels = label_map(gen.generate(a), h, w)
    # Pixels no mask covered become one more piece, so every bit can be picked.
    ids = list(range(labels.max() + 1)) + [-1]
    regions = [(labels == i) for i in ids]
    regions = [r for r in regions if r.mean() >= MIN_AREA]
    regions.sort(key=lambda r: -r.sum())
    regions = regions[:MAX_PIECES]
    for eps in (1.5, 2.5, 4.0, 6.0):
        out = []
        for r in regions:
            rings = rings_of(r, w, h, eps)
            if rings:
                out.append({"rings": rings, "rock": guess_rock(hsv, tex, r)})
        if sum(len(x) for p in out for x in p["rings"]) <= MAX_POINTS:
            return w, h, out
    raise ValueError("too many outline points even when simplified")


class Server:
    def __init__(self, url, key):
        self.url, self.key = url.rstrip("/"), key

    def call(self, method, path, body=None):
        data = json.dumps(body).encode() if body is not None else None
        req = urllib.request.Request(self.url + path, data=data, method=method)
        req.add_header("Authorization", "Bearer " + self.key)
        req.add_header("User-Agent", "climbid-rock-pieces")
        if data is not None:
            req.add_header("Content-Type", "application/json")
        with urllib.request.urlopen(req, timeout=120) as r:
            return r.read()


def run_server(args, gen):
    key = os.environ.get("CLIMBID_BATCH_KEY", "").strip()
    if not key:
        sys.exit("CLIMBID_BATCH_KEY is not set")
    srv = Server(args.server, key)
    todo = json.loads(srv.call("GET", f"/v1/batch/pieces/todo?model={MODEL}&limit={args.limit}"))
    print(f"{len(todo)} photos to split", flush=True)
    failed = 0
    deadline = time.time() + args.max_minutes * 60
    for row in todo:
        if time.time() > deadline:
            print("out of time; the rest wait for the next run", flush=True)
            break
        t = time.time()
        try:
            img = upright(srv.call("GET", row["image"]))
            w, h, pieces = pieces_of(img, gen)
            if not pieces:
                print(f"{row['id']}: no pieces, skipped", flush=True)
                continue
            srv.call("PUT", f"/v1/batch/pieces/{row['id']}", {"model": MODEL, "width": w, "height": h, "pieces": pieces})
            rock = sum(p["rock"] for p in pieces)
            print(f"{row['id']}: {len(pieces)} pieces, {rock} guessed rock, {time.time() - t:.0f}s", flush=True)
        except urllib.error.HTTPError as e:
            failed += 1
            print(f"{row['id']}: HTTP {e.code} {e.read()[:300]!r}", flush=True)
            if e.code == 401:
                sys.exit("the server refused the batch key")
        except Exception as e:  # one bad photo shouldn't stop the night
            failed += 1
            print(f"{row['id']}: {type(e).__name__}: {e}", flush=True)
    if failed:
        sys.exit(f"{failed} photos failed")


def run_local(args, gen):
    """Writes each photo with rock pieces bright and the rest dark, plus the JSON."""
    os.makedirs(args.local, exist_ok=True)
    for path in args.photos:
        img = upright(open(path, "rb").read())
        t = time.time()
        w, h, pieces = pieces_of(img, gen)
        a = np.array(img)
        rock = np.zeros((h, w), np.uint8)
        for p in pieces:
            if p["rock"]:
                for ring in p["rings"]:
                    pts = (np.array(ring) * [w, h]).astype(np.int32)
                    cv2.fillPoly(rock, [pts], 255)  # rough: holes ignored
        a[rock == 0] = (a[rock == 0] * 0.3).astype(np.uint8)
        name = os.path.splitext(os.path.basename(path))[0]
        Image.fromarray(a).save(os.path.join(args.local, name + ".jpg"))
        with open(os.path.join(args.local, name + ".json"), "w") as f:
            json.dump({"model": MODEL, "width": w, "height": h, "pieces": pieces}, f)
        print(f"{name}: {len(pieces)} pieces, {sum(p['rock'] for p in pieces)} rock, {time.time() - t:.0f}s", flush=True)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--model-dir", required=True, help="where fetch_model.sh put MobileSAM")
    ap.add_argument("--server", default="https://api.climbid.app")
    ap.add_argument("--limit", type=int, default=200)
    ap.add_argument("--max-minutes", type=float, default=300)
    ap.add_argument("--local", metavar="OUT_DIR", help="split these photos locally and send nothing")
    ap.add_argument("photos", nargs="*")
    args = ap.parse_args()
    gen = load_model(args.model_dir)
    if args.local:
        run_local(args, gen)
    else:
        run_server(args, gen)


if __name__ == "__main__":
    main()
