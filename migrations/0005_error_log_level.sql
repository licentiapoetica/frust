-- The server's warnings go into error_log too (errlog.rs), on their own tab of /admin/errors and
-- without notifications: `level` is 'error' or 'warn'. Existing rows are errors.
ALTER TABLE public.error_log ADD COLUMN IF NOT EXISTS level text DEFAULT 'error' NOT NULL;
