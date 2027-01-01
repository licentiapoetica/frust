-- The subnet of a guest's address, hashed (server/src/security.rs, subnet_hash), so a whole range can be
-- banned from a guest's post
ALTER TABLE public.anon_activity_log ADD COLUMN IF NOT EXISTS subnet character varying(128);
CREATE INDEX IF NOT EXISTS idx_anon_act_subnet ON public.anon_activity_log (subnet);
