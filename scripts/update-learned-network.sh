#!/usr/bin/env bash
# Adds confirmed discovered roads to the routable network:
#   1. learned-network: confirmed roads -> data/valhalla/roadpulse-learned.osm.pbf (connected to OSM)
#   2. Valhalla: rebuild routing tiles from the Ghana extract + that overlay, swap the tile archive
#   3. importer: reload road sections (so the new roads get speeds and stats like any other road)
# Run from the repo root, e.g. nightly. Takes ~2 minutes for Ghana; routing is briefly restarted.
set -euo pipefail
cd "$(dirname "$0")/.."
BIN=${BIN:-backend/target/release}
BASE=data/valhalla/ghana-latest.osm.pbf
OVERLAY=data/valhalla/roadpulse-learned.osm.pbf

"$BIN/learned-network" "$BASE" "$OVERLAY"

# Build into the tile directory, write the archive under a new name, then rename it into place:
# the running server keeps its open archive until it restarts.
docker compose exec -T valhalla bash -c '
  set -e
  valhalla_build_tiles -c /custom_files/valhalla.json /custom_files/ghana-latest.osm.pbf /custom_files/roadpulse-learned.osm.pbf
  python3 -c "import json; c=json.load(open(\"/custom_files/valhalla.json\")); c[\"mjolnir\"][\"tile_extract\"]=\"/custom_files/valhalla_tiles.tar.new\"; json.dump(c,open(\"/tmp/extract.json\",\"w\"))"
  valhalla_build_extract -c /tmp/extract.json -v --overwrite
  mv /custom_files/valhalla_tiles.tar.new /custom_files/valhalla_tiles.tar
' 2>&1 | grep -E "ERROR|Finished with|tile count|Done" || true
docker compose restart valhalla
until curl -sf localhost:8002/status >/dev/null; do sleep 2; done

"$BIN/importer" "$BASE" "$OVERLAY"
echo "Learned network updated. Restart the processor to load the new road sections."
