#!/usr/bin/env bash
# Builds RoadPulse's own background map for Ghana (streets, water, land use, place names), so
# the website doesn't depend on an outside map service and viewers' map requests stay with us.
#
#   scripts/build-basemap.sh [path/to/ghana-latest.osm.pbf]
#
# Tiles use the OpenMapTiles schema (the same as OpenFreeMap's), so the Positron style in
# web/src/lib/basemap-style.json fits them unchanged.
#
# Output, in data/basemap/:
#   basemap.pmtiles   map tiles, served by Martin at /tiles/basemap/{z}/{x}/{y}
#   public/fonts/     label fonts (Noto Sans), served by nginx at /basemap/fonts/
#   public/sprites/   map icons, served by nginx at /basemap/sprites/
# Working files (Planetiler, coastline and Natural Earth downloads) go in data/basemap/build/.
#
# Needs Java 21 or newer and about 4 GB of memory; Ghana takes a few minutes, most of it
# downloading the coastline (once). Run it monthly with a fresh OSM extract to pick up map
# changes, then restart Martin so it opens the new file:  docker compose restart martin
set -euo pipefail
cd "$(dirname "$0")/.."

PBF="${1:-data/ghana-latest.osm.pbf}"
OUT=data/basemap
WORK=$OUT/build
# 0.10.2 is the last Planetiler release that runs on Java 21 (later ones need Java 25).
PLANETILER_VERSION=0.10.2
JAR=$WORK/planetiler-$PLANETILER_VERSION.jar
# Wider than Ghana, so the sea, coastline and borders don't stop at the edge of the OSM extract
# when the whole country is on a wide screen. Roads and places are Ghana's only.
BOUNDS=-12,-1,10,17

[ -f "$PBF" ] || { echo "OSM extract not found: $PBF" >&2; exit 1; }
mkdir -p "$WORK/sources" "$OUT/public"

if [ ! -f "$JAR" ]; then
  echo "Downloading Planetiler $PLANETILER_VERSION"
  curl -fsSL -o "$JAR.part" "https://github.com/onthegomap/planetiler/releases/download/v$PLANETILER_VERSION/planetiler.jar"
  mv "$JAR.part" "$JAR"
fi

echo "Building map tiles from $PBF"
# --download fetches the coastline, Natural Earth and lake label files only if they're missing.
java -Xmx4g -jar "$JAR" \
  --download \
  --osm-path="$PBF" \
  --bounds="$BOUNDS" \
  --water-polygons-path="$WORK/sources/water-polygons-split-3857.zip" \
  --natural-earth-path="$WORK/sources/natural_earth_vector.sqlite.zip" \
  --lake-centerlines-path="$WORK/sources/lake_centerline.shp.zip" \
  --tmpdir="$WORK/tmp" \
  --output="$WORK/basemap.pmtiles" \
  --force > "$WORK/planetiler.log" 2>&1 || { tail -30 "$WORK/planetiler.log" >&2; exit 1; }
rm -rf "$WORK/tmp"
# Replace the served file in one step, so Martin never sees a half-written one.
mv "$WORK/basemap.pmtiles" "$OUT/basemap.pmtiles"

# Fonts and icons the style uses, from OpenFreeMap's asset bundles (Noto Sans: SIL Open Font
# Licence; icons: OpenMapTiles, CC-BY 4.0). They rarely change, so only fetched once.
if [ ! -d "$OUT/public/fonts/Noto Sans Regular" ]; then
  echo "Downloading fonts"
  rm -rf "$WORK/ofm"
  curl -fsSL https://assets.openfreemap.com/fonts/ofm.tar.gz | tar xz -C "$WORK"
  rm -rf "$OUT/public/fonts"
  mv "$WORK/ofm" "$OUT/public/fonts"
fi
if [ ! -f "$OUT/public/sprites/ofm.json" ]; then
  echo "Downloading map icons"
  rm -rf "$WORK/ofm_f384"
  curl -fsSL https://assets.openfreemap.com/sprites/ofm_f384.tar.gz | tar xz -C "$WORK"
  rm -rf "$OUT/public/sprites"
  mv "$WORK/ofm_f384" "$OUT/public/sprites"
fi

echo "Done: $(du -h "$OUT/basemap.pmtiles" | cut -f1) of tiles in $OUT/basemap.pmtiles"
