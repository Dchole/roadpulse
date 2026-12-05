-- Search: streets, towns and places by name, for the website's search box and directions.
-- The importer fills `places` and calls rebuild_search() after every import.

CREATE EXTENSION IF NOT EXISTS pg_trgm;
CREATE EXTENSION IF NOT EXISTS unaccent;

-- Lower case, accents removed, punctuation to spaces. Used for stored search text and for queries.
CREATE OR REPLACE FUNCTION rp_norm(t TEXT) RETURNS TEXT
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
    SELECT btrim(regexp_replace(lower(public.unaccent('public.unaccent'::regdictionary, coalesce(t, ''))), '[^[:alnum:]]+', ' ', 'g'))
$$;

-- Named places and points of interest from OpenStreetMap.
CREATE TABLE IF NOT EXISTS places (
    id    BIGINT PRIMARY KEY,           -- osm id * 2, +1 for ways
    name  TEXT     NOT NULL,
    alt   TEXT,                         -- other names, ';'-separated (short_name, alt_name, ...)
    kind  TEXT     NOT NULL,            -- city | town | village | ... | school | fuel | marketplace ...
    rank  SMALLINT NOT NULL,            -- 1 city, 2 town, 3 suburb/village, 4 neighbourhood, 5 hamlet, 6 point of interest
    geom  geometry(Point, 4326) NOT NULL
);
CREATE INDEX IF NOT EXISTS places_geom_idx ON places USING gist (geom);

-- Streets: named road sections grouped by name and closeness, so one search result is one street.
CREATE TABLE IF NOT EXISTS streets (
    id          INT PRIMARY KEY,
    name        TEXT     NOT NULL,
    highway     TEXT     NOT NULL,       -- most common road class along it (by length)
    section_ids BIGINT[] NOT NULL,
    length_m    REAL     NOT NULL,
    geom        geometry(MultiLineString, 4326) NOT NULL
);

CREATE TABLE IF NOT EXISTS search_items (
    id       BIGSERIAL PRIMARY KEY,
    kind     TEXT     NOT NULL,          -- street | place | poi
    ref_id   BIGINT   NOT NULL,          -- streets.id or places.id
    name     TEXT     NOT NULL,
    search   TEXT     NOT NULL,          -- rp_norm(name and other names)
    label    TEXT     NOT NULL,          -- road class or place kind
    context  TEXT,                       -- nearby suburb and town, e.g. "Tamso, Tarkwa"
    rank     SMALLINT NOT NULL,
    geom     geometry(Point, 4326) NOT NULL,
    bbox     REAL[]                       -- w, s, e, n (streets only)
);
CREATE INDEX IF NOT EXISTS search_items_trgm_idx ON search_items USING gin (search gin_trgm_ops);

CREATE OR REPLACE FUNCTION rebuild_search() RETURNS void LANGUAGE plpgsql AS $$
BEGIN
    TRUNCATE streets;
    INSERT INTO streets (id, name, highway, section_ids, length_m, geom)
    SELECT row_number() OVER (),
           (array_agg(name ORDER BY length_m DESC))[1],
           mode() WITHIN GROUP (ORDER BY highway),  -- sections are ~100 m, so the most common class covers the most length
           array_agg(id ORDER BY id),
           sum(length_m),
           ST_Multi(ST_CollectionExtract(ST_LineMerge(ST_Collect(geom)), 2))
    FROM (
        SELECT id, name, highway, length_m, geom, rp_norm(name) AS n,
               ST_ClusterDBSCAN(geom, eps := 0.003, minpoints := 1) OVER (PARTITION BY rp_norm(name)) AS cid
        FROM road_sections
        WHERE rp_norm(name) <> ''
    ) c
    GROUP BY n, cid;

    TRUNCATE search_items RESTART IDENTITY;

    -- Streets, with the nearest suburb or village and the nearest town for context.
    INSERT INTO search_items (kind, ref_id, name, search, label, context, rank, geom, bbox)
    SELECT 'street', s.id, s.name, rp_norm(s.name), s.highway, ctx.context, 5, pt.geom,
           ARRAY[ST_XMin(s.geom), ST_YMin(s.geom), ST_XMax(s.geom), ST_YMax(s.geom)]::real[]
    FROM streets s
    CROSS JOIN LATERAL (SELECT ST_ClosestPoint(s.geom, ST_Centroid(s.geom)) AS geom) pt
    CROSS JOIN LATERAL (
        SELECT nullif(concat_ws(', ', sub.name, CASE WHEN town.name IS DISTINCT FROM sub.name THEN town.name END), '') AS context
        FROM (SELECT 1) one
        LEFT JOIN LATERAL (SELECT name FROM places p WHERE p.rank BETWEEN 3 AND 4 AND ST_DWithin(p.geom, pt.geom, 0.03)
                           ORDER BY p.geom <-> pt.geom LIMIT 1) sub ON true
        LEFT JOIN LATERAL (SELECT name FROM places p WHERE p.rank <= 2 AND ST_DWithin(p.geom, pt.geom, 0.3)
                           ORDER BY p.geom <-> pt.geom LIMIT 1) town ON true
    ) ctx;

    -- Places and points of interest. Duplicates (same name within ~200 m, e.g. a building and its
    -- entrance node) are merged, keeping the more important kind.
    INSERT INTO search_items (kind, ref_id, name, search, label, context, rank, geom)
    SELECT CASE WHEN d.rank <= 5 THEN 'place' ELSE 'poi' END, d.id, d.name,
           rp_norm(d.name || coalesce(' ' || replace(d.alt, ';', ' '), '')), d.kind, ctx.context, d.rank, d.geom
    FROM (
        SELECT DISTINCT ON (rp_norm(name), ST_SnapToGrid(geom, 0.002)) *
        FROM places
        WHERE rp_norm(name) <> ''
        ORDER BY rp_norm(name), ST_SnapToGrid(geom, 0.002), rank, (kind = 'building')
    ) d
    CROSS JOIN LATERAL (
        SELECT nullif(concat_ws(', ', sub.name, CASE WHEN town.name IS DISTINCT FROM sub.name THEN town.name END), '') AS context
        FROM (SELECT 1) one
        LEFT JOIN LATERAL (SELECT name FROM places p WHERE d.rank >= 5 AND p.rank BETWEEN 3 AND 4 AND p.id <> d.id
                             AND ST_DWithin(p.geom, d.geom, 0.03) ORDER BY p.geom <-> d.geom LIMIT 1) sub ON true
        LEFT JOIN LATERAL (SELECT name FROM places p WHERE d.rank >= 3 AND p.rank <= 2 AND p.id <> d.id
                             AND ST_DWithin(p.geom, d.geom, 0.3) ORDER BY p.geom <-> d.geom LIMIT 1) town ON true
    ) ctx;

    ANALYZE streets;
    ANALYZE search_items;
END
$$;
