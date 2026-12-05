-- Confirmed discovered roads are written into an overlay map file that the router and the
-- importer load on top of OpenStreetMap ("learned network"). These columns record that.
ALTER TABLE discovered_roads ADD COLUMN IF NOT EXISTS promoted_way_id BIGINT;
ALTER TABLE discovered_roads ADD COLUMN IF NOT EXISTS promoted_at TIMESTAMPTZ;

-- Show on the map whether a discovered road is already used for routing.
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
               extract(epoch FROM r.last_seen)::bigint AS last_seen
        FROM discovered_roads r
        WHERE r.geom && env_ll
          AND (z >= 11 OR r.status = 'confirmed')
    ) t
    WHERE t.geom IS NOT NULL;
    RETURN mvt;
END
$$ LANGUAGE plpgsql STABLE PARALLEL SAFE;
