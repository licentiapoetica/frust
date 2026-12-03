-- Objects that are in f0ckm_schema.sql but were only ever added to existing databases by hand
-- (loose files run once, before the Rust server): installs older than that never got them.
-- Everything here is skipped where it already exists.

-- user_options: private favorites, hidden fav badge
ALTER TABLE public.user_options ADD COLUMN IF NOT EXISTS favorites_private boolean DEFAULT false;
ALTER TABLE public.user_options ADD COLUMN IF NOT EXISTS hide_fav_badge boolean DEFAULT false;

-- emoji favorites, per account
CREATE TABLE IF NOT EXISTS public.user_emoji_favorites (
    user_id integer NOT NULL REFERENCES public."user"(id) ON DELETE CASCADE,
    emoji_name text NOT NULL,
    emoji_url text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    PRIMARY KEY (user_id, emoji_name)
);
CREATE INDEX IF NOT EXISTS idx_user_emoji_favorites_user_id ON public.user_emoji_favorites USING btree (user_id);

-- sticker packs (Telegram), and custom emojis belonging to one
CREATE TABLE IF NOT EXISTS public.sticker_packs (
    id serial PRIMARY KEY,
    name text NOT NULL,
    tg_name text UNIQUE,
    tg_title text,
    sticker_count integer DEFAULT 0,
    created_at timestamp with time zone DEFAULT now(),
    thumb_url text
);
ALTER TABLE public.sticker_packs ADD COLUMN IF NOT EXISTS thumb_url text;
ALTER TABLE public.custom_emojis ADD COLUMN IF NOT EXISTS pack_id integer REFERENCES public.sticker_packs(id) ON DELETE SET NULL;
CREATE INDEX IF NOT EXISTS custom_emojis_pack_id_idx ON public.custom_emojis USING btree (pack_id);
