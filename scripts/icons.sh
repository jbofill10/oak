#!/usr/bin/env bash
# Draw src-tauri/icons from icon.svg. Run it after changing icon.svg and commit
# what it writes. Needs rsvg-convert (librsvg), magick (ImageMagick 7) and the
# Tauri CLI from node_modules (npm ci).
set -euo pipefail
cd "$(dirname "$0")/.."

for tool in rsvg-convert magick; do
  command -v "$tool" >/dev/null || { echo "icons: $tool not found" >&2; exit 1; }
done

out=src-tauri/icons
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# Linux and Windows show the icon as it is drawn: the tile fills the canvas.
npx tauri icon icon.svg -o "$tmp/full" >/dev/null
for f in 32x32.png 64x64.png 128x128.png 128x128@2x.png icon.png icon.ico; do
  cp "$tmp/full/$f" "$out/$f"
done

# macOS does not shape or pad an icon: by Apple's grid the tile is 824 px of a
# 1024 px canvas, over its own shadow. A tile that fills the canvas shows
# larger in the Dock than every icon beside it.
rsvg-convert -w 824 -h 824 icon.svg -o "$tmp/tile.png"
magick -size 1024x1024 xc:none \
  \( "$tmp/tile.png" -background black -shadow 35x12+0+0 \) -geometry +76+86 -composite \
  "$tmp/tile.png" -geometry +100+100 -composite "$tmp/mac.png"
npx tauri icon "$tmp/mac.png" -o "$tmp/mac" >/dev/null
cp "$tmp/mac/icon.icns" "$out/icon.icns"

echo "Wrote $out"
