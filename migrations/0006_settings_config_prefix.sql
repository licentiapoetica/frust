-- The admin panel's settings (server/src/site_config.rs) are kept as `config:<config path>`; the
-- feature switches had `feature:<config path>` (same values, JSON true/false).
UPDATE public.site_settings SET key = 'config:' || substr(key, length('feature:') + 1)
 WHERE key LIKE 'feature:%'
   AND NOT EXISTS (SELECT 1 FROM public.site_settings c WHERE c.key = 'config:' || substr(site_settings.key, length('feature:') + 1));
DELETE FROM public.site_settings WHERE key LIKE 'feature:%';
