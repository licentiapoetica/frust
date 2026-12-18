-- The dashboard's extra lock (server/src/admin_confirm.rs): an admin confirmed with a passkey or
-- the password. Gone with the session, and with the passkey it was made with.
CREATE TABLE IF NOT EXISTS public.admin_confirmations (
    token character varying(64) NOT NULL,
    session_id integer NOT NULL,
    credential_id integer,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    fresh boolean DEFAULT false NOT NULL,
    CONSTRAINT admin_confirmations_pkey PRIMARY KEY (token),
    CONSTRAINT admin_confirmations_session_id_fkey FOREIGN KEY (session_id) REFERENCES public.user_sessions(id) ON DELETE CASCADE,
    CONSTRAINT admin_confirmations_credential_id_fkey FOREIGN KEY (credential_id) REFERENCES public.webauthn_credentials(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_admin_confirmations_session_id ON public.admin_confirmations USING btree (session_id);
