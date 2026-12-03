-- Errors the server logged, grouped by kind (server/src/errlog.rs): the admin panel's error list
-- (/admin/errors) and the admins' notification when a kind is new or comes back. Kept 30 days after
-- it was last seen (retention).
CREATE TABLE IF NOT EXISTS public.error_log (
    id serial PRIMARY KEY,
    fingerprint text NOT NULL UNIQUE,
    target text NOT NULL,
    location text,
    sample text NOT NULL,
    message text NOT NULL,
    count bigint DEFAULT 1 NOT NULL,
    first_seen timestamp with time zone DEFAULT now() NOT NULL,
    last_seen timestamp with time zone DEFAULT now() NOT NULL,
    notified_at timestamp with time zone
);
CREATE INDEX IF NOT EXISTS idx_error_log_last_seen ON public.error_log USING btree (last_seen DESC);
