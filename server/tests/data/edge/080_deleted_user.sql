-- Item 12 (SFW) was uploaded by "ghost", an account that no longer exists.
INSERT INTO items (id, src, dest, mime, size, checksum, username, userchannel, usernetwork, stamp, active, slug) VALUES
  (12, '', 'edge12.jpg', 'image/jpeg', 1, 'edge-12', 'ghost', 'web', 'web', 1700000012, true, 'edgeItem012');
INSERT INTO tags_assign (item_id, tag_id) VALUES (12, 1);
