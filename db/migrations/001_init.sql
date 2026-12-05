-- RoadPulse schema. Runs automatically on first start of the db container.
-- Ghana is on GMT (UTC+0) all year, so UTC hours are local hours.

CREATE EXTENSION IF NOT EXISTS postgis;
CREATE EXTENSION IF NOT EXISTS timescaledb;

-- ---------------------------------------------------------------------------
-- Road network: every drivable OSM way in Ghana, split into ~100 m sections.
-- id = way_id * 1000 + seq  (fits in a JS number, used as map feature id)
-- ---------------------------------------------------------------------------
CREATE TABLE road_sections (
    id            BIGINT PRIMARY KEY,
    way_id        BIGINT  NOT NULL,
    seq           INT     NOT NULL,
    highway       TEXT    NOT NULL,
    name          TEXT,
    surface       TEXT,
    oneway        BOOLEAN NOT NULL DEFAULT false,
    length_m      REAL    NOT NULL,
    expected_kmh  REAL    NOT NULL,        -- typical free-flow speed for this road class
    geom          geometry(LineString, 4326) NOT NULL
);
CREATE INDEX road_sections_geom_idx ON road_sections USING gist (geom);
CREATE INDEX road_sections_way_idx  ON road_sections (way_id);

-- ---------------------------------------------------------------------------
-- One row per (trip, section) traversal. Anonymous: trip_key is a salted hash.
-- ---------------------------------------------------------------------------
CREATE TABLE section_obs (
    time        TIMESTAMPTZ NOT NULL,
    section_id  BIGINT      NOT NULL,
    trip_key    BIGINT      NOT NULL,
    speed_kmh   REAL        NOT NULL,
    roughness   REAL,                       -- RMS vertical acceleration (m/s^2), null if unknown
    stopped_s   REAL        NOT NULL DEFAULT 0
);
SELECT create_hypertable('section_obs', by_range('time', INTERVAL '1 day'));
CREATE INDEX section_obs_section_time_idx ON section_obs (section_id, time DESC);
ALTER TABLE section_obs SET (
    timescaledb.compress,
    timescaledb.compress_segmentby = 'section_id',
    timescaledb.compress_orderby   = 'time DESC'
);
SELECT add_compression_policy('section_obs', INTERVAL '7 days');
SELECT add_retention_policy('section_obs', INTERVAL '400 days');

-- Hourly rollup, maintained by TimescaleDB.
CREATE MATERIALIZED VIEW section_hourly
WITH (timescaledb.continuous, timescaledb.materialized_only = false) AS
SELECT section_id,
       time_bucket(INTERVAL '1 hour', time) AS bucket,
       count(*)::int                         AS trips,
       avg(speed_kmh)::real                  AS avg_kmh,
       avg(roughness)::real                  AS roughness,
       avg(stopped_s)::real                  AS stopped_s
FROM section_obs
GROUP BY section_id, bucket
WITH NO DATA;
SELECT add_continuous_aggregate_policy('section_hourly',
    start_offset      => INTERVAL '3 days',
    end_offset        => INTERVAL '1 hour',
    schedule_interval => INTERVAL '5 minutes');

-- ---------------------------------------------------------------------------
-- Derived per-section statistics (refreshed by the processor every few minutes).
-- ---------------------------------------------------------------------------
CREATE TABLE section_stats (
    section_id    BIGINT PRIMARY KEY REFERENCES road_sections (id) ON DELETE CASCADE,
    trips_24h     INT  NOT NULL DEFAULT 0,
    trips_7d      INT  NOT NULL DEFAULT 0,
    trips_30d     INT  NOT NULL DEFAULT 0,
    typical_kmh   REAL,                     -- average speed over 30 days
    freeflow_kmh  REAL,                     -- speed when the road is clear (85th pct of hourly averages)
    offpeak_kmh   REAL,                     -- average speed 22:00-05:00, when traffic is light
    roughness     REAL,
    condition     TEXT NOT NULL DEFAULT 'unknown',  -- good | fair | poor | unknown
    slow_cause    TEXT,                     -- traffic | road | null
    last_seen     TIMESTAMPTZ,
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Typical speed by day of week (0 = Sunday) and hour, over the last 8 weeks.
CREATE TABLE section_profile (
    section_id  BIGINT   NOT NULL,
    dow         SMALLINT NOT NULL,
    hour        SMALLINT NOT NULL,
    avg_kmh     REAL     NOT NULL,
    trips       INT      NOT NULL,
    PRIMARY KEY (section_id, dow, hour)
);

-- ---------------------------------------------------------------------------
-- Driving that does not match any known road: raw fragments and clustered
-- "discovered roads". A road is confirmed once 3+ different contributors drove it.
-- ---------------------------------------------------------------------------
CREATE TABLE discovered_roads (
    id            BIGSERIAL PRIMARY KEY,
    geom          geometry(LineString, 4326) NOT NULL,
    length_m      REAL NOT NULL,
    contributors  INT  NOT NULL DEFAULT 1,
    trips         INT  NOT NULL DEFAULT 1,
    avg_kmh       REAL,
    roughness     REAL,
    status        TEXT NOT NULL DEFAULT 'candidate',   -- candidate | confirmed
    first_seen    TIMESTAMPTZ NOT NULL,
    last_seen     TIMESTAMPTZ NOT NULL
);
CREATE INDEX discovered_roads_geom_idx ON discovered_roads USING gist (geom);

CREATE TABLE offroad_fragments (
    id           BIGSERIAL PRIMARY KEY,
    trip_key     BIGINT NOT NULL,
    device_key   BIGINT NOT NULL,
    observed_at  TIMESTAMPTZ NOT NULL,
    avg_kmh      REAL,
    roughness    REAL,
    length_m     REAL NOT NULL,
    road_id      BIGINT REFERENCES discovered_roads (id) ON DELETE SET NULL,
    geom         geometry(LineString, 4326) NOT NULL
);
CREATE INDEX offroad_fragments_geom_idx ON offroad_fragments USING gist (geom);
CREATE INDEX offroad_fragments_unassigned_idx ON offroad_fragments (id) WHERE road_id IS NULL;

-- Contributor counts are kept per road without storing who drove it.
CREATE TABLE discovered_road_devices (
    road_id     BIGINT NOT NULL REFERENCES discovered_roads (id) ON DELETE CASCADE,
    device_key  BIGINT NOT NULL,
    PRIMARY KEY (road_id, device_key)
);

-- Daily national counters for the public dashboard.
CREATE TABLE daily_activity (
    day          DATE PRIMARY KEY,
    trips        INT    NOT NULL DEFAULT 0,
    km_driven    REAL   NOT NULL DEFAULT 0,
    devices      INT    NOT NULL DEFAULT 0
);
