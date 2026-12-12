-- Quiet-road protection. On a road only one or two people use, anything public that changes
-- the moment someone drives it tells a watcher when that person drove past. So:
--
-- * What the public sees of a road comes from section_public / section_profile_public, not
--   from the live tables. Busy roads (5+ different drivers in the past week, counted by the
--   processor) are copied there every minute; quiet roads once a day, at 03:00 Ghana time.
--   A road nobody had driven before appears at the next daily copy, not the minute it is driven.
-- * Map tiles don't say when a road was last driven, and hide today's trip count and the
--   usual speed at this hour below 3 trips.
-- * New roads appear only once confirmed (3 different drivers).
--
-- Live speeds are held back separately, in the processor and API, until 3 different drivers
-- are on a stretch at once.

CREATE TABLE IF NOT EXISTS section_public (
    section_id    BIGINT PRIMARY KEY REFERENCES road_sections (id) ON DELETE CASCADE,
    trips_24h     INT,                      -- busy roads only
    trips_7d      INT  NOT NULL DEFAULT 0,
    trips_30d     INT  NOT NULL DEFAULT 0,
    typical_kmh   REAL,
    freeflow_kmh  REAL,
    offpeak_kmh   REAL,
    roughness     REAL,
    condition     TEXT NOT NULL DEFAULT 'unknown',
    slow_cause    TEXT,
    last_seen     TIMESTAMPTZ,              -- busy roads only
    busy          BOOLEAN NOT NULL DEFAULT false,
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS section_profile_public (
    section_id  BIGINT   NOT NULL,
    dow         SMALLINT NOT NULL,
    hour        SMALLINT NOT NULL,
    avg_kmh     REAL     NOT NULL,
    trips       INT      NOT NULL,
    PRIMARY KEY (section_id, dow, hour)
);

-- Copy the given sections' current stats and speed profiles to the public tables.
-- `busy` says, per section, whether 5+ different drivers used it in the past week.
CREATE OR REPLACE FUNCTION publish_sections(ids bigint[], busy boolean[])
RETURNS int AS $$
DECLARE
    n int;
BEGIN
    INSERT INTO section_public (section_id, trips_24h, trips_7d, trips_30d, typical_kmh, freeflow_kmh,
                                offpeak_kmh, roughness, condition, slow_cause, last_seen, busy, updated_at)
    SELECT s.section_id, CASE WHEN u.busy THEN s.trips_24h END, s.trips_7d, s.trips_30d, s.typical_kmh,
           s.freeflow_kmh, s.offpeak_kmh, s.roughness, s.condition, s.slow_cause,
           CASE WHEN u.busy THEN s.last_seen END, u.busy, now()
    FROM unnest(ids, busy) AS u(id, busy)
    JOIN section_stats s ON s.section_id = u.id
    ON CONFLICT (section_id) DO UPDATE SET
        trips_24h = EXCLUDED.trips_24h, trips_7d = EXCLUDED.trips_7d, trips_30d = EXCLUDED.trips_30d,
        typical_kmh = EXCLUDED.typical_kmh, freeflow_kmh = EXCLUDED.freeflow_kmh,
        offpeak_kmh = EXCLUDED.offpeak_kmh, roughness = EXCLUDED.roughness,
        condition = EXCLUDED.condition, slow_cause = EXCLUDED.slow_cause,
        last_seen = EXCLUDED.last_seen, busy = EXCLUDED.busy, updated_at = EXCLUDED.updated_at;
    GET DIAGNOSTICS n = ROW_COUNT;

    DELETE FROM section_profile_public p USING unnest(ids) AS u(id) WHERE p.section_id = u.id;
    INSERT INTO section_profile_public (section_id, dow, hour, avg_kmh, trips)
    SELECT p.section_id, p.dow, p.hour, p.avg_kmh, p.trips
    FROM section_profile p JOIN unnest(ids) AS u(id) ON p.section_id = u.id;
    RETURN n;
END
$$ LANGUAGE plpgsql;

-- First run: start from what is there now, every road as quiet until the processor has
-- counted its drivers.
INSERT INTO section_public (section_id, trips_7d, trips_30d, typical_kmh, freeflow_kmh, offpeak_kmh,
                            roughness, condition, slow_cause)
SELECT section_id, trips_7d, trips_30d, typical_kmh, freeflow_kmh, offpeak_kmh, roughness, condition, slow_cause
FROM section_stats
ON CONFLICT (section_id) DO NOTHING;
INSERT INTO section_profile_public SELECT section_id, dow, hour, avg_kmh, trips FROM section_profile
ON CONFLICT DO NOTHING;

CREATE OR REPLACE FUNCTION tiles_sections(z integer, x integer, y integer)
RETURNS bytea AS $$
DECLARE
    env     geometry := ST_TileEnvelope(z, x, y);
    env_ll  geometry := ST_Transform(ST_TileEnvelope(z, x, y, margin => 0.02), 4326);
    h       smallint := extract(hour FROM now() AT TIME ZONE 'UTC');
    d       smallint := extract(dow  FROM now() AT TIME ZONE 'UTC');
    mvt     bytea;
BEGIN
    SELECT ST_AsMVT(t, 'sections', 4096, 'geom', 'id') INTO mvt
    FROM (
        SELECT s.id,
               ST_AsMVTGeom(ST_Transform(s.geom, 3857), env, 4096, 64, true) AS geom,
               s.highway,
               s.name,
               s.expected_kmh::int                 AS expected_kmh,
               -- hidden below 3 so a count going 0 -> 1 doesn't announce one driver
               CASE WHEN st.trips_24h >= 3 THEN st.trips_24h END AS trips_24h,
               st.trips_7d,
               st.trips_30d,
               round(st.typical_kmh)::int          AS typical_kmh,
               round(st.freeflow_kmh)::int         AS freeflow_kmh,
               CASE WHEN p.trips >= 3 THEN round(p.avg_kmh)::int END AS hour_kmh,
               st.condition,
               st.slow_cause
        FROM road_sections s
        JOIN section_public st ON st.section_id = s.id
        LEFT JOIN section_profile_public p ON p.section_id = s.id AND p.dow = d AND p.hour = h
        WHERE s.geom && env_ll
          AND (
                z >= 12
             OR (z >= 9 AND (s.highway IN ('motorway','trunk','primary','secondary','tertiary') OR st.trips_7d >= 5))
             OR s.highway IN ('motorway','trunk','primary')
             OR st.trips_7d >= 50
          )
    ) t
    WHERE t.geom IS NOT NULL;
    RETURN mvt;
END
$$ LANGUAGE plpgsql STABLE PARALLEL SAFE;

CREATE OR REPLACE FUNCTION tiles_discovered(z integer, x integer, y integer)
RETURNS bytea AS $$
DECLARE
    env     geometry := ST_TileEnvelope(z, x, y);
    env_ll  geometry := ST_Transform(ST_TileEnvelope(z, x, y, margin => 0.02), 4326);
    mvt     bytea;
BEGIN
    SELECT ST_AsMVT(t, 'discovered', 4096, 'geom', 'id') INTO mvt
    FROM (
        SELECT r.id,
               -- Smooth GPS jitter (~3 m) so the path draws cleanly.
               ST_AsMVTGeom(ST_Transform(ST_SimplifyPreserveTopology(ST_ChaikinSmoothing(ST_SimplifyPreserveTopology(r.geom, 0.00003), 2), 0.00001), 3857), env, 4096, 64, true) AS geom,
               r.status,
               r.contributors,
               r.trips,
               round(r.avg_kmh)::int AS avg_kmh,
               round(r.length_m)::int AS length_m,
               r.roughness,
               (r.promoted_at IS NOT NULL) AS routable,
               r.access
        FROM discovered_roads r
        WHERE r.geom && env_ll
          AND r.status = 'confirmed'
    ) t
    WHERE t.geom IS NOT NULL;
    RETURN mvt;
END
$$ LANGUAGE plpgsql STABLE PARALLEL SAFE;
