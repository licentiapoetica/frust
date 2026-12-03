-- Item 9 expired (expires_at in the past): in no list. Item 10 is burn-after-read.
INSERT INTO items (id, src, dest, mime, size, checksum, username, userchannel, usernetwork, stamp, active, slug, expires_at, burn_after_read) VALUES
  (9, '', 'edge9.jpg', 'image/jpeg', 1, 'edge-9', 'alice', 'web', 'web', 1700000009, true, 'edgeItem009', 1000000000, false),
  (10, '', 'edge10.jpg', 'image/jpeg', 1, 'edge-10', 'alice', 'web', 'web', 1700000010, true, 'edgeItem010', NULL, true);
INSERT INTO tags_assign (item_id, tag_id) VALUES (9, 1), (10, 1);
