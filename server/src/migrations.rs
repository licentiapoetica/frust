//! Database upgrades (wiki: Decisions, "Database changes").
//!
//! A fresh install builds everything from `migrations/f0ckm_schema.sql` and marks every numbered
//! migration as done. An existing database gets, at every start:
//! 1. the **baseline**, [`STARTUP_MIGRATIONS`]: idempotent statements from before numbered
//!    migrations, so installs on any old version still upgrade. Frozen: new changes never go here
//!    (`tests::the_baseline_is_frozen`).
//! 2. the **numbered migrations** `migrations/NNNN_name.sql` it hasn't had yet, each exactly once, in
//!    order, recorded in `schema_migrations`. Each runs in a transaction, unless its first line is
//!    `-- no-transaction` (e.g. `CREATE INDEX CONCURRENTLY`). A failed one stops the start.
//!
//! Every database change goes into `f0ckm_schema.sql` and a new numbered file, in the same change.
//! `testdb` tests that a fresh database and an upgraded old one come out the same.

use anyhow::{Context, Result, bail};
use std::path::Path;

pub const STARTUP_MIGRATIONS: &[&str] = &[
    r#"ALTER TABLE "user" ADD COLUMN IF NOT EXISTS groups text[] DEFAULT '{}'"#,
    r#"ALTER TABLE user_options ADD COLUMN IF NOT EXISTS banner_file character varying(255) DEFAULT NULL"#,
    r#"ALTER TABLE user_options ADD COLUMN IF NOT EXISTS banner_position character varying(50) DEFAULT 'center'"#,
    r#"ALTER TABLE user_options ADD COLUMN IF NOT EXISTS banner_size character varying(50) DEFAULT 'cover'"#,
    r#"ALTER TABLE user_options ADD COLUMN IF NOT EXISTS banner_repeat character varying(50) DEFAULT 'repeat'"#,
    r#"ALTER TABLE user_options ADD COLUMN IF NOT EXISTS banner_crop character varying(64) DEFAULT NULL"#,
    r#"ALTER TABLE items ADD COLUMN IF NOT EXISTS expires_at bigint DEFAULT NULL"#,
    r#"ALTER TABLE items ADD COLUMN IF NOT EXISTS width integer DEFAULT NULL"#,
    r#"ALTER TABLE items ADD COLUMN IF NOT EXISTS height integer DEFAULT NULL"#,
    r#"ALTER TABLE items ADD COLUMN IF NOT EXISTS original_filename text DEFAULT NULL"#,
    r#"ALTER TABLE items ADD COLUMN IF NOT EXISTS title text DEFAULT NULL"#,
    r#"ALTER TABLE items ADD COLUMN IF NOT EXISTS uploader_ip character varying(128) DEFAULT NULL"#,
    // private and unlisted uploads (slugs are filled in by backfill_slugs at boot)
    r#"ALTER TABLE items ADD COLUMN IF NOT EXISTS visibility smallint DEFAULT 0 NOT NULL"#,
    r#"ALTER TABLE items ADD COLUMN IF NOT EXISTS slug character varying(16) UNIQUE"#,
    r#"ALTER TABLE user_options ADD COLUMN IF NOT EXISTS default_upload_visibility smallint DEFAULT 0"#,
    // expiring uploads
    r#"CREATE INDEX IF NOT EXISTS idx_items_expires_at ON items(expires_at) WHERE ((expires_at IS NOT NULL) AND (is_purged = false))"#,
    // the reporter's IP, anonymous activity and bans
    r#"ALTER TABLE reports ADD COLUMN IF NOT EXISTS reporter_ip text"#,
    r#"ALTER TABLE comments ADD COLUMN IF NOT EXISTS ip character varying(128)"#,
    r#"ALTER TABLE meme_templates ADD COLUMN IF NOT EXISTS category character varying(100) DEFAULT 'General'"#,
    // anonymous accounts (identities, passkeys, hardware fingerprint bans)
    r#"CREATE TABLE IF NOT EXISTS anon_identities (
      id SERIAL PRIMARY KEY,
      user_id integer NOT NULL REFERENCES "user"(id) ON DELETE CASCADE,
      pubkey text UNIQUE,
      fingerprint text UNIQUE,
      credential_id text UNIQUE,
      created_at timestamp with time zone DEFAULT now(),
      last_seen timestamp with time zone DEFAULT now(),
      created_ip character varying(128),
      last_ip character varying(128),
      hw_fingerprint character varying(128)
    )"#,
    r#"CREATE INDEX IF NOT EXISTS idx_anon_identities_user_id ON anon_identities(user_id)"#,
    r#"CREATE INDEX IF NOT EXISTS idx_anon_identities_hw ON anon_identities(hw_fingerprint)"#,
    // anonymous activity and bans
    r#"CREATE TABLE IF NOT EXISTS anon_activity_log (
      id SERIAL PRIMARY KEY,
      user_id integer NOT NULL,
      fingerprint character varying(128),
      hw_fingerprint character varying(128),
      action character varying(64) NOT NULL,
      target_id integer,
      ip character varying(128),
      user_agent text,
      details jsonb,
      created_at timestamp with time zone DEFAULT now()
    )"#,
    r#"CREATE INDEX IF NOT EXISTS idx_anon_act_user_id ON anon_activity_log(user_id)"#,
    r#"CREATE INDEX IF NOT EXISTS idx_anon_act_action ON anon_activity_log(action)"#,
    r#"CREATE INDEX IF NOT EXISTS idx_anon_act_ip ON anon_activity_log(ip)"#,
    r#"CREATE INDEX IF NOT EXISTS idx_anon_act_created ON anon_activity_log(created_at)"#,
    r#"CREATE INDEX IF NOT EXISTS idx_anon_activity_hw ON anon_activity_log(hw_fingerprint)"#,
    r#"CREATE TABLE IF NOT EXISTS banned_ips (
      id SERIAL PRIMARY KEY,
      ip character varying(128) NOT NULL UNIQUE,
      ip_hash character varying(128),
      reason text DEFAULT 'Banned by administrator',
      banned_by integer,
      created_at timestamp with time zone DEFAULT now(),
      expires_at timestamp with time zone
    )"#,
    r#"CREATE INDEX IF NOT EXISTS idx_banned_ips_hash ON banned_ips(ip_hash)"#,
    r#"CREATE TABLE IF NOT EXISTS banned_fingerprints (
      id SERIAL PRIMARY KEY,
      fingerprint character varying(128) NOT NULL UNIQUE,
      pubkey text,
      reason text DEFAULT 'Banned by administrator',
      banned_by integer,
      created_at timestamp with time zone DEFAULT now(),
      expires_at timestamp with time zone
    )"#,
    r#"CREATE TABLE IF NOT EXISTS banned_hardware_fingerprints (
      id SERIAL PRIMARY KEY,
      hw_fingerprint character varying(128) NOT NULL UNIQUE,
      banned_by integer REFERENCES "user"(id) ON DELETE SET NULL,
      reason text,
      created_at timestamp with time zone DEFAULT now() NOT NULL,
      expires_at timestamp with time zone
    )"#,
    r#"CREATE INDEX IF NOT EXISTS idx_banned_hw_expires ON banned_hardware_fingerprints(expires_at)"#,
    // recommendations: a user's affinity to tags
    r#"CREATE TABLE IF NOT EXISTS user_tag_affinity (
      user_id integer NOT NULL REFERENCES "user"(id) ON DELETE CASCADE,
      tag_id integer NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
      score real DEFAULT 0.0,
      interaction_count integer DEFAULT 1,
      last_interacted timestamp with time zone DEFAULT now(),
      PRIMARY KEY (user_id, tag_id)
    )"#,
    r#"CREATE INDEX IF NOT EXISTS idx_user_tag_affinity_user_score ON user_tag_affinity(user_id, score DESC)"#,
    r#"CREATE TABLE IF NOT EXISTS user_creator_affinity (
      user_id integer NOT NULL REFERENCES "user"(id) ON DELETE CASCADE,
      creator_username text NOT NULL,
      score real DEFAULT 0.0,
      interaction_count integer DEFAULT 1,
      last_interacted timestamp with time zone DEFAULT now(),
      PRIMARY KEY (user_id, creator_username)
    )"#,
    r#"CREATE INDEX IF NOT EXISTS idx_user_creator_affinity_user_score ON user_creator_affinity(user_id, score DESC)"#,
    r#"ALTER TABLE anon_activity_log ALTER COLUMN ip DROP NOT NULL"#,
    r#"ALTER TABLE items ADD COLUMN IF NOT EXISTS is_album boolean DEFAULT false"#,
    r#"ALTER TABLE items ADD COLUMN IF NOT EXISTS album_count integer DEFAULT 0"#,
    r#"CREATE TABLE IF NOT EXISTS album_items (
      id SERIAL PRIMARY KEY,
      item_id INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
      dest CHARACTER VARYING(60) NOT NULL,
      mime CHARACTER VARYING(100) NOT NULL,
      size INTEGER NOT NULL,
      checksum CHARACTER VARYING(255) NOT NULL,
      phash TEXT,
      width INTEGER,
      height INTEGER,
      order_index INTEGER NOT NULL DEFAULT 0,
      created_at TIMESTAMP WITH TIME ZONE DEFAULT NOW()
    )"#,
    r#"CREATE INDEX IF NOT EXISTS idx_album_items_item_id ON album_items(item_id, order_index ASC)"#,
    r#"ALTER TABLE album_items ADD COLUMN IF NOT EXISTS slug character varying(60) DEFAULT NULL"#,
    r#"CREATE INDEX IF NOT EXISTS idx_album_items_slug ON album_items(slug)"#,
    r#"CREATE INDEX IF NOT EXISTS idx_album_items_dest ON album_items(dest)"#,
    r#"CREATE TABLE IF NOT EXISTS album_items_tags_assign (
      album_item_id INTEGER NOT NULL REFERENCES album_items(id) ON DELETE CASCADE,
      tag_id INTEGER NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
      user_id INTEGER REFERENCES "user"(id) ON DELETE SET DEFAULT,
      created_at TIMESTAMP WITH TIME ZONE DEFAULT NOW(),
      PRIMARY KEY (album_item_id, tag_id)
    )"#,
    r#"CREATE INDEX IF NOT EXISTS idx_album_items_tags_assign_tag_id ON album_items_tags_assign(tag_id)"#,
    r#"CREATE INDEX IF NOT EXISTS idx_album_items_tags_assign_album_item_id ON album_items_tags_assign(album_item_id)"#,
    // chat uploads for external clients were removed
    r#"DROP TABLE IF EXISTS chat_uploads"#,
    r#"DROP TABLE IF EXISTS upload_api_keys"#,
    // the xD score was removed
    r#"DROP TRIGGER IF EXISTS trg_comments_xd_score ON comments"#,
    r#"DROP FUNCTION IF EXISTS trg_update_xd_score()"#,
    r#"DROP FUNCTION IF EXISTS update_item_xd_score(bigint)"#,
    r#"DROP INDEX IF EXISTS idx_items_xd_score"#,
    r#"ALTER TABLE items DROP COLUMN IF EXISTS xd_score"#,
    r#"ALTER TABLE user_options DROP COLUMN IF EXISTS min_xd_score"#,
    // passkeys (webauthn-rs)
    r#"CREATE TABLE IF NOT EXISTS webauthn_credentials (
      id serial PRIMARY KEY,
      user_id integer NOT NULL REFERENCES "user"(id) ON DELETE CASCADE,
      cred_id text NOT NULL UNIQUE,
      user_handle uuid NOT NULL,
      passkey jsonb NOT NULL,
      name text,
      aaguid text,
      created_at timestamp with time zone DEFAULT now() NOT NULL,
      last_used timestamp with time zone DEFAULT now()
    )"#,
    r#"CREATE INDEX IF NOT EXISTS idx_webauthn_credentials_user_id ON webauthn_credentials(user_id)"#,
    // routes/wordfilter.mjs created its table at startup
    r#"CREATE TABLE IF NOT EXISTS public.wordfilter (
      id SERIAL PRIMARY KEY,
      word VARCHAR(255) NOT NULL UNIQUE,
      replacement VARCHAR(255) NOT NULL,
      created_at TIMESTAMPTZ DEFAULT NOW()
    )"#,
    // URL metadata cache (routes/apiv2/index.mjs)
    r#"CREATE TABLE IF NOT EXISTS meta_cache (
      url TEXT PRIMARY KEY,
      data JSONB,
      created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP
    )"#,
    // the passkey that opened a session
    r#"ALTER TABLE user_sessions ADD COLUMN IF NOT EXISTS passkey_credential_id TEXT"#,
    // report categories
    r#"ALTER TABLE reports ADD COLUMN IF NOT EXISTS categories text[] DEFAULT '{}'"#,
    // invite requests: anonymous users asking admins for an invite token
    r#"CREATE TABLE IF NOT EXISTS invite_requests (
      id SERIAL PRIMARY KEY,
      user_id INTEGER REFERENCES "user"(id) ON DELETE SET NULL,
      fingerprint VARCHAR(128) NOT NULL,
      ip_hash VARCHAR(128),
      reason TEXT DEFAULT '',
      status VARCHAR(16) DEFAULT 'pending' CHECK (status IN ('pending', 'approved', 'denied', 'revoked')),
      token_id INTEGER REFERENCES invite_tokens(id) ON DELETE SET NULL,
      reviewed_by INTEGER REFERENCES "user"(id) ON DELETE SET NULL,
      reviewed_at TIMESTAMP WITH TIME ZONE,
      created_at TIMESTAMP WITH TIME ZONE DEFAULT NOW()
    )"#,
    r#"CREATE INDEX IF NOT EXISTS idx_invite_requests_fingerprint ON invite_requests(fingerprint)"#,
    r#"CREATE INDEX IF NOT EXISTS idx_invite_requests_status ON invite_requests(status)"#,
    r#"CREATE INDEX IF NOT EXISTS idx_invite_requests_pending ON invite_requests(created_at) WHERE (status = 'pending')"#,
    // account applications: guests applying for an account with a message
    // instead of an invite token (the "user" row is created when an admin approves)
    r#"CREATE TABLE IF NOT EXISTS account_applications (
      id SERIAL PRIMARY KEY,
      login VARCHAR(255) NOT NULL,
      username VARCHAR(255) NOT NULL,
      password TEXT NOT NULL DEFAULT '',
      email TEXT,
      message TEXT NOT NULL DEFAULT '',
      ip_hash VARCHAR(128),
      status VARCHAR(16) NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'approved', 'denied')),
      user_id INTEGER REFERENCES "user"(id) ON DELETE SET NULL,
      reviewed_by INTEGER REFERENCES "user"(id) ON DELETE SET NULL,
      reviewed_at TIMESTAMP WITH TIME ZONE,
      created_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW()
    )"#,
    r#"CREATE UNIQUE INDEX IF NOT EXISTS idx_account_applications_pending_login ON account_applications(login) WHERE (status = 'pending')"#,
    r#"CREATE INDEX IF NOT EXISTS idx_account_applications_login ON account_applications(login)"#,
    r#"CREATE INDEX IF NOT EXISTS idx_account_applications_status ON account_applications(status, created_at)"#,
    // an account application made with a passkey besides the
    // password keeps the passkey (webauthn::NewPasskey) until an admin approves it
    r#"ALTER TABLE account_applications ADD COLUMN IF NOT EXISTS passkey JSONB"#,
    // items without a visibility become public, then the column is NOT NULL (only touches the table once)
    r#"DO $$ BEGIN
      IF EXISTS (SELECT 1 FROM information_schema.columns
                 WHERE table_schema = 'public' AND table_name = 'items' AND column_name = 'visibility' AND is_nullable = 'YES') THEN
        UPDATE items SET visibility = 0 WHERE visibility IS NULL;
        ALTER TABLE items ALTER COLUMN visibility SET NOT NULL;
      END IF;
    END $$"#,
    // older comment poll tables: votes keyed by (poll_id, user_id) without an id, missing constraints
    r#"DO $$ BEGIN
      IF NOT EXISTS (SELECT 1 FROM information_schema.columns
                     WHERE table_schema = 'public' AND table_name = 'comment_poll_votes' AND column_name = 'id') THEN
        ALTER TABLE comment_poll_votes DROP CONSTRAINT IF EXISTS comment_poll_votes_pkey;
        DROP INDEX IF EXISTS uq_cpv_poll_user;
        ALTER TABLE comment_poll_votes ADD COLUMN id SERIAL PRIMARY KEY;
        ALTER TABLE comment_poll_votes ADD CONSTRAINT comment_poll_votes_poll_id_user_id_key UNIQUE (poll_id, user_id);
      END IF;
      IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'comment_poll_votes_user_id_fkey') THEN
        DELETE FROM comment_poll_votes v WHERE NOT EXISTS (SELECT 1 FROM "user" u WHERE u.id = v.user_id);
        ALTER TABLE comment_poll_votes ADD CONSTRAINT comment_poll_votes_user_id_fkey FOREIGN KEY (user_id) REFERENCES "user"(id) ON DELETE CASCADE;
      END IF;
      IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'comment_polls_comment_id_key') THEN
        ALTER TABLE comment_polls ADD CONSTRAINT comment_polls_comment_id_key UNIQUE (comment_id);
      END IF;
      IF EXISTS (SELECT 1 FROM information_schema.columns
                 WHERE table_schema = 'public' AND table_name = 'comment_poll_options' AND column_name = 'sort_order' AND is_nullable = 'YES') THEN
        UPDATE comment_poll_options SET sort_order = 0 WHERE sort_order IS NULL;
        ALTER TABLE comment_poll_options ALTER COLUMN sort_order SET NOT NULL;
      END IF;
    END $$"#,
    r#"CREATE INDEX IF NOT EXISTS idx_comment_poll_options_poll ON comment_poll_options(poll_id)"#,
    r#"CREATE INDEX IF NOT EXISTS idx_comment_poll_votes_poll ON comment_poll_votes(poll_id)"#,
    r#"CREATE INDEX IF NOT EXISTS idx_comment_poll_votes_user ON comment_poll_votes(user_id)"#,
    // older defaults and column types
    r#"ALTER TABLE user_options ALTER COLUMN comment_display_mode SET DEFAULT 1"#,
    r#"ALTER TABLE user_options ALTER COLUMN username_color TYPE character varying"#,
    r#"ALTER TABLE dm_attachments ALTER COLUMN expires_at SET DEFAULT (now() + '90 days'::interval)"#,
    // no longer used: old views over items, tag aliases, the tags_nsfp table (NSFP tags are `nsfp` in
    // the config), the old Node passkey table (passkeys live in webauthn_credentials) and versioned TOS
    r#"DROP VIEW IF EXISTS items_li"#,
    r#"DROP VIEW IF EXISTS items_sfw"#,
    r#"DROP TABLE IF EXISTS tags_nsfp"#,
    r#"DROP TABLE IF EXISTS tags_alias"#,
    r#"DROP TABLE IF EXISTS passkey_credentials"#,
    r#"DROP TABLE IF EXISTS user_tos_first_seen"#,
    r#"DROP TABLE IF EXISTS user_tos_acceptance"#,
    r#"DROP TABLE IF EXISTS tos_versions"#,
    // plain indexes that repeat the index of a UNIQUE constraint (dropped only while that constraint exists)
    r#"DO $$ DECLARE p text[]; BEGIN
      FOREACH p SLICE 1 IN ARRAY ARRAY[
        ['idx_items_slug', 'items_slug_key'],
        ['idx_anon_identities_credential_id', 'anon_identities_credential_id_key'],
        ['idx_anon_identities_fingerprint', 'anon_identities_fingerprint_key'],
        ['idx_anon_identities_pubkey', 'anon_identities_pubkey_key'],
        ['idx_banned_fp_fp', 'banned_fingerprints_fingerprint_key'],
        ['idx_banned_hw_fp', 'banned_hardware_fingerprints_hw_fingerprint_key'],
        ['idx_banned_ips_ip', 'banned_ips_ip_key'],
        ['idx_comment_polls_comment_id', 'comment_polls_comment_id_key'],
        ['idx_link_token_token', 'link_token_token_key'],
        ['idx_user_api_keys_api_key', 'user_api_keys_api_key_key']
      ] LOOP
        IF EXISTS (SELECT 1 FROM pg_constraint WHERE conname = p[2] AND connamespace = 'public'::regnamespace) THEN
          EXECUTE format('DROP INDEX IF EXISTS public.%I', p[1]);
        END IF;
      END LOOP;
    END $$"#,
    r#"DROP INDEX IF EXISTS idx_user_halls_assign_item_id"#,
    r#"DROP INDEX IF EXISTS idx_user_halls_assign_user_id"#,
    // /b/<dest> lookups (media_gate)
    r#"CREATE INDEX IF NOT EXISTS idx_items_dest ON items(dest)"#,
    // user_video_views by item (its foreign key, deleting an item)
    r#"CREATE INDEX IF NOT EXISTS idx_user_video_views_video_id ON user_video_views(video_id)"#,
    // Views (routes/apiv2/views.rs): one counter per item, started once from the per-user counts
    r#"DO $$ BEGIN
      IF NOT EXISTS (SELECT 1 FROM information_schema.columns
                     WHERE table_schema = 'public' AND table_name = 'items' AND column_name = 'views') THEN
        ALTER TABLE items ADD COLUMN views bigint DEFAULT 0 NOT NULL;
        UPDATE items SET views = s.total
          FROM (SELECT video_id, sum(view_count)::bigint AS total FROM user_video_views GROUP BY video_id) s
          WHERE items.id = s.video_id;
      END IF;
    END $$"#,
    // who saw an item lately (a user id, or a guest's daily hash): one view per viewer per window
    r#"CREATE TABLE IF NOT EXISTS item_view_marks (
      item_id integer NOT NULL,
      viewer character varying(80) NOT NULL,
      seen_at timestamp with time zone DEFAULT now() NOT NULL,
      CONSTRAINT item_view_marks_pkey PRIMARY KEY (item_id, viewer),
      CONSTRAINT item_view_marks_item_id_fkey FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
    )"#,
    r#"CREATE INDEX IF NOT EXISTS idx_item_view_marks_seen_at ON item_view_marks(seen_at)"#,
    // Play time of videos and songs in seconds (media/duration.rs fills it; 0 = unknown)
    r#"ALTER TABLE items ADD COLUMN IF NOT EXISTS duration real"#,
    r#"CREATE INDEX IF NOT EXISTS idx_items_duration_missing ON items(id) WHERE duration IS NULL"#,
    // Website font weight (100-900, NULL: the font's own) and text size (percent, NULL: 100)
    r#"ALTER TABLE user_options ADD COLUMN IF NOT EXISTS font_weight smallint"#,
    // Text size per frontend ({"<frontend>": percent, 100 = default}). The old single font_size
    // (one size for every frontend) becomes the default frontend's (f0ckm) entry, then goes.
    r#"ALTER TABLE user_options ADD COLUMN IF NOT EXISTS font_sizes jsonb"#,
    r#"DO $$ BEGIN
        IF EXISTS (SELECT 1 FROM information_schema.columns WHERE table_name = 'user_options' AND column_name = 'font_size') THEN
            UPDATE user_options SET font_sizes = jsonb_build_object('f0ckm', font_size) || coalesce(font_sizes, '{}'::jsonb)
                WHERE font_size IS NOT NULL;
            ALTER TABLE user_options DROP COLUMN font_size;
        END IF;
    END $$"#,
    // Burn after read (burn.rs): only the first viewer sees the item; burn_claim is the sha256 of
    // that viewer's f0ck_burn cookie
    r#"ALTER TABLE items ADD COLUMN IF NOT EXISTS burn_after_read boolean DEFAULT false NOT NULL"#,
    r#"ALTER TABLE items ADD COLUMN IF NOT EXISTS burn_claim text"#,
    // Items mirrored from a remote f0ck (remote.rs): the remote's id and file name per item
    r#"CREATE TABLE IF NOT EXISTS remote_items (
      item_id integer NOT NULL,
      source character varying(255) NOT NULL,
      remote_id integer NOT NULL,
      remote_dest character varying(255) NOT NULL,
      synced_at bigint DEFAULT 0 NOT NULL,
      CONSTRAINT remote_items_pkey PRIMARY KEY (item_id),
      CONSTRAINT remote_items_source_remote_id_key UNIQUE (source, remote_id),
      CONSTRAINT remote_items_item_id_fkey FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
    )"#,
    // Accounts remote.rs made for remote users (only these are ever deleted by purge/cleanup)
    r#"CREATE TABLE IF NOT EXISTS remote_users (
      user_id integer NOT NULL,
      source character varying(255) NOT NULL,
      CONSTRAINT remote_users_pkey PRIMARY KEY (user_id),
      CONSTRAINT remote_users_user_id_fkey FOREIGN KEY (user_id) REFERENCES "user"(id) ON DELETE CASCADE
    )"#,
    // favorites' primary key starts with user_id: lookups by item (an item's favs, deleting an
    // item) scanned the whole key
    r#"CREATE INDEX IF NOT EXISTS idx_favorites_item_id ON favorites(item_id)"#,
    // tag lookups by name (`normalized = (select slugify($1))`) scanned every tag
    r#"CREATE INDEX IF NOT EXISTS idx_tags_normalized ON tags(normalized)"#,
    // Per-user permission overrides ({"comment": false, ...}), see crate::perms
    r#"ALTER TABLE "user" ADD COLUMN IF NOT EXISTS permissions jsonb DEFAULT '{}'::jsonb NOT NULL"#,
    // Rating proposals: a "wrong rating" report can carry the rating the reporter suggests (sfw/nsfw/nsfl)
    r#"ALTER TABLE reports ADD COLUMN IF NOT EXISTS proposed_rating text"#,
    // Audit log: an entry's target history (`/mod/audit?target_type=..&target_id=..`)
    r#"CREATE INDEX IF NOT EXISTS idx_audit_log_target ON audit_log(target_type, target_id)"#,
    // Scraper guard (scraper_guard.rs): per client and hour what it fetched, for the admin page
    r#"CREATE TABLE IF NOT EXISTS scraper_activity (
      hour timestamp with time zone NOT NULL,
      client character varying(80) NOT NULL,
      user_id integer,
      onion boolean DEFAULT false NOT NULL,
      requests integer DEFAULT 0 NOT NULL,
      items integer DEFAULT 0 NOT NULL,
      files integer DEFAULT 0 NOT NULL,
      thumbs integer DEFAULT 0 NOT NULL,
      assets integer DEFAULT 0 NOT NULL,
      pages integer DEFAULT 0 NOT NULL,
      api integer DEFAULT 0 NOT NULL,
      referer integer DEFAULT 0 NOT NULL,
      peak integer DEFAULT 0 NOT NULL,
      ua_class character varying(16),
      user_agent character varying(255),
      CONSTRAINT scraper_activity_pkey PRIMARY KEY (hour, client),
      CONSTRAINT scraper_activity_user_id_fkey FOREIGN KEY (user_id) REFERENCES "user"(id) ON DELETE SET NULL
    )"#,
    r#"CREATE INDEX IF NOT EXISTS idx_scraper_activity_client ON scraper_activity(client, hour)"#,
    // Scraper guard blocks (enforced = false: log-only mode, the client would have been blocked)
    r#"CREATE TABLE IF NOT EXISTS scraper_blocks (
      client character varying(80) NOT NULL,
      created_at timestamp with time zone DEFAULT now() NOT NULL,
      user_id integer,
      onion boolean DEFAULT false NOT NULL,
      user_agent character varying(255),
      estimate integer NOT NULL,
      limit_at integer NOT NULL,
      enforced boolean DEFAULT true NOT NULL,
      expires_at timestamp with time zone NOT NULL,
      lifted_at timestamp with time zone,
      lifted_by integer,
      CONSTRAINT scraper_blocks_pkey PRIMARY KEY (client, created_at),
      CONSTRAINT scraper_blocks_user_id_fkey FOREIGN KEY (user_id) REFERENCES "user"(id) ON DELETE SET NULL,
      CONSTRAINT scraper_blocks_lifted_by_fkey FOREIGN KEY (lifted_by) REFERENCES "user"(id) ON DELETE SET NULL
    )"#,
    r#"CREATE INDEX IF NOT EXISTS idx_scraper_blocks_expires_at ON scraper_blocks(expires_at)"#,
    // API keys are stored as SHA-256 only (key_tail: the last 8 characters, for the settings page).
    // Hashes the existing keys in place, so they keep working. `ALTER COLUMN ... TYPE ... USING`
    // rewrites the table and drops the column's statistics; after an UPDATE the plain keys would
    // stay in dead rows and in pg_statistic. The rename in the same transaction is what makes it
    // run once: a hash is never hashed again (checked again under the lock, another process may
    // have done it meanwhile).
    r#"DO $$ DECLARE
      has_plain CONSTANT text := 'SELECT EXISTS (SELECT 1 FROM information_schema.columns
        WHERE table_schema = ''public'' AND table_name = ''user_api_keys'' AND column_name = ''api_key'')';
      plain boolean;
    BEGIN
      EXECUTE has_plain INTO plain;
      IF NOT plain THEN RETURN; END IF;
      LOCK TABLE public.user_api_keys IN ACCESS EXCLUSIVE MODE;
      EXECUTE has_plain INTO plain;
      IF NOT plain THEN RETURN; END IF;

      ALTER TABLE public.user_api_keys ADD COLUMN key_tail text;
      UPDATE public.user_api_keys SET key_tail = right(api_key, 8);
      ALTER TABLE public.user_api_keys
        ALTER COLUMN api_key TYPE text USING encode(sha256(convert_to(api_key, 'UTF8')), 'hex'),
        ALTER COLUMN key_tail SET NOT NULL;
      ALTER TABLE public.user_api_keys RENAME COLUMN api_key TO key_hash;
      DROP INDEX IF EXISTS public.idx_user_api_keys_api_key;
      IF EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'user_api_keys_api_key_key' AND conrelid = 'public.user_api_keys'::regclass) THEN
        ALTER TABLE public.user_api_keys RENAME CONSTRAINT user_api_keys_api_key_key TO user_api_keys_key_hash_key;
      ELSE
        ALTER TABLE public.user_api_keys ADD CONSTRAINT user_api_keys_key_hash_key UNIQUE (key_hash);
      END IF;
    END $$"#,
];

