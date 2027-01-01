-- The item a run over the thumbnails starts at (it goes up from there); null: the oldest one
ALTER TABLE public.thumb_runs ADD COLUMN IF NOT EXISTS start_id integer;
