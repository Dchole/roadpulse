-- Data quality: medians instead of averages, and discovered roads that remember which kinds
-- of vehicle use them.

-- Typical, off-peak and hour-of-week speeds are medians: one odd trip (someone walking, a
-- vehicle that stopped for a passenger) can't pull them down the way it pulls an average.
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
           (percentile_cont(0.5) WITHIN GROUP (ORDER BY o.speed_kmh))::real,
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

-- Which vehicles use a discovered road. Okadas and tricycles take paths that cars can't fit
-- through, so a road only they have used is offered to motorbike routing only, until at least
-- two different cars or vans have driven it too. Counted from the fragments, so it can be
-- recomputed when a trip's vehicle turns out to be wrong (its fragments become vehicle 0).
ALTER TABLE discovered_roads ADD COLUMN IF NOT EXISTS car_contributors   INT  NOT NULL DEFAULT 0;
ALTER TABLE discovered_roads ADD COLUMN IF NOT EXISTS small_contributors INT  NOT NULL DEFAULT 0;
-- all | motorbike
ALTER TABLE discovered_roads ADD COLUMN IF NOT EXISTS access             TEXT NOT NULL DEFAULT 'all';
CREATE INDEX IF NOT EXISTS offroad_fragments_trip_idx ON offroad_fragments (trip_key);
CREATE INDEX IF NOT EXISTS offroad_fragments_road_idx ON offroad_fragments (road_id);

CREATE OR REPLACE FUNCTION refresh_road_access(ids bigint[])
RETURNS int AS $$
DECLARE
    n int;
BEGIN
    WITH c AS (
        SELECT r.id,
               count(DISTINCT f.device_key) FILTER (WHERE f.vehicle IN (1, 4)) AS cars,
               count(DISTINCT f.device_key) FILTER (WHERE f.vehicle IN (2, 3)) AS small
        FROM discovered_roads r
        LEFT JOIN offroad_fragments f ON f.road_id = r.id
        WHERE r.id = ANY(ids)
        GROUP BY r.id
    )
    UPDATE discovered_roads r SET
        car_contributors   = c.cars,
        small_contributors = c.small,
        access             = CASE WHEN c.cars >= 2 OR c.small = 0 THEN 'all' ELSE 'motorbike' END
    FROM c WHERE r.id = c.id;
    GET DIAGNOSTICS n = ROW_COUNT;
    RETURN n;
END
$$ LANGUAGE plpgsql;

CREATE OR REPLACE FUNCTION discover_roads(batch int DEFAULT 2000)
RETURNS int AS $$
DECLARE
    f        record;
    best     record;
    on_known double precision;
    new_id   bigint;
    n        int := 0;
BEGIN
    FOR f IN SELECT * FROM offroad_fragments WHERE road_id IS NULL ORDER BY id LIMIT batch FOR UPDATE SKIP LOCKED LOOP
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
            PERFORM refresh_road_access(ARRAY[best.id]);
        ELSE
            INSERT INTO discovered_roads (geom, length_m, contributors, trips, avg_kmh, roughness, status, first_seen, last_seen)
            VALUES (f.geom, f.length_m, 1, 1, f.avg_kmh, f.roughness, 'candidate', f.observed_at, f.observed_at)
            RETURNING id INTO new_id;
            UPDATE offroad_fragments SET road_id = new_id WHERE id = f.id;
            INSERT INTO discovered_road_devices VALUES (new_id, f.device_key);
            PERFORM refresh_road_access(ARRAY[new_id]);
        END IF;
        n := n + 1;
    END LOOP;
    RETURN n;
END
$$ LANGUAGE plpgsql;

-- The map shows whether a discovered road is so far used only by motorbikes and tricycles.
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
               r.access,
               extract(epoch FROM r.last_seen)::bigint AS last_seen
        FROM discovered_roads r
        WHERE r.geom && env_ll
          AND (z >= 11 OR r.status = 'confirmed')
    ) t
    WHERE t.geom IS NOT NULL;
    RETURN mvt;
END
$$ LANGUAGE plpgsql STABLE PARALLEL SAFE;

SELECT refresh_road_access(array_agg(id)) FROM discovered_roads;
