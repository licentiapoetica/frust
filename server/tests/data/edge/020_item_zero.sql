-- Item 0 (some sites keep one for meme reasons) and the first real items 1-3 (SFW).
-- Item 0 has no rating, so only "all" mode sees it. "← first" is item 1 even then; prev / next
-- still reach item 0 (f0cklib::item::first_of, nav_ref).
INSERT INTO items (id, src, dest, mime, size, checksum, username, userchannel, usernetwork, stamp, active, slug) VALUES
  (0, '', 'edge0.mp4', 'video/mp4', 1, 'edge-0', 'alice', 'web', 'web', 1700000000, true, 'edgeItem000'),
  (1, '', 'edge1.mp4', 'video/mp4', 1, 'edge-1', 'alice', 'web', 'web', 1700000001, true, 'edgeItem001'),
  (2, '', 'edge2.jpg', 'image/jpeg', 1, 'edge-2', 'alice', 'web', 'web', 1700000002, true, 'edgeItem002'),
  (3, '', 'edge3.jpg', 'image/jpeg', 1, 'edge-3', 'bob', 'web', 'web', 1700000003, true, 'edgeItem003');
INSERT INTO tags_assign (item_id, tag_id) VALUES (1, 1), (2, 1), (3, 1);
