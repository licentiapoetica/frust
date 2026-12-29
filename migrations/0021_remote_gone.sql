-- When a mirrored item was found deleted on the remote site and hidden here (remote.rs); null: it is there
ALTER TABLE public.remote_items ADD COLUMN IF NOT EXISTS gone_at bigint;
