-- The item a run over the thumbnails starts at (it goes down from there); null: the newest one
ALTER TABLE public.thumb_runs ADD COLUMN IF NOT EXISTS start_id integer;
