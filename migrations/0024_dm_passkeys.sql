-- The private message key of a member, locked with a passkey (public/s/js/messages.js): one copy per
-- passkey, gone with it. The browser gets what opens it from the passkey (WebAuthn's PRF extension); the
-- server never sees that. key_id: which key it is, "x.y" as in user_pubkey_history
CREATE TABLE IF NOT EXISTS public.user_dm_passkeys (
    cred_id text NOT NULL,
    user_id integer NOT NULL,
    key_id text NOT NULL,
    iv text NOT NULL,
    ciphertext text NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT user_dm_passkeys_pkey PRIMARY KEY (cred_id),
    CONSTRAINT user_dm_passkeys_cred_id_fkey FOREIGN KEY (cred_id) REFERENCES public.webauthn_credentials(cred_id) ON DELETE CASCADE,
    CONSTRAINT user_dm_passkeys_user_id_fkey FOREIGN KEY (user_id) REFERENCES public."user"(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_user_dm_passkeys_user_id ON public.user_dm_passkeys USING btree (user_id);
