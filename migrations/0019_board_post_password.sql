-- The password a guest set to delete their post with (Argon2id), if they did
ALTER TABLE public.board_posts ADD COLUMN IF NOT EXISTS password_hash text;
