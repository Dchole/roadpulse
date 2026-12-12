# RoadPulse Ghana

Crowdsourced, live road intelligence for Ghana. Drivers opt in to share trips; RoadPulse turns their GPS traces into:

- **Live traffic** on every road section (~100 m pieces), coloured by how fast traffic moves compared with the clear-road speed
- **Typical speed by hour and weekday** for each section
- **How busy** each road is (trips per day / week / month)
- **Road condition** from the phone's accelerometer (smooth / some bumps / very rough), and **why a road is slow**: traffic (fine when quiet) or the road itself (slow even when clear)
- **Roads missing from the map**: paths several different drivers have used that aren't on any map
- **Search and directions**: find any street, town or place, see what drivers measured along a whole street, and get routes timed with live and usual speeds (car or motorbike, now or at a chosen hour)
- **Data you can trust**: walking with sharing left on is dropped, the vehicle type is checked against how the trip moves, and each phone counts by how often its trips agree with everyone else's ([how](#keeping-the-data-clean))

No driver is ever shown on the map. Only the state of the roads.

![Live map of Accra](docs/map-accra.png)

| Road section details | Road not on the map |
|---|---|
| ![Section details](docs/section-details.png) | ![Discovered road](docs/discovered-road.png) |

| Search a street | Directions with traffic |
|---|---|
| ![Street search](docs/street-search.png) | ![Directions](docs/directions.png) |

Driver app:

<table>
<tr><th>Consent</th><th>Ready to share</th><th>Sharing a trip</th></tr>
<tr><td><img src="docs/android-consent.png" width="250" alt="Consent"></td><td><img src="docs/android-home.png" width="250" alt="Ready to share"></td><td><img src="docs/android-recording.png" width="250" alt="Sharing a trip"></td></tr>
<tr><th>Trip moves like a motorbike</th><th>Walked off with sharing on</th><th></th></tr>
<tr><td><img src="docs/android-vehicle-question.png" width="250" alt="Trip moves like a motorbike"></td><td><img src="docs/android-walked-off.png" width="250" alt="Walked off with sharing on"></td><td></td></tr>
</table>

## Architecture

```
Driver app ──protobuf batches (gzip)──► ingest (Rust/Axum) ──► NATS JetStream (durable, 16 shards)
                                                                      │
                                Valhalla map matching ◄──── processor (Rust)
                                                              │            │
                                           Valkey (live state)    PostgreSQL + PostGIS + TimescaleDB
                                                  │                         │
                                       NATS live.sections            Martin (vector tiles) ◄── Ghana basemap (PMTiles)
                                                  │                         │
                                     api (Rust/Axum, REST + WebSocket) ◄────┤
                                                  │                         │
                                       Website (Svelte + MapLibre) ◄────────┘
```

| Component | Path | What it does |
|---|---|---|
| Wire format | `proto/telemetry.proto` | Delta-encoded integer fixes, batched: small on mobile data |
| Importer | `backend/crates/importer` | Loads all drivable OSM roads in Ghana (160,000 km) as 1.65 M ~100 m sections in ~35 s |
| Ingest | `backend/crates/ingest` | Validates uploads, verifies device token (stateless HMAC), writes to JetStream with de-duplication |
| Processor | `backend/crates/processor` | Privacy trimming, map matching, per-section speeds, parking/pickup filtering, live state, off-road fragments, periodic stats |
| API | `backend/crates/api` | Public endpoints for the website, live WebSocket, partner API |
| Simulator | `backend/crates/simulator` | Fake drivers in 14 Ghanaian cities with rush hours, congestion hotspots, rough roads, passenger pickups and unmapped shortcuts |
| Basemap | `scripts/build-basemap.sh` | Builds Ghana's background map (streets, water, place names) as one 100 MB PMTiles file with Planetiler, plus its fonts and icons, so the website doesn't depend on an outside map service |
| Database | `db/migrations` | Schema, Timescale hypertable, stats, discovery and reputation functions, tile functions |
| Website | `web/` | Live map, three colour modes, road details with speed-by-hour chart, search, street details, directions |
| Driver app | `android/` | Android (Kotlin, Compose): opt-in trip sharing, on-phone privacy trimming, road roughness, stop on walking off, vehicle check, offline queue, upload. See [android/README.md](android/README.md) |

### How the data is processed

