-- Threads without a file: allowed per board, and marked (their item has a stand-in picture)
ALTER TABLE public.boards ADD COLUMN IF NOT EXISTS text_threads boolean DEFAULT false NOT NULL;
ALTER TABLE public.board_threads ADD COLUMN IF NOT EXISTS text_only boolean DEFAULT false NOT NULL;
