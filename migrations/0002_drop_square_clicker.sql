-- Square Clicker was removed (commit 2884062), but databases from before kept its tables. Nothing
-- reads them anymore; a fresh install never had them.
DROP TABLE IF EXISTS public.sqc_scores;
DROP TABLE IF EXISTS public.sqc_maps;
