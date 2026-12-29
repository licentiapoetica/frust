-- The mirror in both directions (server/src/remote/push.rs)

-- Uploaded here and sent to the remote, not mirrored from it
ALTER TABLE public.remote_items ADD COLUMN IF NOT EXISTS uploaded boolean DEFAULT false NOT NULL;

-- Which tags (tags.normalized) of a mirrored item the remote has (there), and which were sent from here.
-- By name: a tag's row in tags is deleted with its last use, and this has to outlive it
CREATE TABLE IF NOT EXISTS public.remote_tags (
    item_id integer NOT NULL,
    tag character varying(255) NOT NULL,
    there boolean NOT NULL,
    sent boolean DEFAULT false NOT NULL,
    CONSTRAINT remote_tags_pkey PRIMARY KEY (item_id, tag),
    CONSTRAINT remote_tags_item_id_fkey FOREIGN KEY (item_id) REFERENCES public.items(id) ON DELETE CASCADE
);

-- Uploads the remote didn't take; next_try null: not tried again
CREATE TABLE IF NOT EXISTS public.remote_uploads (
    item_id integer NOT NULL,
    tries integer DEFAULT 0 NOT NULL,
    next_try bigint,
    note text DEFAULT ''::text NOT NULL,
    CONSTRAINT remote_uploads_pkey PRIMARY KEY (item_id),
    CONSTRAINT remote_uploads_item_id_fkey FOREIGN KEY (item_id) REFERENCES public.items(id) ON DELETE CASCADE
);

-- Tags on mirrored items so far: the remote's when an account made for its users gave them (and the
-- ratings); one from an account of this site stays here
INSERT INTO public.remote_tags (item_id, tag, there)
SELECT a.item_id, COALESCE(t.normalized, ''), a.tag_id IN (1, 2) OR a.user_id IN (
    SELECT user_id FROM public.remote_users
    UNION
    -- made before remote_users existed: can't log in, by any means (as in remote::purge_accounts)
    SELECT u.id FROM public."user" u
    WHERE u.password = '!' AND u.login NOT IN ('deleted_user', 'board_anonymous')
      AND NOT EXISTS (SELECT 1 FROM public.anon_identities i WHERE i.user_id = u.id)
      AND NOT EXISTS (SELECT 1 FROM public.webauthn_credentials w WHERE w.user_id = u.id))
FROM public.tags_assign a JOIN public.remote_items r ON r.item_id = a.item_id JOIN public.tags t ON t.id = a.tag_id
ON CONFLICT DO NOTHING;
