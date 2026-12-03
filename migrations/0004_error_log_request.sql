-- The request a server error happened in (errlog.rs): method and path, and who sent it (the
-- account, "guest" or "anonymous"); empty for errors of background tasks. Of the latest occurrence.
ALTER TABLE public.error_log ADD COLUMN IF NOT EXISTS last_request text;
ALTER TABLE public.error_log ADD COLUMN IF NOT EXISTS last_user_id integer;
ALTER TABLE public.error_log ADD COLUMN IF NOT EXISTS last_who text;
