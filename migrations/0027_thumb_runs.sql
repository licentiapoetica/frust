-- Runs over all thumbnails, started at /admin/thumbnails (server/src/media/regen.rs): what to do and
-- how far it is, so a restarted server goes on where it was. At most one is running or paused.
CREATE TABLE IF NOT EXISTS public.thumb_runs (
    id SERIAL PRIMARY KEY,
    status text DEFAULT 'running' NOT NULL CHECK (status IN ('running', 'paused', 'done', 'stopped')),
    kind text DEFAULT 'all' NOT NULL,
    blur_only boolean DEFAULT false NOT NULL,
    missing_only boolean DEFAULT false NOT NULL,
    at_once smallint DEFAULT 1 NOT NULL,
    last_id integer,
    total integer DEFAULT 0 NOT NULL,
    made integer DEFAULT 0 NOT NULL,
    failed integer DEFAULT 0 NOT NULL,
    skipped integer DEFAULT 0 NOT NULL,
    failed_ids integer[] DEFAULT '{}' NOT NULL,
    busy_ms bigint DEFAULT 0 NOT NULL,
    started_by integer REFERENCES public."user"(id) ON DELETE SET NULL,
    started_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    finished_at timestamp with time zone
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_thumb_runs_one ON public.thumb_runs ((true)) WHERE (status IN ('running', 'paused'));
