-- A board's own captcha: 'site' (as the site), or moving letters for 'anon' (guests and anonymous
-- accounts) or 'all' (everyone but staff)
ALTER TABLE public.boards ADD COLUMN IF NOT EXISTS captcha character varying(8) DEFAULT 'site'::character varying NOT NULL;