1. **Privacy.** The first and last 300 m of every trip are thrown away, so nobody can learn where a driver starts or ends (home, work). The Android app does this on the phone, so those fixes are never sent (batches say `trimmed_on_device`); the server trims batches from other clients. Device and trip IDs are stored only as salted one-way hashes. Daily contributor counts use HyperLogLog. The only per-device record is a reputation score (below): counts of trips that agreed or disagreed with others, with no places, routes or trip times and no link from a device to its trips. It is deleted after 6 months without trips.

   **Quiet roads.** On a road only one or two people use, anything public that changes when someone drives it (a live reading, a "last driven" time, a trip count going up by one) would tell a watcher when that person drove past. So:
   - Live speed on a stretch is shown only while 3 or more different drivers are on it (the processor doesn't publish it and the API doesn't serve it otherwise).
   - A road is *busy* with 5 or more different drivers in the past week. The processor counts them per road and day in Valkey HyperLogLogs (a count, not a list of phones), which expire after 8 days. Trips aren't linked to phones in the database, so this can't be counted there.
   - What the public sees of a road (website, tiles, streets, directions, route comparison, partner API) comes from a public copy of the stats. Busy roads are copied every minute; quiet roads once a day at 03:00 Ghana time. A road driven for the first time appears at the next nightly copy. Directions and route comparison use only readings from before a quiet road's last copy.
   - "Last driven" is given as a day, never a time, and only on busy roads. Today's trip count and the last-24-hours chart are for busy roads only.
   - Counts below 3 are hidden: today's trips, hours of the speed-by-hour charts, the map's usual speed for this hour, and trips per vehicle type in route comparison.
   - New roads appear only once 3 different drivers have used them (confirmed). They show the first and last day driven, not times, and the last day only from 5 drivers.
   - Not covered: someone faking GPS from several phones could make a quiet road look busy. Limits on registering new phones (not built yet) would make that harder.
