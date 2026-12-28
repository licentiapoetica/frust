-- Posts are numbered per board, from 1 (before: the comment's id, one row of numbers for the whole site).
-- The posts there are get their numbers in the order they were written. Inside the posts a quote is kept as
-- `>>` and the comment's id, so quotes stay right; only `>>>/board/123` had to become one.
ALTER TABLE public.boards ADD COLUMN IF NOT EXISTS last_no integer DEFAULT 0 NOT NULL;
ALTER TABLE public.board_posts ADD COLUMN IF NOT EXISTS board_id integer;
ALTER TABLE public.board_posts ADD COLUMN IF NOT EXISTS no integer;

-- The numbers a thread had on a board it was moved away from: links there lead on
CREATE TABLE IF NOT EXISTS public.board_moves (
    board_id integer NOT NULL,
    no integer NOT NULL,
    comment_id integer NOT NULL,
    CONSTRAINT board_moves_pkey PRIMARY KEY (board_id, no),
    CONSTRAINT board_moves_board_id_fkey FOREIGN KEY (board_id) REFERENCES public.boards(id) ON DELETE CASCADE,
    CONSTRAINT board_moves_comment_id_fkey FOREIGN KEY (comment_id) REFERENCES public.comments(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_board_moves_comment ON public.board_moves USING btree (comment_id);

CREATE OR REPLACE FUNCTION public.board_post_number() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    -- (the lock: the thread isn't moved to another board meanwhile)
    SELECT t.board_id INTO NEW.board_id FROM public.board_threads t WHERE t.item_id = NEW.item_id FOR SHARE;
    UPDATE public.boards SET last_no = last_no + 1 WHERE id = NEW.board_id RETURNING last_no INTO NEW.no;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE FUNCTION public.board_thread_moved() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
DECLARE
    top integer;
BEGIN
    INSERT INTO public.board_moves (board_id, no, comment_id)
        SELECT p.board_id, p.no, p.comment_id FROM public.board_posts p WHERE p.item_id = NEW.item_id AND p.board_id IS NOT NULL AND p.no IS NOT NULL
        ON CONFLICT DO NOTHING;
    UPDATE public.boards SET last_no = last_no + (SELECT count(*) FROM public.board_posts p WHERE p.item_id = NEW.item_id)
        WHERE id = NEW.board_id RETURNING last_no INTO top;
    UPDATE public.board_posts p SET board_id = NEW.board_id, no = top - x.after
        FROM (SELECT q.comment_id, row_number() OVER (ORDER BY q.comment_id DESC) - 1 AS after FROM public.board_posts q WHERE q.item_id = NEW.item_id) x
        WHERE p.comment_id = x.comment_id;
    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS board_post_number ON public.board_posts;
CREATE TRIGGER board_post_number BEFORE INSERT ON public.board_posts FOR EACH ROW EXECUTE FUNCTION public.board_post_number();
DROP TRIGGER IF EXISTS board_thread_moved ON public.board_threads;
CREATE TRIGGER board_thread_moved AFTER UPDATE OF board_id ON public.board_threads FOR EACH ROW WHEN ((old.board_id IS DISTINCT FROM new.board_id)) EXECUTE FUNCTION public.board_thread_moved();

-- Before the numbers are given out, and only for posts without one: running this again changes nothing
UPDATE public.comments c SET content = regexp_replace(c.content, '>>>/[a-z0-9]{1,16}/([0-9]+)', '>>\1', 'g')
    FROM public.board_posts p WHERE p.comment_id = c.id AND p.no IS NULL AND c.content ~ '>>>/[a-z0-9]{1,16}/[0-9]';
WITH numbered AS (
    SELECT p.comment_id, t.board_id, b.last_no + row_number() OVER (PARTITION BY t.board_id ORDER BY p.comment_id) AS no
      FROM public.board_posts p JOIN public.board_threads t ON t.item_id = p.item_id JOIN public.boards b ON b.id = t.board_id
     WHERE p.no IS NULL
)
UPDATE public.board_posts p SET board_id = n.board_id, no = n.no FROM numbered n WHERE n.comment_id = p.comment_id;
UPDATE public.boards b SET last_no = GREATEST(b.last_no, x.top)
    FROM (SELECT board_id, max(no) AS top FROM public.board_posts WHERE board_id IS NOT NULL GROUP BY board_id) x WHERE x.board_id = b.id;

CREATE UNIQUE INDEX IF NOT EXISTS idx_board_posts_no ON public.board_posts USING btree (board_id, no);
ALTER TABLE public.board_posts DROP CONSTRAINT IF EXISTS board_posts_board_id_fkey;
ALTER TABLE public.board_posts ADD CONSTRAINT board_posts_board_id_fkey FOREIGN KEY (board_id) REFERENCES public.boards(id) ON DELETE SET NULL;
