-- RADLINK central archive (PostgreSQL 14 or newer). Run as the database owner; safe to run again:
--   psql -v ON_ERROR_STOP=1 -d radlink -f schema.sql
-- Then create one login per gateway:
--   CREATE ROLE gateway_01 LOGIN IN ROLE radlink_writer;   \password gateway_01

BEGIN;

DO $$ BEGIN
    IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'radlink_writer') THEN
        CREATE ROLE radlink_writer NOLOGIN;
    END IF;
END $$;

CREATE SCHEMA IF NOT EXISTS radlink;

CREATE TABLE IF NOT EXISTS radlink.schema_version (version int PRIMARY KEY);
INSERT INTO radlink.schema_version VALUES (1) ON CONFLICT DO NOTHING;

CREATE TABLE IF NOT EXISTS radlink.gateways (
    gateway    text PRIMARY KEY,
    version    text NOT NULL,
    first_seen timestamptz NOT NULL DEFAULT now(),
    last_seen  timestamptz NOT NULL DEFAULT now()
);

-- One row per configuration a gateway has run with. It contains no secrets.
CREATE TABLE IF NOT EXISTS radlink.config_history (
    id      bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    gateway text NOT NULL,
    since   timestamptz NOT NULL DEFAULT now(),
    toml    text NOT NULL
);
CREATE INDEX IF NOT EXISTS config_history_gateway ON radlink.config_history (gateway, id);

-- `line` is the record exactly as in the gateway's audit file; the other columns are copies for queries.
CREATE TABLE IF NOT EXISTS radlink.audit_records (
    id             bigint GENERATED ALWAYS AS IDENTITY,
    hash           text PRIMARY KEY,
    prev           text NOT NULL,
    gateway        text NOT NULL,
    boot           text NOT NULL,
    seq            bigint NOT NULL,
    ts             timestamptz NOT NULL,
    radio          smallint,
    kind           text NOT NULL,
    operator       text,
    correlation_id text,
    event          text NOT NULL,
    version        text NOT NULL,
    line           text NOT NULL,
    received_at    timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX IF NOT EXISTS audit_records_gateway ON radlink.audit_records (gateway, id);
CREATE INDEX IF NOT EXISTS audit_records_ts ON radlink.audit_records (ts);

-- Empty if everything is in order. 75 is the length of `,"hash":"<64 digits>"}`.
CREATE OR REPLACE VIEW radlink.audit_problems AS
SELECT gateway, id, ts, event,
       CASE WHEN NOT hash_ok THEN 'record was modified'
            ELSE 'records before this one are missing' END AS problem
FROM (
    SELECT gateway, id, ts, event, prev,
           encode(sha256(convert_to(left(line, length(line) - 75) || '}', 'UTF8')), 'hex') = hash
               AND right(line, 75) = ',"hash":"' || hash || '"}' AS hash_ok,
           lag(hash) OVER (PARTITION BY gateway ORDER BY id) AS before
    FROM radlink.audit_records
) r
WHERE NOT hash_ok OR prev <> before;

-- Gateways can add records but never change or delete them.
GRANT USAGE ON SCHEMA radlink TO radlink_writer;
GRANT SELECT ON radlink.schema_version TO radlink_writer;
GRANT SELECT, INSERT ON radlink.audit_records, radlink.config_history TO radlink_writer;
GRANT SELECT, INSERT, UPDATE ON radlink.gateways TO radlink_writer;

COMMIT;
