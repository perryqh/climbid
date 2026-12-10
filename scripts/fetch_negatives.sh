#!/usr/bin/env bash
# Downloads the public "negative" photos for `climbid-matcher eval-identify`: scenes that
# show no reference rock (trees, walls, buildings, textures), so any answer on them
# is a false match. The photos aren't committed; they come from these pinned
# sources. Converted to JPEG because the identify API only takes JPEG.
#
#   scripts/fetch_negatives.sh [out-dir]   # default: eval-negatives/
#
# Needs curl and ImageMagick (convert or magick).
set -euo pipefail
out="${1:-eval-negatives}"
mkdir -p "$out"
cv=https://raw.githubusercontent.com/opencv/opencv/4.x/samples/data          # Apache-2.0 repo; sample images
ox=https://raw.githubusercontent.com/opencv/opencv_extra/4.x/testdata/cv/detectors_descriptors_evaluation/images_datasets  # Oxford affine set (Mikolajczyk et al.)
lg=https://raw.githubusercontent.com/cvg/LightGlue/main/assets                 # Apache-2.0
sources=(
  "oxford-trees $ox/trees/img1.png"
  "oxford-wall $ox/wall/img1.png"
  "oxford-bark $ox/bark/img1.png"
  "oxford-boat $ox/boat/img1.png"
  "oxford-bikes $ox/bikes/img1.png"
  "oxford-leuven $ox/leuven/img1.png"
  "oxford-graf $ox/graf/img1.png"
  "oxford-ubc $ox/ubc/img1.png"
  "cv-building $cv/building.jpg"
  "cv-home $cv/home.jpg"
  "cv-aero $cv/aero1.jpg"
  "cv-baboon $cv/baboon.jpg"
  "cv-fruits $cv/fruits.jpg"
  "cv-messi $cv/messi5.jpg"
  "cv-starry-night $cv/starry_night.jpg"
  "cv-stuff $cv/stuff.jpg"
  "cv-aloe $cv/aloeL.jpg"
  "cv-box-in-scene $cv/box_in_scene.png"
  "cv-butterfly $cv/butterfly.jpg"
  "cv-orange $cv/orange.jpg"
  "lg-dsc0410 $lg/DSC_0410.JPG"
  "lg-sacre-coeur1 $lg/sacre_coeur1.jpg"
  "lg-sacre-coeur2 $lg/sacre_coeur2.jpg"
)
conv=$(command -v magick || command -v convert)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
for s in "${sources[@]}"; do
  name=${s%% *}; url=${s#* }
  [[ -s "$out/$name.jpg" ]] && continue
  if curl -fsSL --retry 3 -o "$tmp/src" "$url"; then
    "$conv" "$tmp/src" -auto-orient -quality 92 "$out/$name.jpg"
    echo "$name"
  else
    echo "skipped $name ($url)" >&2
  fi
done
