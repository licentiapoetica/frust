-- Share links (server/src/share.rs): a one-view link (burn after read) shows its page once
-- (shown_at) and closes the visitor's claim once every file went out completely (sent: JSON, the
-- byte ranges sent per file).
ALTER TABLE public.item_share_claims ADD COLUMN IF NOT EXISTS shown_at bigint;
ALTER TABLE public.item_share_claims ADD COLUMN IF NOT EXISTS sent text DEFAULT ''::text NOT NULL;
