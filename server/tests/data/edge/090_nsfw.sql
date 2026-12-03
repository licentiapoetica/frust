-- Item 13 is NSFW: not for guests, the newest item in "all" mode.
INSERT INTO items (id, src, dest, mime, size, checksum, username, userchannel, usernetwork, stamp, active, slug) VALUES
  (13, '', 'edge13.jpg', 'image/jpeg', 1, 'edge-13', 'bob', 'web', 'web', 1700000013, true, 'edgeItem013');
INSERT INTO tags_assign (item_id, tag_id) VALUES (13, 2);
