-- The guests' shared account (server/src/guest.rs) is shown as "Anonymous"; a moved site's account of
-- that name may have it in small letters
UPDATE user_options SET display_name = 'Anonymous'
 WHERE COALESCE(display_name, '') IN ('', 'anonymous')
   AND user_id IN (SELECT id FROM "user" WHERE login = 'anonymous' AND password = '!');
