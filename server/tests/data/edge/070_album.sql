-- Item 11 is an album of three pictures (SFW).
INSERT INTO items (id, src, dest, mime, size, checksum, username, userchannel, usernetwork, stamp, active, slug, is_album, album_count) VALUES
  (11, '', 'edge11a.jpg', 'image/jpeg', 1, 'edge-11', 'bob', 'web', 'web', 1700000011, true, 'edgeItem011', true, 3);
INSERT INTO album_items (item_id, dest, mime, size, checksum, order_index, slug) VALUES
  (11, 'edge11a.jpg', 'image/jpeg', 1, 'edge-11a', 0, 'edgeAlbum11a'),
  (11, 'edge11b.jpg', 'image/jpeg', 1, 'edge-11b', 1, 'edgeAlbum11b'),
  (11, 'edge11c.jpg', 'image/jpeg', 1, 'edge-11c', 2, 'edgeAlbum11c');
INSERT INTO tags_assign (item_id, tag_id) VALUES (11, 1);
