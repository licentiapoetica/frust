# Edge-case data set

Data for the database tests (`server/src/testdb.rs`): odd but real situations that a development
database usually doesn't have. Every test database is built from `migrations/f0ckm_schema.sql`,
seeded like a fresh install (settings, the rating tags `sfw` 1, `nsfw` 2, `nsfp` 3, `nsfl` 4),
and then gets these files **in name order**.

| File | Case |
|---|---|
| `010_users.sql` | accounts: alice (10, "all" mode), bob (11, hides his fav badge), root (12, admin), an anonymous account (13) |
| `020_item_zero.sql` | item 0 (unrated) and the first real items 1-3 (SFW) |
| `030_unrated.sql` | item 4 without a rating |
| `040_visibility.sql` | unlisted (5), private to alice (6) and admin-only (7) items |
| `050_inactive.sql` | an inactive item (8) |
| `060_expiring.sql` | an expired item (9) and a burn-after-read one (10) |
| `070_album.sql` | an album of three pictures (11) |
| `080_deleted_user.sql` | an item (12) of an account that no longer exists |
| `090_nsfw.sql` | an NSFW item (13) |
| `100_favs.sql` | favs on item 2: alice, bob (hidden badge), the anonymous account |
| `110_tags.sql` | the tag `cats` (items 2, 3) and `lonely` (no items) |
| `120_braille_art.sql` | comment 1 on item 2 (alice): braille art pasted as one line, rows separated by spaces |
| `130_private_album.sql` | a private album of bob (14); its entries' file names start with digits like item ids |
| `140_chat_uploader.sql` | an item (15) uploaded from Telegram without an account (`tg:foobar`, shown as Foo Bar) |
| `999_sequences.sql` | moves the id sequences past the ids above (keep it last) |

Slugs on / off are a config switch, not data: `testdb::open(|c| c["enable_item_slugs"] = false.into())`.

## Adding a case

1. A new file between the existing ones (`115_….sql`), starting with a comment that says what the case is.
   Use ids that are still free (items: 16 and up).
2. A line in the table above.
3. A test that uses it (`server/src/testdb.rs`, `mod tests`, or the module the case is about).

## Running

The tests need a Postgres whose user may create databases:

    F0CKM_TEST_DATABASE_URL=postgres://f0ckm:f0ckm@localhost:5454/postgres cargo test

Each test creates its own `f0ckm_test_…` database and drops it afterwards; no other database is touched.
Without the variable these tests skip themselves. CI runs them against a Postgres container.
