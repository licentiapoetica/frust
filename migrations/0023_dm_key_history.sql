-- The public message keys a member had before the current one (server/src/routes/messages.rs): what was
-- written with them stays readable for the other side. key_id: the key's point, "x.y"
CREATE TABLE IF NOT EXISTS public.user_pubkey_history (
    user_id integer NOT NULL,
    key_id text NOT NULL,
    pubkey text NOT NULL,
    replaced_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT user_pubkey_history_pkey PRIMARY KEY (user_id, key_id),
    CONSTRAINT user_pubkey_history_user_id_fkey FOREIGN KEY (user_id) REFERENCES public."user"(id) ON DELETE CASCADE
);