/// A `migrations/NNNN_name.sql` file.
#[derive(Debug, Clone)]
pub struct Numbered {
    pub version: i32,
    pub name: String,
    pub sql: String,
    /// false when the file starts with `-- no-transaction`
    pub transaction: bool,
}

/// Every numbered migration in `<base>/migrations`, in order. Names are `NNNN_words.sql` (four
/// digits, unique); anything else in the folder (the schema, notes) is not a migration.
pub fn numbered(base: &Path) -> Result<Vec<Numbered>> {
    let dir = base.join("migrations");
    let mut out = Vec::new();
    for entry in std::fs::read_dir(&dir).with_context(|| format!("{}", dir.display()))? {
        let path = entry?.path();
        let Some(file) = path.file_name().and_then(|f| f.to_str()) else { continue };
        let Some(stem) = file.strip_suffix(".sql") else { continue };
        let Some((num, name)) = stem.split_once('_') else { continue };
        if num.len() != 4 || !num.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_') {
            bail!("migrations/{file}: the name after the number must be lowercase words joined by _");
        }
        let sql = std::fs::read_to_string(&path).with_context(|| format!("migrations/{file}"))?;
        let transaction = !sql.lines().next().is_some_and(|l| l.trim() == "-- no-transaction");
        out.push(Numbered { version: num.parse()?, name: stem.to_string(), sql, transaction });
    }
    out.sort_by_key(|m| m.version);
    if let Some(w) = out.windows(2).find(|w| w[0].version == w[1].version) {
        bail!("migrations/{}.sql and {}.sql have the same number", w[0].name, w[1].name);
    }
    Ok(out)
}

