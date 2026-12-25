//! SQL templates of `DuckDBGenerator`, verbatim from sqlglot.

// py: generators/duckdb.py::DuckDBGenerator.BITMAP_CONSTRUCT_AGG_TEMPLATE
pub(super) const BITMAP_CONSTRUCT_AGG_TEMPLATE: &str = r#"SELECT CASE
    WHEN l IS NULL OR LENGTH(l) = 0 THEN NULL
    WHEN LENGTH(l) != LENGTH(LIST_FILTER(l, __v -> __v BETWEEN 0 AND 32767)) THEN NULL
    WHEN LENGTH(l) < 5 THEN UNHEX(PRINTF('%04X', LENGTH(l)) || h || REPEAT('00', GREATEST(0, 4 - LENGTH(l)) * 2))
    ELSE UNHEX('08000000000000000000' || h)
END
FROM (
    SELECT l, COALESCE(LIST_REDUCE(
        LIST_TRANSFORM(l, __x -> PRINTF('%02X%02X', CAST(__x AS INT) & 255, (CAST(__x AS INT) >> 8) & 255)),
        (__a, __b) -> __a || __b, ''
    ), '') AS h
    FROM (SELECT LIST_SORT(LIST_DISTINCT(LIST(:arg) FILTER(NOT :arg IS NULL))) AS l)
)"#;

// py: generators/duckdb.py::DuckDBGenerator.MINHASH_TEMPLATE
pub(super) const MINHASH_TEMPLATE: &str = r#"SELECT JSON_OBJECT('state', LIST(min_h ORDER BY seed), 'type', 'minhash', 'version', 1)
FROM (
    SELECT seed, LIST_MIN(LIST_TRANSFORM(vals, __v -> HASH(CAST(__v AS VARCHAR) || CAST(seed AS VARCHAR)))) AS min_h
    FROM (SELECT LIST(:expr) AS vals), RANGE(0, :k) AS t(seed)
)"#;

// py: generators/duckdb.py::DuckDBGenerator.MINHASH_COMBINE_TEMPLATE
pub(super) const MINHASH_COMBINE_TEMPLATE: &str = r#"SELECT JSON_OBJECT('state', LIST(min_h ORDER BY idx), 'type', 'minhash', 'version', 1)
FROM (
    SELECT
        pos AS idx,
        MIN(val) AS min_h
    FROM
        UNNEST(LIST(:expr)) AS _(sig),
        UNNEST(CAST(sig -> 'state' AS UBIGINT[])) WITH ORDINALITY AS t(val, pos)
    GROUP BY pos
)"#;

// py: generators/duckdb.py::DuckDBGenerator.APPROXIMATE_SIMILARITY_TEMPLATE
pub(super) const APPROXIMATE_SIMILARITY_TEMPLATE: &str = r#"SELECT CAST(SUM(CASE WHEN num_distinct = 1 THEN 1 ELSE 0 END) AS DOUBLE) / COUNT(*)
FROM (
    SELECT pos, COUNT(DISTINCT h) AS num_distinct
    FROM (
        SELECT h, pos
        FROM UNNEST(LIST(:expr)) AS _(sig),
             UNNEST(CAST(sig -> 'state' AS UBIGINT[])) WITH ORDINALITY AS s(h, pos)
    )
    GROUP BY pos
)"#;

// py: generators/duckdb.py::DuckDBGenerator.ARRAYS_ZIP_TEMPLATE
pub(super) const ARRAYS_ZIP_TEMPLATE: &str = r#"CASE WHEN :null_check THEN NULL
WHEN :all_empty_check THEN [:empty_struct]
ELSE LIST_TRANSFORM(RANGE(0, :max_len), __i -> :transform_struct)
END"#;

// py: generators/duckdb.py::DuckDBGenerator.UUID_V5_TEMPLATE
pub(super) const UUID_V5_TEMPLATE: &str = r#"(SELECT
    LOWER(
        SUBSTR(h, 1, 8) || '-' ||
        SUBSTR(h, 9, 4) || '-' ||
        '5' || SUBSTR(h, 14, 3) || '-' ||
        PRINTF('%02x', CAST('0x' || SUBSTR(h, 17, 2) AS INT) & 63 | 128) || SUBSTR(h, 19, 2) || '-' ||
        SUBSTR(h, 21, 12)
    )
FROM (
    SELECT SUBSTR(SHA1(UNHEX(REPLACE(:namespace, '-', '')) || ENCODE(:name, 'utf8')), 1, 32) AS h
))"#;

// py: generators/duckdb.py::DuckDBGenerator.STRTOK_TEMPLATE
pub(super) const STRTOK_TEMPLATE: &str = r#"CASE
    WHEN :delimiter = '' AND :string = '' THEN NULL
    WHEN :delimiter = '' AND :part_index = 1 THEN :string
    WHEN :delimiter = '' THEN NULL
    WHEN :part_index < 0 THEN NULL
    WHEN :string IS NULL OR :delimiter IS NULL OR :part_index IS NULL THEN NULL
    ELSE :base_func
END"#;

// py: generators/duckdb.py::DuckDBGenerator.STRTOK_TO_ARRAY_TEMPLATE
pub(super) const STRTOK_TO_ARRAY_TEMPLATE: &str = r#"CASE WHEN :delimiter IS NULL THEN NULL
ELSE LIST_FILTER(
    REGEXP_SPLIT_TO_ARRAY(:string, CASE WHEN :delimiter = '' THEN '.^' ELSE CONCAT('[', :escaped, ']') END),
    x -> NOT x = ''
) END"#;
