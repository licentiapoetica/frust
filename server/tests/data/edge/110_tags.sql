-- "cats" on items 2 and 3; "lonely" on no item at all (an empty tag context).
INSERT INTO tags (id, tag, normalized) VALUES (100, 'cats', 'cats'), (101, 'lonely', 'lonely');
INSERT INTO tags_assign (item_id, tag_id) VALUES (2, 100), (3, 100);
