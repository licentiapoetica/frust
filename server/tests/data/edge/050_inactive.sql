-- Item 8 is inactive (deleted / not approved): no page, in no list.
INSERT INTO items (id, src, dest, mime, size, checksum, username, userchannel, usernetwork, stamp, active, slug) VALUES
  (8, '', 'edge8.jpg', 'image/jpeg', 1, 'edge-8', 'alice', 'web', 'web', 1700000008, false, 'edgeItem008');
INSERT INTO tags_assign (item_id, tag_id) VALUES (8, 1);
