-- Item 14 is an album private to bob (SFW). The second entry's file name starts with "2", the id of
-- a public item, the third one with "6", the id of a private item.
INSERT INTO items (id, src, dest, mime, size, checksum, username, userchannel, usernetwork, stamp, active, slug, visibility, is_album, album_count) VALUES
  (14, '', 'edge14a.jpg', 'image/jpeg', 1, 'edge-14', 'bob', 'web', 'web', 1700000014, true, 'edgeItem014', 2, true, 3);
INSERT INTO album_items (item_id, dest, mime, size, checksum, order_index, slug) VALUES
  (14, 'edge14a.jpg', 'image/jpeg', 1, 'edge-14a', 0, 'edgeAlbum14a'),
  (14, '2dge14b.jpg', 'image/jpeg', 1, 'edge-14b', 1, 'edgeAlbum14b'),
  (14, '6dge14c.mp3', 'audio/mpeg', 1, 'edge-14c', 2, 'edgeAlbum14c');
INSERT INTO tags_assign (item_id, tag_id) VALUES (14, 1);
