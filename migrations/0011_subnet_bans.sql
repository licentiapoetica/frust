-- Bans of a whole address range (server/src/security.rs, `Subnet`): the range as entered on the bans
-- page. `ip` holds the same text; single addresses leave this empty.
ALTER TABLE public.banned_ips ADD COLUMN IF NOT EXISTS subnet cidr;