2. **Map matching.** Valhalla snaps noisy GPS onto real roads. Points with no road within ~40 m are treated as off-road.
3. **Vehicle type.** The app sends car, motorbike, tricycle or van/truck with each trip. Every observation keeps it, so the data can show that cars (not only okadas) really use a road.
4. **Speeds.** Per section and trip, space-mean speed (distance / time), using GPS Doppler speed where available. A stop of more than 90 s (waiting for a passenger, parked) is removed, because it isn't traffic. Short stops (lights, jams) are kept.
5. **Live.** Each section's live speed is the median over trips in the last 15 minutes, shown only while 3 or more different drivers are on it (see Quiet roads above), each trip counted once with its latest reading (Valkey, atomic Lua script), pushed to websites over WebSocket. Each trip's reading is weighted by its phone's reputation. Cars, vans and tricycles set the speed when there are any; motorbikes, which filter past queues, only when there are no others, and their own speed is kept alongside. One trip can show a road is clear but not that it is slow (that one car may have stopped for a passenger): live slow traffic needs two trips, until then the usual speed for the hour is shown. Phones that haven't earned trust yet count together as one trip until their weights add up to 1, so two brand-new phones can't confirm a jam on their own.
6. **Stats** (every minute, only for changed sections): trips 24 h/7 d/30 d, typical speed (median, so one odd trip can't drag it), clear-road speed (85th percentile), night speed, roughness, condition, and slow cause. There's also an hour-of-week profile over 8 weeks.
7. **Discovered roads.** Off-road stretches of 150 m or more become fragments, if somewhere in them the trip averaged at least 20 km/h for 10 s (walking and cycling never do; a footpath walked with sharing on doesn't become a road). Shorter ones (down to 30 m) are kept when they leave one known road and join a different one, and the router's own way between those two points is at least 2.5× longer: that is a missing link, not GPS drift. Fragments that overlap by 60% or more within 25 m are merged. Once 3 different devices have driven one, it is marked **confirmed**. Until then it isn't shown publicly. A road only motorbikes and tricycles have used (fewer than 2 car or van trips) is marked **motorbike only**: the map says so, and the learned network tags it so that cars aren't routed down an okada path.
8. **Learned network.** `scripts/update-learned-network.sh` writes confirmed roads into an overlay map file (`data/valhalla/roadpulse-learned.osm.pbf`), with their ends attached to the nearest OSM junction node. Valhalla and the importer load it on top of the Ghana extract, so routing uses those roads and their speeds are measured like any other road. Run it nightly; restart the processor afterwards.

9. **Search.** The importer also loads named towns, villages, suburbs and places (schools, markets, stations, fuel, ...) from OpenStreetMap. Named road sections are grouped into streets (same name, within ~300 m of each other). One search table with trigram matching answers typed searches in a few milliseconds, tolerates typos, and ranks results by match, importance and distance from the map centre.
10. **Directions.** Valhalla proposes up to three routes, using learned roads too. Each is re-timed section by section: live speed if 3 or more drivers passed in the last 15 minutes, else the usual speed at that hour for that vehicle type, else the road-class speed. Routes are ordered by that time. Slow stretches are drawn in traffic colours.

### Keeping the data clean

Most bad data comes from honest mistakes, so the checks are about those:

- **Walking with sharing on** (after a taxi ride, or the phone carried into a market). The app stops the trip after a minute on foot (see the [driver app](android/README.md)). On the server, a stretch slower than 10 km/h is held until a minute after it and dropped if the minute before or after it looks like walking: footsteps heard on at least half the fixes, or, without footstep data, a steady 3–8 km/h pace with no stops and little variation (traffic stops and starts; people walk evenly).
- **The wrong vehicle picked** (a passenger in a trotro sharing as "car", a rider who left it on "car"). Three pieces of evidence: the phone's cornering check (motorbikes lean, cars don't), filtering through jams (going at least twice as fast as, and 10 km/h faster than, 2 or more other car trips crawling below 15 km/h on the same stretch, again and again), and impossible speeds (a "tricycle" holding over 70 km/h). If they clearly disagree with the label and the driver didn't confirm it in the app, the trip's readings stay in overall traffic but are kept out of per-vehicle figures, and its discovered stretches don't count as car evidence. Trotros and buses count as cars: they share the road and the speeds. This can't tell a passenger from the driver of the same vehicle; that doesn't matter for road speeds.
- **Odd trips.** Typical and hourly speeds are medians, so a few unusual trips (a breakdown, someone stopping to buy) don't move them.
- **Phones that keep getting it wrong** (a bad GPS, someone who always leaves it on "car" on a motorbike, someone faking jams). Every finished trip is compared, section by section, with other trips of the same kind of vehicle on the same sections within 10 minutes: it agrees when it is within a factor of 1.5 of their median, or both are near clear-road speed. Where nobody else passed, it is compared with the usual speed there at that hour of the week (or the 30-day typical speed if that hour has too few trips), which counts half (traffic varies from day to day), so phones on quiet roads can earn trust too. A trip that mostly agrees counts for the phone, one that mostly disagrees counts against it, and a vehicle mismatch or speeds over 160 km/h count against it too. Older trips fade a little with each new one.
  - New phones start at weight 0.4 and earn their way up to nearly 1. Live speeds are weighted medians.
  - A phone whose weight falls below 0.2, with at least 4 trips' worth of disagreement, is ignored: its readings stay out of live traffic, typical speeds, directions and new roads, and what it contributed to discovered roads is taken back. Its trips are still compared, so once it agrees again (weight 0.3) it is trusted again. In a simulated run of 60 phones over 4 days, the 6 faking jams (every trip reported 4 times slower) were each ignored after their 5th trip, and none of the 54 honest phones was (their weights ended at 0.77 to 0.92). An ignored phone needs about 3 good trips to come back.
  - Limits: a driver who resets the app's anonymous ID starts again as a new phone, which is why new phones start with little trust. Where only one phone ever drives, there's nothing to compare with until the road has a usual speed. Several fake phones driving together agree with each other, so comparison alone doesn't catch them; their low starting weight limits what they can do to live traffic, and rate limits on registering new phones (not built yet) would make that harder.

Ghana is on GMT all year, so UTC hours are local hours.

## Running it

Requirements: Docker and Java 21+ (for the basemap build). For development, also Rust (stable) and Node 22.

```bash
# 1. Ghana road data (≈135 MB)
mkdir -p data/valhalla
curl -o data/ghana-latest.osm.pbf https://download.openstreetmap.fr/extracts/africa/ghana-latest.osm.pbf
ln data/ghana-latest.osm.pbf data/valhalla/ghana-latest.osm.pbf
# Valhalla needs this file; inside some networks it can't download it itself:
curl -o data/valhalla/default_speeds.json https://raw.githubusercontent.com/OpenStreetMapSpeeds/schema/master/default_speeds.json

# 2. Background map: tiles, fonts and icons in data/basemap (~3 min, 4 GB of memory; downloads
#    ~1.3 GB of coastline and Natural Earth data the first time)
scripts/build-basemap.sh

# 3. Secrets
cp .env.example .env   # then edit every value

# 4. Start everything (first start builds Valhalla's routing graph, ~1 min)
docker compose up -d db nats valkey valhalla
docker compose run --rm importer        # load the road network
docker compose up -d                    # ingest, processor, api, martin, web
```

Open http://localhost:8088.

Re-run the importer whenever you want fresh OpenStreetMap roads. Stats for sections that still exist are kept. Rebuild the basemap from the same fresh extract (monthly is plenty), then `docker compose restart martin`.

The background map is served by RoadPulse itself: Martin serves the tiles from `data/basemap/basemap.pmtiles` at `/tiles/basemap/`, and nginx serves the fonts and icons from `data/basemap/public` at `/basemap/`. The style is OpenMapTiles' Positron, in `web/src/lib/basemap-style.json`. Map views don't send viewers' locations to any outside service. The tiles cover a box wider than Ghana so the sea and borders continue off-screen; roads and places outside Ghana aren't included.

### Development (services run natively)

The database runs the files in `db/migrations` on its first start. On an existing database, apply new ones with `docker compose exec -T db psql -U roadpulse -d roadpulse < db/migrations/NNN_name.sql`.

```bash
docker compose up -d db nats valkey valhalla martin   # run scripts/build-basemap.sh first for the background map
cd backend
cargo build --release
./target/release/importer ../data/ghana-latest.osm.pbf   # roads, places, search index (~2 min)
MAX_FIX_AGE_HOURS=400 ./target/release/ingest &      # accept old timestamps for backfill
./target/release/processor &
PARTNER_API_KEYS=dev-key ./target/release/api &

# Simulated drivers (DATABASE_URL lets it place unmapped shortcuts)
export DATABASE_URL=postgres://roadpulse:roadpulse@localhost:5433/roadpulse
./target/release/simulator backfill --drivers 150 --days 14   # history (--liars N: the first N fake jams)
./target/release/simulator live --drivers 300                 # real-time
./target/release/simulator scenario ../scenarios/umat-shooters.json   # one route test
../scripts/update-learned-network.sh                          # add confirmed roads to routing

cd ../web && npm install && npm run dev                       # http://localhost:5173
cd ../backend && cargo test                                   # unit tests
```

### Configuration

| Variable | Service | Default | Notes |
|---|---|---|---|
| `DEVICE_TOKEN_SECRET` | ingest | dev value | **Change in production.** Signs device tokens |
| `HASH_SALT` | processor | dev value | **Change in production, never rotate.** Anonymises IDs |
| `PARTNER_API_KEYS` | api | empty | Comma-separated keys for `/v1/partner/*` |
| `MAX_FIX_AGE_HOURS` | ingest | 24 | Oldest accepted GPS fix |
| `WORKERS` | processor | 16 | Concurrent trip workers |
| `JOB_INTERVAL_SECS` | processor | 60 | Stats / discovery job interval |
| `VITE_BASEMAP_STYLE` | web build | Own Ghana basemap | Any MapLibre style URL, e.g. `https://tiles.openfreemap.org/styles/positron` |

## API

### Driver app (ingest, port 8080)

| Method | Path | Body |
|---|---|---|
| POST | `/v1/devices/register` | `{"device_id": "<random install id>"}` → `{"token": "..."}` |
| POST | `/v1/telemetry` | `TelemetryBatch` protobuf, `Content-Encoding: gzip` optional, `Authorization: Bearer <token>` → `202` |

The app should batch fixes (one every 2–3 s, upload every ~30–60 s), mark the last batch `trip_end`, and retry with the same `seq` on failure. Duplicates are dropped. Set `trimmed_on_device` only if the app already removed the trip's start and end itself; otherwise the server does it.

### Public (api, port 8081; `/api` behind the web server)

| Path | Returns |
|---|---|
| `GET /v1/stats` | National counters |
| `GET /v1/sections/{id}` | Section info, stats, live speed, today's hourly profile, last 24 h. Counts below 3 are `null` and hours with fewer than 3 trips are left out; `last_driven_day` only on busy roads |
| `GET /v1/discovered/{id}` | A discovered road |
| `GET /v1/live?bbox=w,s,e,n` | Live speeds in a viewport |
| `WS /v1/live/ws` | Send `{"bbox":[w,s,e,n]}`, receive arrays of `{id, kmh, n, ts}`, only for stretches with 3 or more drivers on them |
| `GET /v1/search?q=...&near=lon,lat` | Streets, towns and places by name, nearest first among equals |
| `GET /v1/streets/{id}` | A whole street: geometry, live and usual speed, condition by length, today's hourly profile |
| `GET /v1/reverse?at=lon,lat` | Nearest named street and area (labels a point picked on the map) |
| `GET /v1/directions?from=lon,lat&to=lon,lat&vehicle=car\|motorbike&hour=8` | Up to 3 routes with ETA from drivers' speeds, traffic pieces and turn-by-turn steps. Without `hour`: leave now, with live traffic |
| `POST /v1/routes/compare` | Compare routes with crowdsourced data (below) |

`/v1/routes/compare` takes `{"routes":[{"name":"a","coordinates":[[lon,lat],...]}], "vehicle":1, "hour":8, "days":30}` (`vehicle` 0 = all, `hour` optional). For each route it returns the length, an ETA from observed speeds at that hour (falling back to all hours, then the road-class speed), how much of the route has data (`data_coverage`), and how many trips drove it, split by vehicle type (counts under 3 are left out; quiet roads count only up to their last nightly update).

Vector tiles (Martin, port 3000): `/sections/{z}/{x}/{y}`, `/discovered/{z}/{x}/{y}`.

### Partner (header `X-API-Key`)

| Path | Returns |
|---|---|
| `GET /v1/partner/roads?bbox=w,s,e,n&min_trips=1` | GeoJSON road sections with stats and live speed |
| `GET /v1/partner/discovered?bbox=w,s,e,n` | GeoJSON roads missing from the map |

## Route test: UMaT to Shooters, Tarkwa

Google sends cars 3.5 km south through Nsuta Junction. Locals drive 2.0 km past the UMaT gate and down Tamso Estate Road. Google uses that road only in two-wheeler mode. `scenarios/umat-shooters.json` simulates 14 days of drivers (55% cars, 45% motorbikes; 85% of car drivers take the local road). `/v1/routes/compare` then picks the local route from the data: about 7.5 min against 9.6 min at 8 am, with 461 car trips on it and 96 on Google's route. Directions from UMaT Library Road to Shooters choose the same road. All of these figures come from the simulation, not from real drivers.

![UMaT to Shooters](docs/umat-shooters.png)

## Capacity (measured here)

On a 4-core machine running everything at once, the processor handled about 7,000 GPS fixes per second end to end. Valhalla map matching was the main cost. At one fix every 3 s that is roughly 20,000 drivers sharing at the same time. To scale: run more Valhalla instances, and split the 16 telemetry shards across several processors.

## Not done yet

- Data quality: two phones in the same vehicle (driver and passenger both sharing) count as two trips; buses aren't a separate vehicle type
- Walking and lean detection are tuned on simulated sensor data; thresholds need checking against real phones on Ghanaian roads

- Driver app: not yet tried on a real phone or in traffic (this environment has no emulator; the app is tested with Robolectric). No iOS app. Release signing and a production server URL aren't set up
- Partner key management (keys are an env var for now), usage metering, rate limiting on ingest
- Search: places drawn as OSM multipolygon relations (some campuses and large sites) aren't indexed yet; road reference numbers (N1, N6) aren't searchable
- Admin/moderation tools for discovered roads (before they reach routing), and export of confirmed roads to OpenStreetMap
- Learned-network update without routing downtime (build tiles on a second Valhalla, then switch)
- Deployment: TLS, backups, monitoring

## Data sources and licences

Road network © OpenStreetMap contributors (ODbL). Basemap tiles built with Planetiler in the OpenMapTiles schema (© OpenMapTiles, CC-BY 4.0), Positron style by OpenMapTiles (BSD-3 / CC-BY 4.0), Noto Sans fonts (SIL OFL) and icons from OpenFreeMap's asset bundles. Coastline from osmdata.openstreetmap.de (ODbL), small-scale data from Natural Earth (public domain).
If you publish data derived from OSM roads, ODbL share-alike applies to that derived database.
