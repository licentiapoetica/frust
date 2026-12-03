-- Accounts the other cases use.
--   10 alice  member, "all" mode (3): sees untagged items, item 0 included
--   11 bob    member, hides his fav badge
--   12 root   admin
--   13 anon_5c99d0cc  an anonymous account (anon_identities)
INSERT INTO "user" (id, login, "user", password, admin, is_moderator) VALUES
  (10, 'alice', 'alice', '!', false, false),
  (11, 'bob', 'bob', '!', false, false),
  (12, 'root', 'root', '!', true, true),
  (13, 'anon_5c99d0cc', 'anon_5c99d0cc', '!', false, false);
INSERT INTO user_options (user_id, mode, theme, hide_fav_badge) VALUES
  (10, 3, 'amoled', false),
  (11, 0, 'amoled', true),
  (12, 3, 'amoled', false),
  (13, 0, 'amoled', false);
INSERT INTO anon_identities (user_id, fingerprint) VALUES (13, 'edge-anon-fingerprint');
