-- The hashed network of an attempt's address, "<hash>/24" (IPv6: /48), to list and ban whole subnets
-- without storing addresses (/admin/logins, security::subnet_hash)
ALTER TABLE public.login_attempts ADD COLUMN IF NOT EXISTS subnet text;
