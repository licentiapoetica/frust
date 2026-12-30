-- A small f0ck-rs site (Postgres, tables as its entities make them), for cli/import_f0ck_rs.rs.
CREATE TABLE "user"(id serial primary key, login varchar(64) not null, "user" varchar(64) not null, password varchar(255) not null, admin smallint not null, created_at integer not null);
CREATE TABLE items(id serial primary key, src varchar not null, dest varchar not null, mime varchar not null, size integer not null, checksum varchar not null, username varchar not null, userchannel varchar not null, usernetwork varchar not null, stamp integer not null, active smallint not null default 1, has_tags smallint not null default 0, mode_tag smallint not null default 0, has_nsfp smallint not null default 0, thumb varchar);
CREATE TABLE tags(id serial primary key, tag varchar not null, normalized varchar not null);
CREATE TABLE tags_assign(item_id integer not null, tag_id integer not null, user_id integer not null, primary key(item_id,tag_id));
CREATE TABLE favorites(user_id integer not null, item_id integer not null, primary key(user_id,item_id));
CREATE TABLE item_tag_suggestions(id serial primary key, item_id integer not null, suggestion varchar not null, normalized varchar not null, confidence smallint not null, source varchar not null, status smallint not null, created_at integer not null, updated_at integer not null);
CREATE TABLE account_link_codes(code varchar primary key, user_id integer not null, platform varchar not null, alias varchar not null, created_at integer not null, expires_at integer not null);
CREATE TABLE user_alias(userid integer not null, alias varchar(70) not null, primary key(userid,alias));
CREATE TABLE user_options(user_id serial primary key, mode integer not null, theme varchar not null, fullscreen smallint not null, avatar integer not null);
CREATE TABLE user_sessions(id serial primary key, user_id integer not null, session varchar(64) not null, browser varchar(255) not null, created_at integer not null, last_used integer not null, kmsi smallint not null);
CREATE TABLE tags_alias(tag_orig_id integer primary key, tag_alias varchar(70) not null);
CREATE TABLE tags_nsfp(id serial primary key);

INSERT INTO "user" (id, login, "user", password, admin, created_at) VALUES
    (1, 'alice', 'Alice', '', 1, 1600000000),
    (2, 'bob', 'Bob', 'not a hash', 0, 1600000000),
    (5, 'Bob', 'bob', '', 0, 1600000000);
INSERT INTO items (id, src, dest, mime, size, checksum, username, userchannel, usernetwork, stamp, active, has_tags, mode_tag, has_nsfp, thumb) VALUES
    (1, 'https://example.com/1.png', 'one.png', 'image/png', 3, 'c1', 'Alice', '#web', 'web', 1600000001, 1, 1, 1, 0, NULL),
    -- deleted, the same file as 1
    (2, '', 'gone.png', 'image/png', 4, 'c1', 'Bob', '#web', 'web', 1600000002, 0, 0, 2, 0, NULL),
    (3, '', 'song.mp3', 'audio/mpeg', 4, 'c3', 'Alice', '#f0ck', 'libera', 1600000003, 1, 1, 1, 0, '/s/img/mugge.png'),
    -- unrated, from someone without an account, a name that isn't a file name
    (4, '', '../four.png', 'image/png', 4, 'c4', 'nobody', '#f0ck', 'libera', 1600000004, 1, 0, 0, 0, NULL),
    -- rated by tag only, from before the column
    (9, '', 'nine.webm', 'video/webm', 4, 'c9', 'Bob', '#web', 'web', 1600000009, 1, 1, 0, 1, NULL);
INSERT INTO tags (id, tag, normalized) VALUES (1, 'music', 'music'), (2, 'cat', 'cat'), (7, 'gore', 'gore'), (8, 'nsfw', 'nsfw');
INSERT INTO tags_assign (item_id, tag_id, user_id) VALUES (1, 1, 1), (1, 2, 2), (3, 1, 77), (9, 7, 2), (9, 8, 2);
INSERT INTO tags_nsfp (id) VALUES (7), (8);
-- 2 / 500 and 77 / 1: an item and an account that are gone
INSERT INTO favorites (user_id, item_id) VALUES (1, 3), (2, 1), (2, 500), (77, 1);
INSERT INTO user_options (user_id, mode, theme, fullscreen, avatar) VALUES (1, 3, 'p1nk', 1, 1), (2, 0, 'no such theme', 0, 56660);
INSERT INTO user_alias (userid, alias) VALUES (1, 'telegram:12345'), (1, 'irc:alice'), (2, 'telegram:bob');
INSERT INTO user_sessions (user_id, session, browser, created_at, last_used, kmsi) VALUES (1, 'abc', 'x', 1600000000, 1600000000, 1);
