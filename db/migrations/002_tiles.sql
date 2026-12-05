-- Vector tile functions served by Martin.
-- Feature ids are section ids so the website can recolour roads live via feature-state.

-- Road sections that have contributor data, with their stats.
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
               st.trips_24h,
               st.trips_7d,
               st.trips_30d,
               round(st.typical_kmh)::int          AS typical_kmh,
               round(st.freeflow_kmh)::int         AS freeflow_kmh,
               round(p.avg_kmh)::int               AS hour_kmh,
               st.condition,
               st.slow_cause,
               extract(epoch FROM st.last_seen)::bigint AS last_seen
        FROM road_sections s
        JOIN section_stats st ON st.section_id = s.id
        LEFT JOIN section_profile p ON p.section_id = s.id AND p.dow = d AND p.hour = h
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

COMMENT ON FUNCTION tiles_sections IS
'{"description":"Road sections with crowdsourced speed and usage stats","vector_layers":[{"id":"sections","fields":{"highway":"String","name":"String","trips_7d":"Number","typical_kmh":"Number","freeflow_kmh":"Number","hour_kmh":"Number","condition":"String","slow_cause":"String"}}]}';

-- Roads discovered by contributors that are not on the base map.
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
               extract(epoch FROM r.last_seen)::bigint AS last_seen
        FROM discovered_roads r
        WHERE r.geom && env_ll
          AND (z >= 11 OR r.status = 'confirmed')
    ) t
    WHERE t.geom IS NOT NULL;
    RETURN mvt;
END
$$ LANGUAGE plpgsql STABLE PARALLEL SAFE;

COMMENT ON FUNCTION tiles_discovered IS
'{"description":"Drivable paths found by contributors that are missing from the map","vector_layers":[{"id":"discovered","fields":{"status":"String","contributors":"Number","trips":"Number","avg_kmh":"Number","length_m":"Number"}}]}';
