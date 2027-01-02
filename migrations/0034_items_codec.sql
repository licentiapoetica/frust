-- The codec of videos and songs ('h264', 'vp9', 'mp3', as ffprobe calls it), for the item's info box.
-- NULL: not read yet (media/codec.rs fills it in), '': unknown.
ALTER TABLE public.items ADD COLUMN IF NOT EXISTS codec character varying(40);
ALTER TABLE public.album_items ADD COLUMN IF NOT EXISTS codec character varying(40);
CREATE INDEX IF NOT EXISTS idx_items_codec_missing ON public.items USING btree (id) WHERE (codec IS NULL);
CREATE INDEX IF NOT EXISTS idx_album_items_codec_missing ON public.album_items USING btree (id) WHERE (codec IS NULL);
