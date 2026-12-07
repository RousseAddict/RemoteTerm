#!/usr/bin/env bash
# Rasterises icon/rt-icon.svg into every iPhone slot of AppIcon.appiconset.
#
# rt-icon.svg is the page's icon (rt/web/icon.svg) made full bleed: iOS draws its own
# rounded mask, so the artwork has square corners and no margin.
#
# Run after editing the SVG, then commit both the SVG and the PNGs: the PNGs are
# versioned so a clone builds without this script ever running.
#
# Requirements, dev machine only, never the build:
#   rsvg-convert  (brew install librsvg)   vector rasteriser
#   ffmpeg        (brew install ffmpeg)    drops the alpha channel, losslessly
#
# Every size is rendered from the vector, not downsampled from the 1024. An iOS icon
# must have no alpha channel (App Store Connect rejects it): asserted at the end.
set -euo pipefail
cd "$(dirname "$0")/.."

SVG="icon/rt-icon.svg"
OUT="RemoteTerm/RemoteTerm/Assets.xcassets/AppIcon.appiconset"
SIZES=(40 58 60 80 87 120 180 1024)
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

for px in "${SIZES[@]}"; do
  rsvg-convert -w "$px" -h "$px" "$SVG" -o "$TMP/icon-$px.png"
  ffmpeg -loglevel error -y -i "$TMP/icon-$px.png" -pix_fmt rgb24 "$OUT/icon-$px.png"
done

for px in "${SIZES[@]}"; do
  sips -g hasAlpha "$OUT/icon-$px.png" | grep -q 'hasAlpha: no' || { echo "icon-$px.png has alpha" >&2; exit 1; }
done
echo "rendered ${#SIZES[@]} icons into $OUT"
