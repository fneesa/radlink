-- RADLINK central archive (PostgreSQL 14 or newer). Run as the database owner; safe to run again:
--   psql -v ON_ERROR_STOP=1 -d radlink -f schema.sql
-- Then create one login per gateway:
--   CREATE ROLE gateway_01 LOGIN IN ROLE radlink_writer;   \password gateway_01
-- and one for the central overview, if you use it:
--   CREATE ROLE central LOGIN IN ROLE radlink_central;     \password central

BEGIN;

DO $$ BEGIN
    IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'radlink_writer') THEN
        CREATE ROLE radlink_writer NOLOGIN;
    END IF;
    IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'radlink_central') THEN
        CREATE ROLE radlink_central NOLOGIN;
    END IF;
END $$;

CREATE SCHEMA IF NOT EXISTS radlink;

CREATE TABLE IF NOT EXISTS radlink.schema_version (version int PRIMARY KEY);
-- 2: gateway status and configuration proposals.
INSERT INTO radlink.schema_version VALUES (1), (2) ON CONFLICT DO NOTHING;

CREATE TABLE IF NOT EXISTS radlink.gateways (
    gateway    text PRIMARY KEY,
    version    text NOT NULL,
    first_seen timestamptz NOT NULL DEFAULT now(),
    last_seen  timestamptz NOT NULL DEFAULT now()
);

-- What the gateway's own /api/status said when it was last seen.
ALTER TABLE radlink.gateways ADD COLUMN IF NOT EXISTS status jsonb;

-- One row per configuration a gateway has run with. It contains no secrets.
CREATE TABLE IF NOT EXISTS radlink.config_history (
    id      bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    gateway text NOT NULL,
    since   timestamptz NOT NULL DEFAULT now(),
    toml    text NOT NULL
);
CREATE INDEX IF NOT EXISTS config_history_gateway ON radlink.config_history (gateway, id);

-- Configurations suggested by the central overview. The newest one of a gateway counts. A gateway never
-- applies one by itself: an administrator does that on its computer with `--apply-proposal`.
CREATE TABLE IF NOT EXISTS radlink.config_proposals (
    id          bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    gateway     text NOT NULL REFERENCES radlink.gateways,
    created     timestamptz NOT NULL DEFAULT now(),
    author      text NOT NULL,
    note        text NOT NULL,
    base_sha256 text NOT NULL,   -- of the configuration it was made from, to notice local changes
    toml        text NOT NULL
);
CREATE INDEX IF NOT EXISTS config_proposals_gateway ON radlink.config_proposals (gateway, id);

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
GRANT SELECT ON radlink.config_proposals TO radlink_writer;

-- The central overview reads everything and can only add proposals.
GRANT USAGE ON SCHEMA radlink TO radlink_central;
GRANT SELECT ON ALL TABLES IN SCHEMA radlink TO radlink_central;
GRANT INSERT ON radlink.config_proposals TO radlink_central;

COMMIT;
