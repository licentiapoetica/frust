-- A board's own rules (one per line) and the style it has until the visitor picks one (src/chan_style.rs)
ALTER TABLE public.boards ADD COLUMN IF NOT EXISTS rules text DEFAULT ''::text NOT NULL;
ALTER TABLE public.boards ADD COLUMN IF NOT EXISTS style character varying(32) DEFAULT ''::character varying NOT NULL;
