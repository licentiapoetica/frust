-- Share links (server/src/share.rs): the page's layout ('plain' = only the media, or a frontend whose
-- item page it shows) and an optional password (argon2), with a counter of wrong tries.
ALTER TABLE public.item_shares ADD COLUMN IF NOT EXISTS layout character varying(32) DEFAULT 'plain'::character varying NOT NULL;
ALTER TABLE public.item_shares ADD COLUMN IF NOT EXISTS password_hash text;
ALTER TABLE public.item_shares ADD COLUMN IF NOT EXISTS pw_fails integer DEFAULT 0 NOT NULL;
ALTER TABLE public.item_shares ADD COLUMN IF NOT EXISTS pw_fails_at bigint;
