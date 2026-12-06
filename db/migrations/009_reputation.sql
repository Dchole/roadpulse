-- Per-device reputation. Phones whose trips agree with other trips earn trust; phones whose
-- trips keep disagreeing (or keep being flagged) count for less, and once ignored their
-- readings stay out of road statistics and new-road confirmation until they agree again.
--
-- Keyed by the anonymous device key (salted one-way hash of the app's install ID). Only counts
-- are kept: no places, routes or trip times, and no link from a device to its trips.

CREATE TABLE IF NOT EXISTS device_trust (
    device_key  BIGINT PRIMARY KEY,
    agree       REAL    NOT NULL DEFAULT 0,   -- faded count of trips that agreed with others
    disagree    REAL    NOT NULL DEFAULT 0,   -- ...that disagreed, plus flags
    trips       INT     NOT NULL DEFAULT 0,
    compared    INT     NOT NULL DEFAULT 0,   -- trips there was anything to compare with
    flags       INT     NOT NULL DEFAULT 0,   -- vehicle didn't fit, impossible speeds
    weight      REAL    NOT NULL DEFAULT 0.4, -- how much its readings count, 0..1
    blocked     BOOLEAN NOT NULL DEFAULT false,
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Readings from ignored phones are kept (they are still compared, which is how a phone
-- recovers) but left out of statistics.
ALTER TABLE section_obs ADD COLUMN IF NOT EXISTS trusted BOOLEAN NOT NULL DEFAULT true;

-- The hourly rollup can't leave them out; the section panel reads section_obs directly now.
DROP MATERIALIZED VIEW IF EXISTS section_hourly;

CREATE OR REPLACE FUNCTION refresh_section_stats(full_refresh boolean DEFAULT false)
RETURNS int AS $$
DECLARE
    started  timestamptz := clock_timestamp();
    since    timestamptz;
    n        int;
BEGIN
    SELECT last_run INTO since FROM job_state WHERE job = 'stats';
    since := coalesce(since, '-infinity');

    CREATE TEMP TABLE _touched ON COMMIT DROP AS
    SELECT section_id FROM section_stats
    WHERE CASE WHEN full_refresh THEN last_seen > now() - INTERVAL '31 days' OR trips_30d > 0
               ELSE touched_at >= since END;
    GET DIAGNOSTICS n = ROW_COUNT;
    ALTER TABLE _touched ADD PRIMARY KEY (section_id);

    WITH agg AS (
        SELECT o.section_id,
               count(*) FILTER (WHERE o.time > now() - INTERVAL '24 hours')::int AS trips_24h,
               count(*) FILTER (WHERE o.time > now() - INTERVAL '7 days')::int   AS trips_7d,
               count(*)::int                                                     AS trips_30d,
               (percentile_cont(0.5) WITHIN GROUP (ORDER BY o.speed_kmh))::real  AS typical,
               (percentile_cont(0.85) WITHIN GROUP (ORDER BY o.speed_kmh))::real AS ff,
               (percentile_cont(0.5) WITHIN GROUP (ORDER BY o.speed_kmh)
                    FILTER (WHERE extract(hour FROM o.time) >= 22
                               OR extract(hour FROM o.time) < 5))::real          AS offpeak,
               avg(o.roughness)::real                                            AS rough,
               max(o.time)                                                       AS last_seen
        FROM section_obs o
        JOIN _touched t USING (section_id)
        WHERE o.time > now() - INTERVAL '30 days' AND o.trusted
        GROUP BY o.section_id
    )
    UPDATE section_stats s SET
        trips_24h    = a.trips_24h,
        trips_7d     = a.trips_7d,
        trips_30d    = a.trips_30d,
        typical_kmh  = a.typical,
        freeflow_kmh = a.ff,
        offpeak_kmh  = a.offpeak,
        roughness    = a.rough,
        last_seen    = greatest(s.last_seen, a.last_seen),
        condition    = CASE
            WHEN a.trips_30d < 3 THEN 'unknown'
            WHEN a.rough IS NOT NULL THEN
                CASE WHEN a.rough < 1.0 THEN 'good' WHEN a.rough < 2.0 THEN 'fair' ELSE 'poor' END
            WHEN a.ff >= 0.70 * r.expected_kmh THEN 'good'
            WHEN a.ff >= 0.45 * r.expected_kmh THEN 'fair'
            ELSE 'poor' END,
        -- Why is it slow?  'road' = slow even when clear (bad surface, steep, narrow);
        -- 'traffic' = clear at quiet times but slow on average.
        slow_cause   = CASE
            WHEN a.trips_30d < 5 THEN NULL
            WHEN coalesce(a.rough, 0) >= 1.8 OR (a.rough IS NULL AND a.ff < 0.45 * r.expected_kmh) THEN 'road'
            WHEN a.typical < 0.7 * a.ff THEN 'traffic'
            ELSE NULL END,
        updated_at   = now()
    FROM agg a
    JOIN road_sections r ON r.id = a.section_id
    WHERE s.section_id = a.section_id;

    -- Sections with nothing in 30 days.
    UPDATE section_stats s SET trips_24h = 0, trips_7d = 0, trips_30d = 0, updated_at = now()
    FROM _touched t
    WHERE s.section_id = t.section_id
      AND NOT EXISTS (SELECT 1 FROM section_obs o WHERE o.section_id = s.section_id AND o.time > now() - INTERVAL '30 days' AND o.trusted);

    -- Hour-of-week profile over 8 weeks.
    DELETE FROM section_profile p USING _touched t WHERE p.section_id = t.section_id;
    INSERT INTO section_profile (section_id, dow, hour, avg_kmh, trips)
    SELECT o.section_id,
           extract(dow FROM o.time)::smallint,
           extract(hour FROM o.time)::smallint,
           (percentile_cont(0.5) WITHIN GROUP (ORDER BY o.speed_kmh))::real,
           count(*)::int
    FROM section_obs o
    JOIN _touched t USING (section_id)
    WHERE o.time > now() - INTERVAL '56 days' AND o.trusted
    GROUP BY 1, 2, 3;

    INSERT INTO job_state (job, last_run) VALUES ('stats', started)
    ON CONFLICT (job) DO UPDATE SET last_run = EXCLUDED.last_run;
    RETURN n;
END
$$ LANGUAGE plpgsql;

-- A phone has just been found untrustworthy: take back what it contributed to discovered roads.
-- Roads only it drove disappear; others lose it as a contributor (and may drop back from
-- confirmed to candidate) and their vehicle mix is recounted.
CREATE OR REPLACE FUNCTION forget_device_roads(dk bigint)
RETURNS int AS $$
DECLARE
    roads bigint[];
BEGIN
    WITH d AS (DELETE FROM discovered_road_devices WHERE device_key = dk RETURNING road_id)
    SELECT coalesce(array_agg(DISTINCT road_id), '{}') INTO roads FROM d;
    DELETE FROM offroad_fragments WHERE device_key = dk;
    DELETE FROM discovered_roads r
    WHERE r.id = ANY(roads) AND NOT EXISTS (SELECT 1 FROM discovered_road_devices d WHERE d.road_id = r.id);
    UPDATE discovered_roads r SET
        contributors = (SELECT count(*) FROM discovered_road_devices d WHERE d.road_id = r.id)
    WHERE r.id = ANY(roads);
    UPDATE discovered_roads
    SET status = CASE WHEN contributors >= 3 THEN 'confirmed' ELSE 'candidate' END
    WHERE id = ANY(roads);
    PERFORM refresh_road_access(roads);
    RETURN cardinality(roads);
END
$$ LANGUAGE plpgsql;
