-- Boards of the "chan" frontend (server/src/boards/): the boards an admin makes at /admin/boards, the
-- threads on them (a thread is an item, a reply one of its comments) and who really wrote each post.
-- Board posts belong to one shared account everywhere else; the author is only in board_posts.
CREATE TABLE IF NOT EXISTS public.boards (
    id serial NOT NULL,
    slug character varying(16) NOT NULL,
    name character varying(80) NOT NULL,
    description text DEFAULT ''::text NOT NULL,
    category character varying(60) DEFAULT ''::character varying NOT NULL,
    sort_order integer DEFAULT 0 NOT NULL,
    rating character varying(8) DEFAULT 'sfw'::character varying NOT NULL,
    post_access character varying(10) DEFAULT 'accounts'::character varying NOT NULL,
    names boolean DEFAULT true NOT NULL,
    poster_ids boolean DEFAULT false NOT NULL,
    closed boolean DEFAULT false NOT NULL,
    file_types text[] DEFAULT '{}'::text[] NOT NULL,
    max_file_mb integer DEFAULT 0 NOT NULL,
    threads_per_page integer DEFAULT 15 NOT NULL,
    max_threads integer DEFAULT 150 NOT NULL,
    bump_limit integer DEFAULT 300 NOT NULL,
    image_limit integer DEFAULT 150 NOT NULL,
    thread_cooldown integer DEFAULT 120 NOT NULL,
    reply_cooldown integer DEFAULT 15 NOT NULL,
    archive_hours integer DEFAULT 0 NOT NULL,
    purge_days integer DEFAULT 0 NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT boards_pkey PRIMARY KEY (id),
    CONSTRAINT boards_slug_key UNIQUE (slug)
);

CREATE TABLE IF NOT EXISTS public.board_threads (
    item_id integer NOT NULL,
    board_id integer NOT NULL,
    bumped_at timestamp with time zone DEFAULT now() NOT NULL,
    sticky boolean DEFAULT false NOT NULL,
    spoiler boolean DEFAULT false NOT NULL,
    archived_at timestamp with time zone,
    CONSTRAINT board_threads_pkey PRIMARY KEY (item_id),
    CONSTRAINT board_threads_board_id_fkey FOREIGN KEY (board_id) REFERENCES public.boards(id) ON DELETE CASCADE,
    CONSTRAINT board_threads_item_id_fkey FOREIGN KEY (item_id) REFERENCES public.items(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_board_threads_board ON public.board_threads USING btree (board_id, archived_at, bumped_at);

CREATE TABLE IF NOT EXISTS public.board_posts (
    comment_id integer NOT NULL,
    item_id integer NOT NULL,
    is_op boolean DEFAULT false NOT NULL,
    author_id integer,
    guest_key character varying(64),
    poster_id character varying(8),
    name character varying(60),
    tripcode character varying(20),
    capcode character varying(16),
    sage boolean DEFAULT false NOT NULL,
    ip character varying(128),
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT board_posts_pkey PRIMARY KEY (comment_id),
    CONSTRAINT board_posts_author_id_fkey FOREIGN KEY (author_id) REFERENCES public."user"(id) ON DELETE SET NULL,
    CONSTRAINT board_posts_comment_id_fkey FOREIGN KEY (comment_id) REFERENCES public.comments(id) ON DELETE CASCADE,
    CONSTRAINT board_posts_item_id_fkey FOREIGN KEY (item_id) REFERENCES public.items(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_board_posts_author ON public.board_posts USING btree (author_id, created_at);
CREATE INDEX IF NOT EXISTS idx_board_posts_guest ON public.board_posts USING btree (guest_key, created_at);
CREATE INDEX IF NOT EXISTS idx_board_posts_item ON public.board_posts USING btree (item_id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_board_posts_op ON public.board_posts USING btree (item_id) WHERE is_op;

-- Guests (posting without an account) banned from the boards, by the key in their cookie
CREATE TABLE IF NOT EXISTS public.board_bans (
    guest_key character varying(64) NOT NULL,
    reason text DEFAULT ''::text NOT NULL,
    banned_by integer,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    expires_at timestamp with time zone,
    CONSTRAINT board_bans_pkey PRIMARY KEY (guest_key),
    CONSTRAINT board_bans_banned_by_fkey FOREIGN KEY (banned_by) REFERENCES public."user"(id) ON DELETE SET NULL
);

-- Size of a comment's picture or video (shown with a board's replies), and whether it is a spoiler
ALTER TABLE public.comment_files ADD COLUMN IF NOT EXISTS width integer;
ALTER TABLE public.comment_files ADD COLUMN IF NOT EXISTS height integer;
ALTER TABLE public.comment_files ADD COLUMN IF NOT EXISTS spoiler boolean DEFAULT false NOT NULL;
