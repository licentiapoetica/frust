-- Whether a guest's post came through Tor (server/src/tor_exits.rs, way): 'onion', 'exit' or null
ALTER TABLE public.anon_activity_log ADD COLUMN IF NOT EXISTS tor character varying(8);
