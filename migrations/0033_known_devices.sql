-- The browsers an account has signed in with (server/src/devices.rs): a sign-in from any other one
-- is announced to the account. user_sessions.device: the browser a session belongs to.
CREATE TABLE IF NOT EXISTS public.known_devices (
    user_id integer NOT NULL,
    token character varying(64) NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    last_seen timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT known_devices_pkey PRIMARY KEY (user_id, token),
    CONSTRAINT known_devices_user_id_fkey FOREIGN KEY (user_id) REFERENCES public."user"(id) ON DELETE CASCADE
);
ALTER TABLE public.user_sessions ADD COLUMN IF NOT EXISTS device character varying(64);
