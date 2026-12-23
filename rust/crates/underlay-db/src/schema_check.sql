WITH tables AS (
    SELECT c.oid, c.relname::text AS name
    FROM pg_catalog.pg_class c
    JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname = $1 AND c.relkind IN ('r', 'p')
),
key_columns AS (
    SELECT
        i.indexrelid,
        string_agg(coalesce(a.attname::text, 'expression'), ', ' ORDER BY k.place) AS names
    FROM pg_catalog.pg_index i
    JOIN tables t ON t.oid = i.indrelid
    CROSS JOIN LATERAL unnest(i.indkey::int2[]) WITH ORDINALITY AS k (attnum, place)
    LEFT JOIN pg_catalog.pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum
    WHERE k.place <= i.indnkeyatts
    GROUP BY i.indexrelid
)
SELECT 'column ' || t.name || '.' || a.attname::text || ' '
    || pg_catalog.format_type(a.atttypid, a.atttypmod)
    || CASE WHEN a.attnotnull THEN ' not null' ELSE '' END
    || CASE
        WHEN a.attidentity <> '' THEN ' identity'
        WHEN a.atthasdef THEN ' default'
        ELSE ''
    END AS line
FROM tables t
JOIN pg_catalog.pg_attribute a ON a.attrelid = t.oid
WHERE a.attnum > 0 AND NOT a.attisdropped
UNION ALL
SELECT 'check ' || c.conname::text || ' on ' || t.name
FROM tables t
JOIN pg_catalog.pg_constraint c ON c.conrelid = t.oid
WHERE c.contype = 'c' AND c.convalidated
UNION ALL
SELECT 'foreign key ' || t.name || ' (' || (
        SELECT string_agg(a.attname::text, ', ' ORDER BY k.place)
        FROM unnest(c.conkey) WITH ORDINALITY AS k (attnum, place)
        JOIN pg_catalog.pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = k.attnum
    ) || ') to ' || rn.nspname::text || '.' || r.relname::text || ' (' || (
        SELECT string_agg(a.attname::text, ', ' ORDER BY k.place)
        FROM unnest(c.confkey) WITH ORDINALITY AS k (attnum, place)
        JOIN pg_catalog.pg_attribute a ON a.attrelid = c.confrelid AND a.attnum = k.attnum
    ) || ')' || CASE c.confdeltype
        WHEN 'r' THEN ' on delete restrict'
        WHEN 'c' THEN ' on delete cascade'
        WHEN 'n' THEN ' on delete set null'
        WHEN 'd' THEN ' on delete set default'
        ELSE ''
    END
FROM tables t
JOIN pg_catalog.pg_constraint c ON c.conrelid = t.oid
JOIN pg_catalog.pg_class r ON r.oid = c.confrelid
JOIN pg_catalog.pg_namespace rn ON rn.oid = r.relnamespace
WHERE c.contype = 'f' AND c.convalidated
UNION ALL
SELECT CASE
        WHEN i.indisprimary THEN 'primary key '
        WHEN i.indisunique THEN 'unique index '
        ELSE 'index '
    END || t.name || ' (' || k.names || ')'
    || CASE WHEN i.indpred IS NULL THEN '' ELSE ' partial' END
FROM tables t
JOIN pg_catalog.pg_index i ON i.indrelid = t.oid
JOIN key_columns k ON k.indexrelid = i.indexrelid
WHERE i.indisvalid
UNION ALL
SELECT 'trigger ' || g.tgname::text || ' on ' || t.name
FROM tables t
JOIN pg_catalog.pg_trigger g ON g.tgrelid = t.oid
WHERE NOT g.tgisinternal AND g.tgenabled IN ('O', 'A')
ORDER BY line
