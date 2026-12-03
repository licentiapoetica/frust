-- Item 4 has no rating tag: guests never see it (websrv.public_untagged is off).
INSERT INTO items (id, src, dest, mime, size, checksum, username, userchannel, usernetwork, stamp, active, slug) VALUES
  (4, '', 'edge4.jpg', 'image/jpeg', 1, 'edge-4', 'alice', 'web', 'web', 1700000004, true, 'edgeItem004');
