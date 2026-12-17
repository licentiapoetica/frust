-- Public links to one item, made by an admin (server/src/share.rs): /<token> shows the item to
-- anyone, also on a private society, for a number of visitors and/or until a time.
CREATE TABLE IF NOT EXISTS public.item_shares (
    token character varying(32) NOT NULL,
    item_id integer NOT NULL,
    created_by integer,
    created_at bigint NOT NULL,
    note text DEFAULT ''::text NOT NULL,
    max_views integer,
    views integer DEFAULT 0 NOT NULL,
    expires_at bigint,
    last_viewed_at bigint,
    CONSTRAINT item_shares_pkey PRIMARY KEY (token),
    CONSTRAINT item_shares_item_id_fkey FOREIGN KEY (item_id) REFERENCES public.items(id) ON DELETE CASCADE,
    CONSTRAINT item_shares_created_by_fkey FOREIGN KEY (created_by) REFERENCES public."user"(id) ON DELETE SET NULL
);
CREATE INDEX IF NOT EXISTS idx_item_shares_item_id ON public.item_shares USING btree (item_id);

-- The visitors who took one of a share's views (sha256 of their f0ck_share cookie)
CREATE TABLE IF NOT EXISTS public.item_share_claims (
    token character varying(32) NOT NULL,
    claim character varying(64) NOT NULL,
    claimed_at bigint NOT NULL,
    open_until bigint NOT NULL,
    CONSTRAINT item_share_claims_pkey PRIMARY KEY (token, claim),
    CONSTRAINT item_share_claims_token_fkey FOREIGN KEY (token) REFERENCES public.item_shares(token) ON DELETE CASCADE
);
