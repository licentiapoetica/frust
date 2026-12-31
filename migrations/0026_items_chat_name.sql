-- The name shown for an upload from a chat without a website account (bot/parser.rs). items.username keeps
-- the network in front (tg:name), so nobody in a chat can upload as an account of the site.
ALTER TABLE public.items ADD COLUMN IF NOT EXISTS chat_name character varying(40);
UPDATE public.items SET chat_name = substring(username FROM '^(?:irc|tg|matrix|discord):(.+)$')
WHERE chat_name IS NULL AND username ~ '^(irc|tg|matrix|discord):.';
