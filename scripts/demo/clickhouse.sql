-- Demo dataset for ClickHouse 25.8 (the test stack's `clickhouse25`), run by scripts/demo-db.sh with
-- `clickhouse-client --multiquery`. It drops and recreates the database `tablemax_demo`.
--   events         a MergeTree table of one million rows made by numbers(): the data is the same on
--                  every run (hashes of the row number, no random values)
--   daily_events   a materialized view into a SummingMergeTree (created BEFORE the insert: a
--                  materialized view only sees what is inserted after it exists)
--   countries      a small table, the source of the dictionary
--   country_names  a dictionary over `countries` (the test stack's fake user, see below)
--   recent_events  a plain view over the last week of `events`, joined to the dictionary
DROP DATABASE IF EXISTS tablemax_demo;
CREATE DATABASE tablemax_demo;

CREATE TABLE tablemax_demo.events
(
    event_date  Date,
    event_time  DateTime,
    user_id     UInt32,
    country     LowCardinality(String),
    event_type  LowCardinality(String),
    url         String,
    duration_ms UInt32,
    revenue     Decimal(12, 2),
    coupon      Nullable(String),
    note        String,
    tags        Array(String)
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(event_date)
ORDER BY (event_date, user_id);

CREATE TABLE tablemax_demo.countries
(
    code String,
    name String
)
ENGINE = MergeTree
ORDER BY code;

INSERT INTO tablemax_demo.countries VALUES
    ('FR', 'France'), ('DE', 'Germany'), ('US', 'United States'), ('JP', 'Japan'),
    ('BR', 'Brazil'), ('IN', 'India'), ('GB', 'United Kingdom'), ('ES', 'Spain');

CREATE MATERIALIZED VIEW tablemax_demo.daily_events
ENGINE = SummingMergeTree
ORDER BY (event_date, country)
AS SELECT
    event_date,
    country,
    count() AS hits,
    sum(revenue) AS revenue
FROM tablemax_demo.events
GROUP BY event_date, country;

-- The dictionary reads `countries` through the server's own native port with the test stack's
-- fake, documented user (`tablemax` / `tablemax`, tests/docker, CLAUDE.md).
CREATE DICTIONARY tablemax_demo.country_names
(
    code String,
    name String
)
PRIMARY KEY code
SOURCE(CLICKHOUSE(TABLE 'countries' DB 'tablemax_demo' USER 'tablemax' PASSWORD 'tablemax'))
LAYOUT(COMPLEX_KEY_HASHED())
LIFETIME(0);

INSERT INTO tablemax_demo.events
SELECT
    toDate('2026-01-01') + toUInt16(number % 180) AS event_date,
    toDateTime(toDate('2026-01-01') + toUInt16(number % 180)) + toUInt32(cityHash64(number, 1) % 86400) AS event_time,
    toUInt32(cityHash64(number, 2) % 5000 + 1) AS user_id,
    ['FR', 'DE', 'US', 'JP', 'BR', 'IN', 'GB', 'ES'][toUInt8(cityHash64(number, 3) % 8) + 1] AS country,
    ['view', 'click', 'search', 'add_to_cart', 'purchase'][toUInt8(cityHash64(number, 4) % 5) + 1] AS event_type,
    concat('/products/', toString(cityHash64(number, 5) % 997)) AS url,
    toUInt32(cityHash64(number, 6) % 30000) AS duration_ms,
    CAST((cityHash64(number, 7) % 20000) / 100, 'Decimal(12, 2)') AS revenue,
    if(number % 10 = 0, 'SPRING%', NULL) AS coupon,
    if(number % 1000 = 0, '100% organic traffic', concat('note ', toString(number % 50))) AS note,
    arraySlice(['web', 'mobile', 'beta', 'promo'], 1 + number % 3, 2) AS tags
FROM numbers(1000000);

CREATE VIEW tablemax_demo.recent_events AS
SELECT
    event_date,
    user_id,
    country,
    dictGet('tablemax_demo.country_names', 'name', country) AS country_name,
    event_type,
    url,
    revenue
FROM tablemax_demo.events
WHERE event_date >= (SELECT max(event_date) FROM tablemax_demo.events) - 7;
