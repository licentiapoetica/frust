-- The data of a f0ck-rs database (its tables are in schema f0ck_rs by now) into f0ckm's new, empty
-- tables in public. Runs inside the transaction of `f0ckm import-f0ck-rs` (import_f0ck_rs.rs).
--
-- Flags and times are read through text: databases that came from the first f0ck to f0ck-rs can
-- still hold booleans and timestamps where f0ck-rs makes integers.
-- The table f0ck_rs_note collects what couldn't be kept as it was.

CREATE TEMP TABLE f0ck_rs_note (nr serial, what text NOT NULL, item integer) ON COMMIT DROP;

CREATE FUNCTION pg_temp.is_on(v text) RETURNS boolean LANGUAGE sql IMMUTABLE AS
$$ SELECT coalesce(lower(v) IN ('1', 't', 'true'), false) $$;

CREATE FUNCTION pg_temp.epoch(v text) RETURNS integer LANGUAGE sql STABLE AS
$$ SELECT CASE WHEN v ~ '^-?[0-9]+$' THEN v::bigint::integer ELSE extract(epoch FROM v::timestamp)::integer END $$;

-- ── Accounts ─────────────────────────────────────────────────────────────────
-- Names and logins are unique here whatever their case; f0ck-rs doesn't enforce it. The oldest
-- account keeps the name, the others get their id behind it. items.username holds 40 characters.
CREATE TEMP TABLE m_user ON COMMIT DROP AS
SELECT u.id, u.login AS old_login, u."user" AS old_name,
    CASE WHEN trim(u.login) = '' THEN 'user_' || u.id
         WHEN row_number() OVER (PARTITION BY lower(trim(u.login)) ORDER BY u.id) = 1 THEN lower(trim(u.login))
         ELSE lower(trim(u.login)) || '_' || u.id END AS login,
    CASE WHEN trim(u."user") = '' THEN 'user_' || u.id
         WHEN row_number() OVER (PARTITION BY lower(left(trim(u."user"), 40)) ORDER BY u.id) = 1 THEN left(trim(u."user"), 40)
         ELSE left(trim(u."user"), 28) || '_' || u.id END AS name
FROM f0ck_rs."user" u;

INSERT INTO f0ck_rs_note (what)
SELECT 'account ' || id || ': login "' || old_login || '" is now "' || login || '"' FROM m_user WHERE lower(old_login) <> login ORDER BY id;
INSERT INTO f0ck_rs_note (what)
SELECT 'account ' || id || ': name "' || old_name || '" is now "' || name || '"' FROM m_user WHERE old_name <> name ORDER BY id;

-- f0ckm knows f0ck-rs' password hashes and replaces each at the next login. '!' is no password.
INSERT INTO f0ck_rs_note (what)
SELECT 'account ' || u.id || ' (' || m.login || '): unknown password format, set a new one (f0ckm users passwd)'
FROM f0ck_rs."user" u JOIN m_user m USING (id) WHERE u.password !~ '^\$f0ck\$[^:]+:[0-9a-f]{128}$' OR length(u.password) > 167 ORDER BY u.id;

INSERT INTO public."user" (id, login, "user", password, admin, is_moderator, activated, created_at)
SELECT u.id, m.login, m.name,
    CASE WHEN u.password ~ '^\$f0ck\$[^:]+:[0-9a-f]{128}$' AND length(u.password) <= 167 THEN u.password ELSE '!' END,
    pg_temp.is_on(u.admin::text), false, true, to_timestamp(pg_temp.epoch(u.created_at::text)) AT TIME ZONE 'UTC'
FROM f0ck_rs."user" u JOIN m_user m USING (id);

-- ── Items ────────────────────────────────────────────────────────────────────
-- Deleted ones (active = 0) go to the trash. A checksum is unique here: copies get the ending an
-- upload past the repost check gets.
CREATE TEMP TABLE m_item ON COMMIT DROP AS
SELECT i.id, pg_temp.is_on(i.active::text) AS live, i.dest AS old_dest,
    CASE WHEN i.dest ~ '^[A-Za-z0-9_-][A-Za-z0-9._-]{0,59}$' THEN i.dest
         ELSE 'f0ck_' || i.id || coalesce(lower(substring(i.dest FROM '\.[A-Za-z0-9]{1,8}$')), '') END AS dest,
    CASE WHEN row_number() OVER (PARTITION BY i.checksum ORDER BY pg_temp.is_on(i.active::text) DESC, i.id) = 1 AND i.checksum <> '' THEN left(i.checksum, 255)
         ELSE left(i.checksum, 200) || '_bypass_' || i.id END AS checksum
FROM f0ck_rs.items i;

INSERT INTO f0ck_rs_note (what, item)
SELECT 'item ' || id || ': file "' || old_dest || '" is now "' || dest || '"', id FROM m_item WHERE old_dest <> dest ORDER BY id;

INSERT INTO public.items (id, src, dest, mime, size, checksum, username, userchannel, usernetwork, stamp, active, is_deleted)
SELECT i.id, left(i.src, 255), m.dest, left(i.mime, 100), i.size, m.checksum, left(trim(i.username), 40), left(i.userchannel, 255),
    left(i.usernetwork, 40), pg_temp.epoch(i.stamp::text), m.live, NOT m.live
FROM f0ck_rs.items i JOIN m_item m USING (id);

