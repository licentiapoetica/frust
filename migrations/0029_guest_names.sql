-- The name a guest's address gives them (server/src/guest_names.rs), as it was when they commented
ALTER TABLE public.comments ADD COLUMN IF NOT EXISTS guest_name character varying(40);
