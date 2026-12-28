-- What moderators write under a post on a board, e.g. "(User was banned for this post)"
ALTER TABLE public.board_posts ADD COLUMN IF NOT EXISTS ban_note text;
