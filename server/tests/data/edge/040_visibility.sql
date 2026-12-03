-- SFW items that aren't public: 5 unlisted (1), 6 private to alice (2), 7 admin-only (3).
INSERT INTO items (id, src, dest, mime, size, checksum, username, userchannel, usernetwork, stamp, active, slug, visibility) VALUES
  (5, '', 'edge5.jpg', 'image/jpeg', 1, 'edge-5', 'alice', 'web', 'web', 1700000005, true, 'edgeItem005', 1),
  (6, '', 'edge6.jpg', 'image/jpeg', 1, 'edge-6', 'alice', 'web', 'web', 1700000006, true, 'edgeItem006', 2),
  (7, '', 'edge7.jpg', 'image/jpeg', 1, 'edge-7', 'alice', 'web', 'web', 1700000007, true, 'edgeItem007', 3);
INSERT INTO tags_assign (item_id, tag_id) VALUES (5, 1), (6, 1), (7, 1);
