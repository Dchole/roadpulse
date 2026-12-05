-- Periodic jobs run by the processor (only one instance at a time, via advisory lock).

ALTER TABLE section_stats ADD COLUMN IF NOT EXISTS touched_at TIMESTAMPTZ NOT NULL DEFAULT now();
CREATE INDEX IF NOT EXISTS section_stats_touched_idx ON section_stats (touched_at);

CREATE TABLE IF NOT EXISTS job_state (
    job       TEXT PRIMARY KEY,
    last_run  TIMESTAMPTZ NOT NULL
);

-- ---------------------------------------------------------------------------
-- Recompute stats + hour-of-week profile for sections that received data since
-- the last run. full_refresh = true recomputes every section seen in 30 days
-- (run hourly so 24h / 7d counters decay on quiet roads).
-- ---------------------------------------------------------------------------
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
               avg(o.speed_kmh)::real                                            AS typical,
               (percentile_cont(0.85) WITHIN GROUP (ORDER BY o.speed_kmh))::real AS ff,
               avg(o.speed_kmh) FILTER (WHERE extract(hour FROM o.time) >= 22
                                           OR extract(hour FROM o.time) < 5)::real AS offpeak,
               avg(o.roughness)::real                                            AS rough,
               max(o.time)                                                       AS last_seen
        FROM section_obs o
        JOIN _touched t USING (section_id)
        WHERE o.time > now() - INTERVAL '30 days'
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
      AND NOT EXISTS (SELECT 1 FROM section_obs o WHERE o.section_id = s.section_id AND o.time > now() - INTERVAL '30 days');

    -- Hour-of-week profile over 8 weeks.
    DELETE FROM section_profile p USING _touched t WHERE p.section_id = t.section_id;
    INSERT INTO section_profile (section_id, dow, hour, avg_kmh, trips)
    SELECT o.section_id,
           extract(dow FROM o.time)::smallint,
           extract(hour FROM o.time)::smallint,
           avg(o.speed_kmh)::real,
           count(*)::int
    FROM section_obs o
    JOIN _touched t USING (section_id)
    WHERE o.time > now() - INTERVAL '56 days'
    GROUP BY 1, 2, 3;

    INSERT INTO job_state (job, last_run) VALUES ('stats', started)
    ON CONFLICT (job) DO UPDATE SET last_run = EXCLUDED.last_run;
    RETURN n;
END
$$ LANGUAGE plpgsql;

-- ---------------------------------------------------------------------------
-- Cluster off-road fragments into discovered roads.
-- A fragment joins an existing discovered road when 60% of either line lies
-- within 25 m of the other. Fragments that mostly follow a known road are
-- GPS drift or matcher misses and are dropped.
-- ---------------------------------------------------------------------------
CREATE OR REPLACE FUNCTION discover_roads(batch int DEFAULT 2000)
RETURNS int AS $$
DECLARE
    f        record;
    best     record;
    on_known double precision;
    new_id   bigint;
    n        int := 0;
BEGIN
    FOR f IN SELECT * FROM offroad_fragments WHERE road_id IS NULL ORDER BY id LIMIT batch LOOP
        SELECT coalesce(ST_Length(ST_Intersection(f.geom,
                   ST_Union(ST_Buffer(s.geom::geography, 15)::geometry))::geography), 0)
        INTO on_known
        FROM road_sections s
        WHERE ST_DWithin(s.geom, f.geom, 0.00015)   -- index prefilter (~16 m)
          AND ST_DWithin(s.geom::geography, f.geom::geography, 15);

        IF on_known >= 0.7 * f.length_m THEN
            DELETE FROM offroad_fragments WHERE id = f.id;
            CONTINUE;
        END IF;

        SELECT r.id, r.length_m, r.trips,
               ST_Length(ST_Intersection(f.geom, ST_Buffer(r.geom::geography, 25)::geometry)::geography) / f.length_m AS cov_f,
               ST_Length(ST_Intersection(r.geom, ST_Buffer(f.geom::geography, 25)::geometry)::geography) / r.length_m AS cov_r
        INTO best
        FROM discovered_roads r
        WHERE ST_DWithin(r.geom, f.geom, 0.00025)   -- index prefilter (~27 m)
          AND ST_DWithin(r.geom::geography, f.geom::geography, 25)
        ORDER BY 4 DESC
        LIMIT 1;

        IF FOUND AND (best.cov_f >= 0.6 OR best.cov_r >= 0.6) THEN
            UPDATE offroad_fragments SET road_id = best.id WHERE id = f.id;
            INSERT INTO discovered_road_devices VALUES (best.id, f.device_key) ON CONFLICT DO NOTHING;
            UPDATE discovered_roads r SET
                trips        = r.trips + 1,
                contributors = (SELECT count(*) FROM discovered_road_devices d WHERE d.road_id = r.id),
                avg_kmh      = (coalesce(r.avg_kmh, f.avg_kmh) * r.trips + coalesce(f.avg_kmh, r.avg_kmh)) / (r.trips + 1),
                roughness    = CASE WHEN f.roughness IS NULL THEN r.roughness
                                    ELSE (coalesce(r.roughness, f.roughness) * r.trips + f.roughness) / (r.trips + 1) END,
                first_seen   = least(r.first_seen, f.observed_at),
                last_seen    = greatest(r.last_seen, f.observed_at),
                -- Keep the longest observed geometry of the same path.
                geom         = CASE WHEN f.length_m > r.length_m * 1.2 AND best.cov_r >= 0.6 THEN f.geom ELSE r.geom END,
                length_m     = CASE WHEN f.length_m > r.length_m * 1.2 AND best.cov_r >= 0.6 THEN f.length_m ELSE r.length_m END
            WHERE r.id = best.id;
            UPDATE discovered_roads
            SET status = CASE WHEN contributors >= 3 THEN 'confirmed' ELSE 'candidate' END
            WHERE id = best.id;
        ELSE
            INSERT INTO discovered_roads (geom, length_m, contributors, trips, avg_kmh, roughness, status, first_seen, last_seen)
            VALUES (f.geom, f.length_m, 1, 1, f.avg_kmh, f.roughness, 'candidate', f.observed_at, f.observed_at)
            RETURNING id INTO new_id;
            UPDATE offroad_fragments SET road_id = new_id WHERE id = f.id;
            INSERT INTO discovered_road_devices VALUES (new_id, f.device_key);
        END IF;
        n := n + 1;
    END LOOP;
    RETURN n;
END
$$ LANGUAGE plpgsql;
