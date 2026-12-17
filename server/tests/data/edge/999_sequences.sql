-- After every case: sequences past the ids used above, so the app's own inserts don't collide.
SELECT setval('public.items_id_seq', (SELECT max(id) FROM items));
SELECT setval('public.user_id_seq', (SELECT max(id) FROM "user"));
SELECT setval('public.tags_id_seq', (SELECT max(id) FROM tags));
SELECT setval('public.comments_id_seq', (SELECT max(id) FROM comments));