-- ── Tags ─────────────────────────────────────────────────────────────────────
-- Ids 1 to 4 are the ratings here (sfw, nsfw, nsfp, nsfl); other tags with one of them move behind
-- the last id. The trigger on tags fills in the normalized names.
INSERT INTO public.tags (id, tag) VALUES (1, 'sfw'), (2, 'nsfw'), (3, 'nsfp'), (4, 'nsfl');

CREATE TEMP TABLE m_tag ON COMMIT DROP AS
WITH named AS (
    SELECT id, tag, array_position(ARRAY['sfw', 'nsfw', 'nsfp', 'nsfl'], public.slugify(tag)::text) AS rating FROM f0ck_rs.tags
), top AS (SELECT greatest(coalesce(max(id), 0), 4) AS id FROM f0ck_rs.tags)
SELECT n.id AS old_id, n.tag, n.rating,
    coalesce(n.rating, CASE WHEN n.id > 4 THEN n.id ELSE top.id + (row_number() OVER (PARTITION BY n.rating IS NULL AND n.id <= 4 ORDER BY n.id))::integer END) AS id
FROM named n, top;

INSERT INTO public.tags (id, tag) SELECT id, left(tag, 255) FROM m_tag WHERE rating IS NULL;

-- What nobody with an account did is the system account's, as after deleting an account here: tags of
-- deleted accounts, and ratings (without a person in f0ck-rs) of uploads from chats.
INSERT INTO public."user" (id, login, "user", password, admin, is_moderator, activated, banned, ban_reason, created_at)
SELECT (SELECT max(id) + 1 FROM public."user"), 'deleted_user', 'deleted_user', '!', false, false, false, true, 'System account', now()
ON CONFLICT DO NOTHING;

-- Whose an item's rating is: the uploader's
CREATE TEMP TABLE m_owner ON COMMIT DROP AS
SELECT i.id AS item_id, coalesce(
    (SELECT u.id FROM public."user" u WHERE lower(u."user") = lower(i.username) OR u.login = lower(i.username) ORDER BY lower(u."user") = lower(i.username) DESC, u.id LIMIT 1),
    g.id) AS user_id, g.id AS ghost
FROM public.items i, (SELECT id FROM public."user" WHERE login = 'deleted_user') g;

INSERT INTO public.tags_assign (item_id, tag_id, user_id)
SELECT DISTINCT ON (a.item_id, m.id) a.item_id, m.id, coalesce(u.id, o.ghost)
FROM f0ck_rs.tags_assign a JOIN m_tag m ON m.old_id = a.tag_id JOIN m_owner o ON o.item_id = a.item_id LEFT JOIN public."user" u ON u.id = a.user_id
WHERE m.rating IS NULL OR m.rating = 3
ORDER BY a.item_id, m.id, u.id;

-- The rating is a column in f0ck-rs (mode_tag: 1 sfw, 2 nsfw) and a tag here. Items from before the
-- column may only have the tag. One rating each, the stricter one when there are several; a nsfl tag
-- counts as nsfw where the site has no nsfl.
INSERT INTO public.tags_assign (item_id, tag_id, user_id)
SELECT item_id, CASE WHEN nsfl AND /*nsfl*/false THEN 4 WHEN nsfl OR mode = 2 THEN 2 WHEN mode = 1 THEN 1 ELSE tagged END, user_id
FROM (
    SELECT i.id AS item_id, i.mode_tag AS mode, o.user_id, coalesce(r.nsfl, false) AS nsfl, r.tagged
    FROM f0ck_rs.items i JOIN m_owner o ON o.item_id = i.id
    LEFT JOIN (SELECT a.item_id, bool_or(m.rating = 4) AS nsfl, max(m.rating) FILTER (WHERE m.rating IN (1, 2)) AS tagged
               FROM f0ck_rs.tags_assign a JOIN m_tag m ON m.old_id = a.tag_id WHERE m.rating IS NOT NULL GROUP BY a.item_id) r ON r.item_id = i.id
) x
WHERE nsfl OR mode IN (1, 2) OR tagged IS NOT NULL;

-- ── Favorites ────────────────────────────────────────────────────────────────
INSERT INTO public.favorites (user_id, item_id)
SELECT DISTINCT f.user_id, f.item_id FROM f0ck_rs.favorites f JOIN public."user" u ON u.id = f.user_id JOIN public.items i ON i.id = f.item_id;

-- ── Chat accounts ────────────────────────────────────────────────────────────
-- f0ckm knows a chat account by what can't be taken over: the Telegram id, the IRC services account
-- and network. f0ck-rs keeps names, so only numeric Telegram ids can come along.
INSERT INTO public.user_alias (userid, alias, type)
SELECT DISTINCT a.userid, substring(a.alias FROM '[0-9]+$'), 'telegram' FROM f0ck_rs.user_alias a JOIN public."user" u ON u.id = a.userid WHERE a.alias ~ '^telegram:[0-9]+$';

INSERT INTO f0ck_rs_note (what)
SELECT count(*) || ' linked chat account(s) are left out, f0ckm needs more than the name: their owners link them again (settings, !link)'
FROM f0ck_rs.user_alias WHERE alias !~ '^telegram:[0-9]+$' HAVING count(*) > 0;

-- ── The ids after the last ones ──────────────────────────────────────────────
SELECT setval('public.items_id_seq', greatest((SELECT max(id) FROM public.items), 1));
SELECT setval('public.tags_id_seq', (SELECT max(id) FROM public.tags));
SELECT setval('public.user_id_seq', greatest((SELECT max(id) FROM public."user"), 1));
