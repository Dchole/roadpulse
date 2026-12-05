-- Lock the fragments a discovery run takes, so overlapping runs cannot cluster the same
-- fragment twice (which created duplicate roads).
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
