-- A board's banners: addresses of the pictures, one of them (at random) above the board
ALTER TABLE public.boards ADD COLUMN IF NOT EXISTS banners text[] DEFAULT '{}'::text[] NOT NULL;