/// The table numbered migrations are recorded in (also in f0ckm_schema.sql).
const TABLE: &str = "CREATE TABLE IF NOT EXISTS public.schema_migrations (
    version integer PRIMARY KEY,
    name text NOT NULL,
    applied_at timestamp with time zone DEFAULT now() NOT NULL
)";
/// Held while numbered migrations run, so two servers starting at once don't both run one.
const LOCK: i64 = 0x0066_3063_6b6d_6967; // "f0ckmig" in ASCII

/// Runs the numbered migrations this database hasn't had, in order; returns how many ran.
pub async fn run_numbered(db: &sqlx::PgPool, base: &Path) -> Result<usize> {
    let all = numbered(base)?;
    let mut conn = db.acquire().await?;
    sqlx::raw_sql(TABLE).execute(&mut *conn).await.context("schema_migrations")?;
    sqlx::query("SELECT pg_advisory_lock($1)").bind(LOCK).execute(&mut *conn).await?;
    let result = async {
        let done: Vec<i32> = sqlx::query_scalar("SELECT version FROM schema_migrations").fetch_all(&mut *conn).await?;
        let mut ran = 0;
        for m in all.iter().filter(|m| !done.contains(&m.version)) {
            tracing::info!("[BOOT] migration {}", m.name);
            let record = sqlx::query("INSERT INTO schema_migrations (version, name) VALUES ($1, $2)").bind(m.version).bind(&m.name);
            let sql = sqlx::AssertSqlSafe(m.sql.as_str());
            if m.transaction {
                let mut tx = sqlx::Connection::begin(&mut *conn).await?;
                sqlx::raw_sql(sql).execute(&mut *tx).await.with_context(|| format!("migration {} failed (rolled back)", m.name))?;
                record.execute(&mut *tx).await?;
                tx.commit().await?;
            } else {
                sqlx::raw_sql(sql).execute(&mut *conn).await.with_context(|| format!("migration {} failed", m.name))?;
                record.execute(&mut *conn).await?;
            }
            ran += 1;
        }
        anyhow::Ok(ran)
    }
    .await;
    let _ = sqlx::query("SELECT pg_advisory_unlock($1)").bind(LOCK).execute(&mut *conn).await;
    result
}

