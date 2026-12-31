-- Item 15 (SFW) came from Telegram, from someone without an account here: the name with the network in
-- front tells the uploaders apart, chat_name is what the site shows.
INSERT INTO items (id, src, dest, mime, size, checksum, username, chat_name, userchannel, usernetwork, stamp, active, slug) VALUES
  (15, '', 'edge15.jpg', 'image/jpeg', 1, 'edge-15', 'tg:foobar', 'Foo Bar', 'chat', 'Telegram', 1700000015, true, 'edgeItem015');
INSERT INTO tags_assign (item_id, tag_id) VALUES (15, 1);
