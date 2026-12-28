-- A board that is being deleted: gone for everyone at once, its row stays until all its files are deleted
ALTER TABLE public.boards ADD COLUMN IF NOT EXISTS deleted boolean DEFAULT false NOT NULL;