/// A fresh database (built from f0ckm_schema.sql) already has what every numbered migration adds.
pub async fn mark_all_applied(db: &sqlx::PgPool, base: &Path) -> Result<()> {
    sqlx::raw_sql(TABLE).execute(db).await?;
    for m in numbered(base)? {
        sqlx::query("INSERT INTO schema_migrations (version, name) VALUES ($1, $2) ON CONFLICT (version) DO NOTHING")
            .bind(m.version)
            .bind(&m.name)
            .execute(db)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    /// How many statements the baseline had when it was frozen (2026-12-03). Lower it when a
    /// statement is dropped; never raise it.
    const BASELINE: usize = 114;

    #[test]
    fn one_statement_each() {
        for m in super::STARTUP_MIGRATIONS {
            assert!(!m.contains("r#\"") && !m.contains("\"#"), "merged statements: {m}");
            assert!(m.matches("CREATE TABLE").count() <= 1, "more than one CREATE TABLE: {m}");
        }
    }

    /// New database changes go into numbered files, never into the baseline.
    #[test]
    fn the_baseline_is_frozen() {
        assert!(super::STARTUP_MIGRATIONS.len() <= BASELINE, "STARTUP_MIGRATIONS grew: put the change in migrations/NNNN_name.sql");
    }

    #[test]
    fn numbered_files_are_well_formed() {
        let base = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
        let all = super::numbered(&base).unwrap();
        assert!(!all.is_empty());
        for (i, m) in all.iter().enumerate() {
            assert_eq!(m.version, i as i32 + 1, "{}: numbers go 0001, 0002, ... without gaps", m.name);
        }
    }
}
