//! Passkeys (WebAuthn) on top of `webauthn-rs`.
//!
//! Replaces the hand-rolled ES256 verifier of the Node server (src/inc/webauthn.mjs). Credentials are
//! serialized `webauthn_rs::prelude::Passkey` values in `webauthn_credentials`; the old
//! `passkey_credentials` table is dropped at startup.
//!
//! Ceremony state stays on the server: `start_*` stores it in memory keyed by the challenge it sent
//! (5-minute expiry, single use, bounded), `take_for` removes it again (found by the challenge in the
//! signed clientDataJSON, falling back to the body's `challenge`). The HTTP API keeps the old flat
//! JSON shapes (`options.challenge`, `options.rp`, …; finish bodies with `challenge`, `credentialId`,
//! `clientDataJSON`, …); logins additionally send `userHandle`, which is checked when present.
//!
//! rpId: the configured domain (`websrv.passkey_rp_id`, else `main.url.domain`); requests to
//! localhost use `localhost` (any port) for development. The old code took the rpId from the Host
//! header for every request.

use crate::config::Config;
use crate::db::{Row, RowExt};
use crate::http::Req;
use crate::sql;
use crate::state::AppState;
use dashmap::DashMap;
use serde_json::Value;
use std::time::{Duration, Instant};
use uuid::Uuid;

const CEREMONY_TTL: Duration = Duration::from_secs(5 * 60);
/// Upper bound on outstanding ceremonies (the begin endpoints are unauthenticated).
const MAX_PENDING: usize = 50_000;

/// A started registration or authentication, waiting for the browser's answer.
pub struct Pending {
    /// `anon-register`, `anon-auth`, `anon-add`, `user-register`, `user-login`, `signup`
    pub kind: String,
    pub user_id: Option<i64>,
    pub user_handle: Option<Uuid>,
    /// Data the ceremony carries to its finish (`signup`: the checked registration form)
    pub extra: Option<Value>,
    rp_id: String,
    state: backend::State,
}

static PENDING: once_cell::sync::Lazy<DashMap<String, (Instant, Pending)>> = once_cell::sync::Lazy::new(DashMap::new);

/// Ceremonies a client (IPv4 address / IPv6 /64) may start per minute. Without it anyone could fill
/// [`PENDING`] and lock everybody out of passkey login and anonymous sign-up.
const STARTS_PER_CLIENT_MINUTE: u32 = 20;
static STARTS: once_cell::sync::Lazy<DashMap<String, (Instant, u32)>> = once_cell::sync::Lazy::new(DashMap::new);

fn start_allowed(req: &Req) -> anyhow::Result<()> {
    let now = Instant::now();
    let mut e = STARTS.entry(crate::security::rate_key(&req.real_ip())).or_insert((now, 0));
    if now.duration_since(e.0) >= Duration::from_secs(60) {
        *e = (now, 0);
    }
    e.1 += 1;
    if e.1 > STARTS_PER_CLIENT_MINUTE {
        anyhow::bail!("Too many passkey requests, try again in a minute");
    }
    Ok(())
}

/// How long a passkey confirmation (`/passkeys/confirm`) lets a session make account changes that
/// otherwise need the current password (see `apiv2::settings::reauth_check`).
const CONFIRM_TTL: Duration = Duration::from_secs(5 * 60);
/// Session id (`user_sessions.id`) → when its passkey confirmation expires. In memory: a restart
/// only means confirming again.
static CONFIRMED: once_cell::sync::Lazy<DashMap<i64, Instant>> = once_cell::sync::Lazy::new(DashMap::new);

pub fn mark_confirmed(sess_id: i64) {
    if sess_id != 0 {
        CONFIRMED.insert(sess_id, Instant::now() + CONFIRM_TTL);
    }
}

pub fn recently_confirmed(sess_id: i64) -> bool {
    sess_id != 0 && CONFIRMED.get(&sess_id).is_some_and(|e| *e > Instant::now())
}

fn prune() {
    let now = Instant::now();
    PENDING.retain(|_, (exp, _)| *exp > now);
    CONFIRMED.retain(|_, exp| *exp > now);
    STARTS.retain(|_, (start, _)| now.duration_since(*start) < Duration::from_secs(60));
}

fn remember(challenge: String, p: Pending) -> anyhow::Result<()> {
    if PENDING.len() >= MAX_PENDING {
        prune();
        if PENDING.len() >= MAX_PENDING {
            anyhow::bail!("Too many pending passkey requests, try again later");
        }
    }
    PENDING.insert(challenge, (Instant::now() + CEREMONY_TTL, p));
    Ok(())
}

/// The challenge the authenticator signed: `challenge` of the base64url `clientDataJSON`.
fn signed_challenge(client_data_json: &str) -> Option<String> {
    use base64::Engine;
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(client_data_json.trim().trim_end_matches('=')).ok()?;
    let v: Value = serde_json::from_slice(&raw).ok()?;
    let c = v.get("challenge")?.as_str()?.trim_end_matches('=');
    // the spec says base64url; normalise a plain-base64 one
    Some(
        c.chars()
            .map(|ch| match ch {
                '+' => '-',
                '/' => '_',
                ch => ch,
            })
            .collect(),
    )
}

/// The ceremony a finish body answers, found by the challenge inside its signed `clientDataJSON`
/// (falling back to the body's `challenge` field). Some passkey apps (Bitwarden on Android) can hand
/// the browser an answer to an earlier request of the same page; that ceremony is still a valid,
/// single-use one of ours, while the body's `challenge` names the newest request.
pub fn take_for(body: &Value) -> Result<Pending, &'static str> {
    let sent = body.get("challenge").and_then(Value::as_str).unwrap_or("");
    let signed = body.get("clientDataJSON").and_then(Value::as_str).and_then(signed_challenge);
    match signed {
        Some(c) if c != sent => {
            tracing::warn!("[PASSKEYS] client answered challenge {c}, page sent {sent}");
            take(&c)
        }
        Some(c) => take(&c),
        None => take(sent),
    }
}

/// Remove and return the ceremony started with `challenge` (single use).
fn take(challenge: &str) -> Result<Pending, &'static str> {
    let Some((_, (exp, p))) = PENDING.remove(challenge) else { return Err("Challenge not found or expired") };
    if Instant::now() > exp {
        return Err("Challenge expired");
    }
    Ok(p)
}

/// Periodic cleanup of expired ceremonies.
pub fn spawn_cleanup() {
    tokio::spawn(async {
        let mut iv = tokio::time::interval(Duration::from_secs(60));
        loop {
            iv.tick().await;
            prune();
        }
    });
}

// ── Relying party ───────────────────────────────────────────────────────────

/// rpId and allowed origins for a request.
pub struct Rp {
    pub id: String,
    pub name: String,
    /// Primary origin first.
    pub origins: Vec<String>,
    /// Development on localhost: accept any port.
    pub any_port: bool,
}

fn is_local(host: &str) -> bool {
    host == "localhost" || host == "127.0.0.1" || host == "[::1]" || host == "::1"
}

pub fn rp_for(cfg: &Config, req: &Req) -> Rp {
    let name = cfg.str("main.sitename").filter(|s| !s.is_empty()).unwrap_or("f0ck.dev").to_string();
    let host = req.host_without_port();
    if is_local(&host) {
        return Rp { id: "localhost".into(), name, origins: vec!["http://localhost".into(), "https://localhost".into()], any_port: true };
    }
    let id = cfg
        .str("websrv.passkey_rp_id")
        .filter(|s| !s.is_empty())
        .or_else(|| cfg.str("main.url.domain").filter(|s| !s.is_empty()))
        .unwrap_or("localhost")
        .to_string();
    let mut origins = vec![format!("https://{id}")];
    if let Value::Array(extra) = cfg.get("websrv.passkey_extra_origins") {
        origins.extend(extra.iter().filter_map(Value::as_str).map(str::to_string));
    }
    Rp { id, name, origins, any_port: false }
}

// ── Ceremonies ──────────────────────────────────────────────────────────────

pub struct StartRegistration<'a> {
    pub kind: &'a str,
    pub user_id: Option<i64>,
    pub user_handle: Uuid,
    pub user_name: &'a str,
    pub display_name: &'a str,
    /// Credential ids (base64url) the authenticator must not register again.
    pub exclude: Vec<String>,
}

/// Begin a registration; returns the `publicKey` creation options for the browser.
pub fn start_registration(cfg: &Config, req: &Req, s: StartRegistration) -> anyhow::Result<Value> {
    start_registration_with(cfg, req, s, None)
}

/// [`start_registration`] whose [`Pending`] carries `extra` to the finish (a registration with a
/// passkey keeps the checked form there until the passkey exists).
pub fn start_registration_with(cfg: &Config, req: &Req, s: StartRegistration, extra: Option<Value>) -> anyhow::Result<Value> {
    start_allowed(req)?;
    let rp = rp_for(cfg, req);
    let (options, state) = backend::start_registration(&rp, s.user_handle, s.user_name, s.display_name, &s.exclude)?;
    let challenge = options["challenge"].as_str().ok_or_else(|| anyhow::anyhow!("options without challenge"))?.to_string();
    remember(challenge, Pending { kind: s.kind.into(), user_id: s.user_id, user_handle: Some(s.user_handle), extra, rp_id: rp.id, state })?;
    Ok(options)
}

/// Begin a discoverable (username-less) login; returns the `publicKey` request options.
pub fn start_authentication(cfg: &Config, req: &Req, kind: &str) -> anyhow::Result<Value> {
    start_allowed(req)?;
    let rp = rp_for(cfg, req);
    let (options, state) = backend::start_authentication(&rp)?;
    let challenge = options["challenge"].as_str().ok_or_else(|| anyhow::anyhow!("options without challenge"))?.to_string();
    remember(challenge, Pending { kind: kind.into(), user_id: None, user_handle: None, extra: None, rp_id: rp.id, state })?;
    Ok(options)
}

/// [`start_authentication`] for a signed-in account; `extra` is carried to the finish.
pub fn start_authentication_for(cfg: &Config, req: &Req, kind: &str, user_id: i64, extra: Value) -> anyhow::Result<Value> {
    start_allowed(req)?;
    let rp = rp_for(cfg, req);
    let (options, state) = backend::start_authentication(&rp)?;
    let challenge = options["challenge"].as_str().ok_or_else(|| anyhow::anyhow!("options without challenge"))?.to_string();
    remember(challenge, Pending { kind: kind.into(), user_id: Some(user_id), user_handle: None, extra: Some(extra), rp_id: rp.id, state })?;
    Ok(options)
}

/// A verified new credential. Serializable: an application keeps it until an admin approves it.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct NewPasskey {
    pub cred_id: String,
    pub user_handle: Uuid,
    /// Serialized `Passkey`
    pub passkey: Value,
    pub aaguid: Option<String>,
}

fn field<'a>(body: &'a Value, k: &str) -> Result<&'a str, String> {
    body.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).ok_or_else(|| format!("missing {k}"))
}

/// Finish a registration with the browser's answer (`credentialId`, `clientDataJSON`, `attestationObject`).
pub fn finish_registration(cfg: &Config, req: &Req, p: Pending, body: &Value) -> Result<NewPasskey, String> {
    let rp = rp_for(cfg, req);
    if rp.id != p.rp_id {
        return Err("Passkey request was started for a different site".into());
    }
    let handle = p.user_handle.ok_or("not a registration")?;
    let (cred_id, passkey, aaguid) =
        backend::finish_registration(&rp, p.state, field(body, "credentialId")?, field(body, "clientDataJSON")?, field(body, "attestationObject")?)?;
    Ok(NewPasskey { cred_id, user_handle: handle, passkey, aaguid })
}

/// Stored credential row (`webauthn_credentials`) used to finish a login.
pub struct Stored<'a> {
    pub passkey: &'a Value,
    pub user_handle: Option<&'a str>,
}

/// Finish a discoverable login for the credential the browser picked. Returns the updated passkey
/// (counter / backup state) when it changed.
pub fn finish_authentication(cfg: &Config, req: &Req, p: Pending, body: &Value, stored: Stored) -> Result<Option<Value>, String> {
    let rp = rp_for(cfg, req);
    if rp.id != p.rp_id {
        return Err("Passkey request was started for a different site".into());
    }
    let user_handle = body.get("userHandle").and_then(Value::as_str).filter(|s| !s.is_empty());
    backend::finish_authentication(
        &rp,
        p.state,
        backend::Assertion {
            credential_id: field(body, "credentialId")?,
            client_data_json: field(body, "clientDataJSON")?,
            authenticator_data: field(body, "authenticatorData")?,
            signature: field(body, "signature")?,
            user_handle,
        },
        stored,
    )
}

// ── Storage (webauthn_credentials) ──────────────────────────────────────────

/// The user's WebAuthn user handle (shared by all of their passkeys), or a new random one.
pub async fn user_handle_for(st: &AppState, user_id: i64) -> anyhow::Result<Uuid> {
    let h = sql!("SELECT user_handle::text AS h FROM webauthn_credentials WHERE user_id = ", user_id as i32, " ORDER BY id LIMIT 1")
        .fetch_optional(&st.db)
        .await?
        .and_then(|r| r.str("h").and_then(|h| Uuid::parse_str(h).ok()));
    Ok(h.unwrap_or_else(Uuid::new_v4))
}

pub async fn credential_ids(st: &AppState, user_id: i64) -> anyhow::Result<Vec<String>> {
    Ok(sql!("SELECT cred_id FROM webauthn_credentials WHERE user_id = ", user_id as i32).fetch_all(&st.db).await?.iter().map(|r| r.string("cred_id")).collect())
}

pub async fn count(st: &AppState, user_id: i64) -> anyhow::Result<i64> {
    Ok(sql!("SELECT count(*)::int FROM webauthn_credentials WHERE user_id = ", user_id as i32).fetch_scalar::<i32, _>(&st.db).await?.unwrap_or(0) as i64)
}

/// Credential row by id: `user_id`, `passkey`, `user_handle`.
pub async fn find(st: &AppState, cred_id: &str) -> anyhow::Result<Option<Row>> {
    sql!("SELECT user_id, passkey, user_handle::text AS user_handle FROM webauthn_credentials WHERE cred_id = ", cred_id, " LIMIT 1")
        .fetch_optional(&st.db)
        .await
}

/// Whether a credential id is known (also as an anonymous identity key).
pub async fn known(st: &AppState, cred_id: &str) -> anyhow::Result<bool> {
    let n = sql!(
        "SELECT (SELECT count(*) FROM webauthn_credentials WHERE cred_id = ",
        cred_id,
        ") + (SELECT count(*) FROM anon_identities WHERE credential_id = ",
        cred_id,
        ")"
    )
    .fetch_scalar::<i64, _>(&st.db)
    .await?
    .unwrap_or(0);
    Ok(n > 0)
}

/// Store a new credential; false when the id already exists.
pub async fn store<'e, E: sqlx::PgExecutor<'e>>(db: E, user_id: i64, p: &NewPasskey, name: &str) -> anyhow::Result<bool> {
    let n = sql!(
        "INSERT INTO webauthn_credentials (user_id, cred_id, user_handle, passkey, name, aaguid) VALUES (",
        user_id as i32,
        ", ",
        p.cred_id.clone(),
        ", ",
        p.user_handle.to_string(),
        "::uuid, ",
        p.passkey.clone(),
        ", ",
        name,
        ", ",
        p.aaguid.clone(),
        ") ON CONFLICT (cred_id) DO NOTHING"
    )
    .execute(db)
    .await?;
    Ok(n > 0)
}

/// After a login: update last_used and, if it changed, the stored passkey.
pub async fn touch(st: &AppState, cred_id: &str, updated: Option<Value>) -> anyhow::Result<()> {
    let mut q = sql!("UPDATE webauthn_credentials SET last_used = NOW()");
    if let Some(p) = updated {
        q.push(", passkey = ").bind(p);
    }
    q.push(" WHERE cred_id = ").bind(cred_id);
    q.execute(&st.db).await?;
    Ok(())
}

/// Fingerprint of an anonymous identity: `SHA256:` + base64(sha256(credential id string)), unpadded.
pub fn credential_fingerprint(credential_id: &str) -> String {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let d = Sha256::digest(credential_id.as_bytes());
    format!("SHA256:{}", base64::engine::general_purpose::STANDARD.encode(d).trim_end_matches('='))
}

// ── Authenticator names ─────────────────────────────────────────────────────

const AAGUID_PROVIDERS: &[(&str, &str)] = &[
    ("d548826e79b4db40a3d811116f7e8349", "Bitwarden"),
    ("fbfc3007154e4ecc8c0b6e020557d7bd", "iCloud Keychain"),
    ("dd4ec289e01d41c9bb8970fa845d4bf2", "iCloud Keychain (Managed)"),
    ("ea9b8d664d011d213ce4b6b48cb575d4", "Google Password Manager"),
    ("adce000235bcc60a648b0b25f1f05503", "Chrome on Mac"),
    ("08987058cadc4b81b6e130de50dcbe96", "Windows Hello"),
    ("9ddd1817af5a4672a2b93e3dd95000a9", "Windows Hello"),
    ("6028b017b1d44c02b4b3afcdafc96bb2", "Windows Hello"),
    ("bada5566a7aa401fbd9645619a55120d", "1Password"),
    ("531126d6e717415c93203d9aa6981239", "Dashlane"),
    ("fdb141b25d84443e8a354698c205a502", "KeePassXC"),
    ("50726f746f6e5061737350726f746f6e", "Proton Pass"),
    ("53414d53554e47000000000000000000", "Samsung Pass"),
    // every model of Yubico's in the FIDO Alliance's register (mds3.fidoalliance.org, December 2026)
    ("03012cb74fb242e79e8da81f10e2a5e9", "YubiKey"),
    ("0a3571579b184c8a920ed156e972b2f8", "YubiKey"),
    ("0ebd9f2cf685441c8c3ea02a234a840a", "YubiKey"),
    ("19083c3d83834b18bc038f1c9ab2fd1b", "YubiKey"),
    ("1ac71f64468d4fe0bef10e5f2f551f18", "YubiKey"),
    ("20ac7a17c814483393fe539f0d5e3389", "YubiKey"),
    ("246731496c8642e798d9433fb5b73296", "YubiKey"),
    ("2fc0579f811347eab116bb5a8db9202a", "YubiKey"),
    ("3124e301f14e4e38876dfbeeb090e7bf", "YubiKey"),
    ("347449134f574e6ea527e9ec3c4b94e6", "YubiKey"),
    ("34f5766d15364a2490330e294e510fb0", "YubiKey"),
    ("3a662962c6d44023bebb98ae92e78e20", "YubiKey"),
    ("3aa78eb1ddd846a8a8218f8ec57a7bd5", "YubiKey"),
    ("3b24bf491d454484a91713175df0867b", "YubiKey"),
    ("3ec9c8d3a5a7415ba7b5f1d606368d3f", "YubiKey"),
    ("41e39911c6694811b860c6ad0b411b96", "YubiKey"),
    ("4599062e69264fe795669e8fb1aedaa0", "YubiKey"),
    ("4fc84f1625454e53b8fc7bf4d7282a10", "YubiKey"),
    ("524de2de982f49b4a7692b5e3b73ad79", "YubiKey"),
    ("57f7de54c8074eabb1c61c9be7984e92", "YubiKey"),
    ("58276709bb4b4bb3baf160eea99282a7", "YubiKey"),
    ("5b0e46badb0244acb979ca9b84f5e335", "YubiKey"),
    ("62e54e98c2094df3b692de71bb6a8528", "YubiKey"),
    ("662ef48a95e24aaaa6c15b9c40375824", "YubiKey"),
    ("6ab56fad881f4a43acb20be065924522", "YubiKey"),
    ("6ec5cff2a0f94169945bf33b563f7b99", "YubiKey"),
    ("73bb0cd4e50249b89c6fb59445bf720b", "YubiKey"),
    ("7409272d1ff94e109fc9ac0019c124fd", "YubiKey"),
    ("79f3c8ba9e35484b8f4753a5a0f5c630", "YubiKey"),
    ("7b96457de3cd432b9cebc9fdd7ef7432", "YubiKey"),
    ("7d1351a6e0974852b8bfc9ac5c9ce4a3", "YubiKey"),
    ("7dab85a5d16d4eafa7ef4c1385b151c5", "YubiKey"),
    ("83c47309aabb410884708be838b573cb", "YubiKey"),
    ("8520342148f943559bc88a53846e5083", "YubiKey"),
    ("8c39ee867f9a4a959ba3f6b097e5c2ee", "YubiKey"),
    ("905b4cb4ed6f4da992fc45e0d4e9b5c7", "YubiKey"),
    ("90636e1fef8243bfbdcf5255f139d12f", "YubiKey"),
    ("97e6a830c952474095fc7c78dc97ce47", "YubiKey"),
    ("9806a2c8c0da478eb4ca620005d34182", "YubiKey"),
    ("9a3f2abda73d439c9ee71b53a857eaa7", "YubiKey"),
    ("9dd8d5932213438a97f8d6b813d51c27", "YubiKey"),
    ("9e66c661e428452aa8fb51f7ed088acf", "YubiKey"),
    ("9eb7eabc9db549a1b6c3555a802093f4", "YubiKey"),
    ("a02167b9ae714ac79a0706432ebb6f1c", "YubiKey"),
    ("a25342c03cdc44148e46f4807fca511c", "YubiKey"),
    ("ad08c78a4e4149b986a2ac15b06899e2", "YubiKey"),
    ("add924330d694026816629b25bce64e9", "YubiKey"),
    ("b2c1a50bdad84dc7ba4d0ce9597904bc", "YubiKey"),
    ("b90e7dc1316e4feea25a56a666a670fe", "YubiKey"),
    ("ba0a926640d840489786d710b5474752", "YubiKey"),
    ("c1f9a0bc1dd2404ab27f8e29047a43fd", "YubiKey"),
    ("c3479970e58a4f70836f853bf42fb063", "YubiKey"),
    ("c5ef55ffad9a4b9fb580adebafe026d0", "YubiKey"),
    ("cb69481e8ff7403993ec0a2729a154a8", "YubiKey"),
    ("ce6bf97f9f694ba7903297adc6ca5cf1", "YubiKey"),
    ("d2fbd093ee62488d9dad1e36389f8826", "YubiKey"),
    ("d7781e5de35346aaafe23ca49f13332a", "YubiKey"),
    ("d8522d9f575b486688a9ba99fa02f35b", "YubiKey"),
    ("dc5e949df93943b39877a85c7186b753", "YubiKey"),
    ("dd86a2da86a04cbeb4624bd31f57bc6f", "YubiKey"),
    ("eb7ef748cbe04b40b8f607bd2d592d35", "YubiKey"),
    ("ee882879721c491397753dfcce97072a", "YubiKey"),
    ("f4ce5fc057d346f5a736efb7d5bc63b5", "YubiKey"),
    ("fa2b99dc9e3942578f924a30d23c4118", "YubiKey"),
    ("fcc0118fcd45435b8da19782b2da0715", "YubiKey"),
    ("ff4dac45ede84ec2acedcf66103f4335", "YubiKey"),
    ("0bb43545fd2c418587ddfeb0b2916ace", "Yubico Security Key"),
    ("149a20218ef6413396b881f8d5b7f1f5", "Yubico Security Key"),
    ("2772ce93eb4b40908b73330f48477d73", "Yubico Security Key"),
    ("47ab2fb466ac41849ae186be814012d5", "Yubico Security Key"),
    ("6d44ba9bf6ec2e49b9300c8fe920cb73", "Yubico Security Key"),
    ("72c6b72d85124c6683599d3d10d9222f", "Yubico Security Key"),
    ("760eda3600aa4d29855b4012a182cdeb", "Yubico Security Key"),
    ("9ff4cc6561544fffba099e2af7882ad2", "Yubico Security Key"),
    ("a4e9fc6d4cbe4758b8ba37598bb5bbaa", "Yubico Security Key"),
    ("b7d3f68e88a6471e9ecf2df26d041ede", "Yubico Security Key"),
    ("b92c3f9ac0144056887f140a2501163b", "Yubico Security Key"),
    ("e77e3c6405e3428b88240cbeb04b829d", "Yubico Security Key"),
    ("ed042a3a4b224455bb69a267b652ae7e", "Yubico Security Key"),
    ("f8a011f38c0a4d15800617111f9edc7d", "Yubico Security Key"),
];

/// Providers that sync their passkeys between devices.
const SYNCING: &[&str] = &[
    "Bitwarden",
    "iCloud Keychain",
    "iCloud Keychain (Managed)",
    "Google Password Manager",
    "1Password",
    "Dashlane",
    "KeePassXC",
    "Proton Pass",
    "Samsung Pass",
];

/// Can this stored passkey be copied to other devices (a password manager's, an iCloud or Google
/// one)? Hardware keys say no: the authenticator declares it ("backup eligible", signed and the same
/// for the credential's whole life). Unknown counts as yes.
pub fn can_sync(passkey: &Value, aaguid: Option<&str>) -> bool {
    passkey.pointer("/cred/backup_eligible").and_then(Value::as_bool) != Some(false) || aaguid_provider(aaguid).is_some_and(|p| SYNCING.contains(&p))
}

/// Provider name for a stored AAGUID; `Undisclosed` for all zeros, `None` if unknown.
pub fn aaguid_provider(aaguid: Option<&str>) -> Option<&'static str> {
    let a = aaguid.filter(|a| !a.is_empty())?;
    let hex: String = a.to_lowercase().chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if !hex.is_empty() && hex.chars().all(|c| c == '0') {
        return Some("Undisclosed");
    }
    AAGUID_PROVIDERS.iter().find(|(k, _)| *k == hex).map(|(_, v)| *v)
}

/// Add `provider`, `current` and (for rows with the `passkey` column, which is taken out) `synced`
/// to passkey list rows.
pub fn decorate_rows(rows: Vec<Row>, in_use: Option<&str>) -> Vec<Value> {
    rows.into_iter()
        .map(|mut r| {
            let provider = aaguid_provider(r.str("aaguid"));
            let current = in_use.is_some() && r.str("credential_id") == in_use;
            if let Some(p) = r.remove("passkey") {
                let synced = can_sync(&p, r.str("aaguid"));
                r.insert("synced".into(), Value::Bool(synced));
            }
            r.insert("provider".into(), provider.map(Value::from).unwrap_or(Value::Null));
            r.insert("current".into(), Value::Bool(current));
            Value::Object(r)
        })
        .collect()
}

// ── webauthn-rs backend ─────────────────────────────────────────────────────

mod backend {
    //! The webauthn-rs calls. Requests arrive as the frontend's flat JSON and are rebuilt into the
    //! `RegisterPublicKeyCredential` / `PublicKeyCredential` shapes webauthn-rs expects.

    use super::{Rp, Stored};
    use serde_json::{Value, json};
    use webauthn_rs::prelude::*;

    pub enum State {
        Register(Box<PasskeyRegistration>),
        Auth(Box<DiscoverableAuthentication>),
    }

    pub struct Assertion<'a> {
        pub credential_id: &'a str,
        pub client_data_json: &'a str,
        pub authenticator_data: &'a str,
        pub signature: &'a str,
        pub user_handle: Option<&'a str>,
    }

    fn webauthn(rp: &Rp) -> anyhow::Result<Webauthn> {
        let primary = Url::parse(rp.origins.first().map(String::as_str).unwrap_or("https://localhost"))?;
        let mut b = WebauthnBuilder::new(&rp.id, &primary)?.rp_name(&rp.name).allow_any_port(rp.any_port);
        for o in rp.origins.iter().skip(1) {
            match Url::parse(o) {
                Ok(u) => b = b.append_allowed_origin(&u),
                Err(e) => tracing::warn!("[PASSKEY] ignoring invalid origin {o}: {e}"),
            }
        }
        Ok(b.build()?)
    }

    fn b64url(b: &[u8]) -> String {
        use base64::Engine;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
    }

    fn from_b64url(s: &str) -> Option<Vec<u8>> {
        use base64::Engine;
        let norm: String = s
            .trim()
            .trim_end_matches('=')
            .chars()
            .map(|c| match c {
                '+' => '-',
                '/' => '_',
                c => c,
            })
            .collect();
        base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(norm).ok()
    }

    pub fn start_registration(rp: &Rp, handle: Uuid, name: &str, display: &str, exclude: &[String]) -> anyhow::Result<(Value, State)> {
        let wa = webauthn(rp)?;
        let exclude: Vec<CredentialID> = exclude.iter().filter_map(|c| from_b64url(c)).collect();
        let (ccr, state) = wa.start_passkey_registration(handle, name, display, (!exclude.is_empty()).then_some(exclude))?;
        let mut options = serde_json::to_value(&ccr)?["publicKey"].take();
        // Logins are username-less (discoverable), so the credential must be a resident key.
        if let Some(sel) = options.get_mut("authenticatorSelection").and_then(Value::as_object_mut) {
            sel.insert("residentKey".into(), json!("required"));
            sel.insert("requireResidentKey".into(), json!(true));
        }
        Ok((options, State::Register(Box::new(state))))
    }

    pub fn start_authentication(rp: &Rp) -> anyhow::Result<(Value, State)> {
        let wa = webauthn(rp)?;
        let (rcr, state) = wa.start_discoverable_authentication()?;
        let options = serde_json::to_value(&rcr)?["publicKey"].take();
        Ok((options, State::Auth(Box::new(state))))
    }

    /// AAGUID (hex) from the attested credential data; display only (attestation is `none`).
    fn aaguid(attestation_object: &[u8]) -> Option<String> {
        let v: ciborium::Value = ciborium::de::from_reader(attestation_object).ok()?;
        let auth_data = v.as_map()?.iter().find(|(k, _)| k.as_text() == Some("authData"))?.1.as_bytes()?.clone();
        if auth_data.len() < 53 || auth_data[32] & 0x40 == 0 {
            return None;
        }
        Some(hex::encode(&auth_data[37..53]))
    }

    pub fn finish_registration(rp: &Rp, state: State, id: &str, cdj: &str, att: &str) -> Result<(String, Value, Option<String>), String> {
        let State::Register(state) = state else { return Err("not a registration".into()) };
        let wa = webauthn(rp).map_err(|e| e.to_string())?;
        let reg: RegisterPublicKeyCredential = serde_json::from_value(json!({
            "id": id,
            "rawId": id,
            "type": "public-key",
            "response": { "attestationObject": att, "clientDataJSON": cdj }
        }))
        .map_err(|_| "Malformed credential".to_string())?;
        let passkey = wa.finish_passkey_registration(&reg, &state).map_err(|e| e.to_string())?;
        let cred_id = b64url(passkey.cred_id().as_ref());
        let aaguid = from_b64url(att).and_then(|a| aaguid(&a));
        let value = serde_json::to_value(&passkey).map_err(|e| e.to_string())?;
        Ok((cred_id, value, aaguid))
    }

    pub fn finish_authentication(rp: &Rp, state: State, a: Assertion, stored: Stored) -> Result<Option<Value>, String> {
        let State::Auth(state) = state else { return Err("not an authentication".into()) };
        // The user handle the authenticator returned must belong to the stored credential.
        if let (Some(sent), Some(expected)) = (a.user_handle, stored.user_handle.and_then(|h| Uuid::parse_str(h).ok())) {
            if from_b64url(sent).as_deref() != Some(expected.as_bytes().as_slice()) {
                return Err("User handle does not match this passkey".into());
            }
        }
        let wa = webauthn(rp).map_err(|e| e.to_string())?;
        let mut passkey: Passkey = serde_json::from_value(stored.passkey.clone()).map_err(|_| "Stored passkey is corrupt".to_string())?;
        let mut response = json!({
            "authenticatorData": a.authenticator_data,
            "clientDataJSON": a.client_data_json,
            "signature": a.signature,
        });
        if let Some(h) = a.user_handle {
            response["userHandle"] = json!(h);
        }
        let pkc: PublicKeyCredential = serde_json::from_value(json!({
            "id": a.credential_id,
            "rawId": a.credential_id,
            "type": "public-key",
            "response": response
        }))
        .map_err(|_| "Malformed credential".to_string())?;
        let res = wa.finish_discoverable_authentication_v2(&pkc, *state, &passkey).map_err(|e| e.to_string())?;
        Ok(match passkey.update_credential(&res) {
            Some(true) => serde_json::to_value(&passkey).ok(),
            _ => None,
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    //! Full ceremonies against webauthn-rs with a software P-256 authenticator.

    use super::backend::{self, Assertion};
    use super::{Rp, Stored};
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
    use p256::ecdsa::{Signature, SigningKey, signature::Signer};
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};
    use uuid::Uuid;

    const RP: &str = "example.com";
    const ORIGIN: &str = "https://example.com";

    fn rp() -> Rp {
        Rp { id: RP.into(), name: "test".into(), origins: vec![ORIGIN.into()], any_port: false }
    }

    /// A software passkey (also used by the tests of crate::admin_confirm).
    pub(crate) struct Authenticator {
        key: SigningKey,
        cred_id: Vec<u8>,
        counter: u32,
    }

    impl Authenticator {
        pub(crate) fn new() -> Self {
            // p256 0.14 takes a newer RNG interface than rand 0.8: build the key from 32 random bytes
            // (retried in the practically impossible case that they exceed the curve order)
            let key = loop {
                if let Ok(k) = SigningKey::from_slice(&crate::util::random_bytes(32)) {
                    break k;
                }
            };
            Authenticator { key, cred_id: crate::util::random_bytes(32), counter: 0 }
        }

        fn cose_key(&self) -> Vec<u8> {
            let point = self.key.verifying_key().to_sec1_point(false);
            use ciborium::Value as C;
            let m = C::Map(vec![
                (C::Integer(1.into()), C::Integer(2.into())),
                (C::Integer(3.into()), C::Integer((-7).into())),
                (C::Integer((-1).into()), C::Integer(1.into())),
                (C::Integer((-2).into()), C::Bytes(point.x().unwrap().to_vec())),
                (C::Integer((-3).into()), C::Bytes(point.y().unwrap().to_vec())),
            ]);
            let mut out = Vec::new();
            ciborium::ser::into_writer(&m, &mut out).unwrap();
            out
        }

        fn auth_data(&self, rp_id: &str, flags: u8, attested: bool) -> Vec<u8> {
            let mut ad = Sha256::digest(rp_id.as_bytes()).to_vec();
            ad.push(flags);
            ad.extend_from_slice(&self.counter.to_be_bytes());
            if attested {
                ad.extend_from_slice(&[0xab; 16]);
                ad.extend_from_slice(&(self.cred_id.len() as u16).to_be_bytes());
                ad.extend_from_slice(&self.cred_id);
                ad.extend_from_slice(&self.cose_key());
            }
            ad
        }

        pub(crate) fn id(&self) -> String {
            B64.encode(&self.cred_id)
        }

        /// Answer to `navigator.credentials.create` as the frontend posts it.
        pub(crate) fn create(&self, options: &Value, origin: &str, flags: u8) -> Value {
            let challenge = options["challenge"].as_str().unwrap();
            let cdj = json!({ "type": "webauthn.create", "challenge": challenge, "origin": origin, "crossOrigin": false }).to_string();
            use ciborium::Value as C;
            let att = C::Map(vec![
                (C::Text("fmt".into()), C::Text("none".into())),
                (C::Text("attStmt".into()), C::Map(vec![])),
                (C::Text("authData".into()), C::Bytes(self.auth_data(options["rp"]["id"].as_str().unwrap(), flags, true))),
            ]);
            let mut att_bytes = Vec::new();
            ciborium::ser::into_writer(&att, &mut att_bytes).unwrap();
            json!({
                "challenge": challenge,
                "credentialId": self.id(),
                "clientDataJSON": B64.encode(cdj),
                "attestationObject": B64.encode(att_bytes),
            })
        }

        /// Answer to `navigator.credentials.get`.
        pub(crate) fn get(&mut self, options: &Value, origin: &str, flags: u8, handle: &Uuid) -> Value {
            self.counter += 1;
            let challenge = options["challenge"].as_str().unwrap();
            let cdj = json!({ "type": "webauthn.get", "challenge": challenge, "origin": origin, "crossOrigin": false }).to_string();
            let ad = self.auth_data(options["rpId"].as_str().unwrap(), flags, false);
            let mut msg = ad.clone();
            msg.extend_from_slice(&Sha256::digest(cdj.as_bytes()));
            let sig: Signature = self.key.sign(&msg);
            json!({
                "challenge": challenge,
                "credentialId": self.id(),
                "clientDataJSON": B64.encode(cdj),
                "authenticatorData": B64.encode(ad),
                "signature": B64.encode(sig.to_der().as_bytes()),
                "userHandle": B64.encode(handle.as_bytes()),
            })
        }
    }

    /// The limit on started ceremonies begins again.
    pub(crate) fn forget_starts() {
        super::STARTS.clear();
    }

    pub(crate) const UP_UV_AT: u8 = 0x01 | 0x04 | 0x40;
    pub(crate) const UP_UV: u8 = 0x01 | 0x04;

    fn register(a: &Authenticator, handle: Uuid) -> Value {
        let (opts, state) = backend::start_registration(&rp(), handle, "anon", "Anonymous", &[]).unwrap();
        assert_eq!(opts["authenticatorSelection"]["residentKey"], "required");
        assert_eq!(opts["rp"]["id"], RP);
        let body = a.create(&opts, ORIGIN, UP_UV_AT);
        let (cred_id, passkey, aaguid) = backend::finish_registration(
            &rp(),
            state,
            body["credentialId"].as_str().unwrap(),
            body["clientDataJSON"].as_str().unwrap(),
            body["attestationObject"].as_str().unwrap(),
        )
        .expect("registration");
        assert_eq!(cred_id, a.id());
        assert_eq!(aaguid.as_deref(), Some("abababababababababababababababab"));
        passkey
    }

    fn login(a: &mut Authenticator, passkey: &Value, handle: &Uuid, origin: &str, flags: u8, tamper: impl FnOnce(&mut Value)) -> Result<Option<Value>, String> {
        let (opts, state) = backend::start_authentication(&rp()).unwrap();
        assert_eq!(opts["userVerification"], "required");
        let mut body = a.get(&opts, origin, flags, handle);
        tamper(&mut body);
        let s = |k: &str| body[k].as_str().map(str::to_string);
        let (id, cdj, ad, sig, uh) =
            (s("credentialId").unwrap(), s("clientDataJSON").unwrap(), s("authenticatorData").unwrap(), s("signature").unwrap(), s("userHandle"));
        let stored_handle = handle.to_string();
        backend::finish_authentication(
            &rp(),
            state,
            Assertion { credential_id: &id, client_data_json: &cdj, authenticator_data: &ad, signature: &sig, user_handle: uh.as_deref() },
            Stored { passkey, user_handle: Some(&stored_handle) },
        )
    }

    /// A passkey as webauthn-rs 0.5 stored it (fixed key 0x07.., credential id 0x09..): rows written
    /// before the 0.6 upgrade must still deserialize and log in.
    #[test]
    fn yubikeys_have_their_name() {
        for a in ["a25342c03cdc44148e46f4807fca511c", "f4ce5fc0-57d3-46f5-a736-efb7d5bc63b5"] {
            assert_eq!(super::aaguid_provider(Some(a)), Some("YubiKey"));
        }
        assert_eq!(super::aaguid_provider(Some("b7d3f68e88a6471e9ecf2df26d041ede")), Some("Yubico Security Key"));
        assert_eq!(super::aaguid_provider(Some("00000000000000000000000000000000")), Some("Undisclosed"));
        assert_eq!(super::aaguid_provider(Some("12345678123456781234567812345678")), None);
        let mut all: Vec<_> = super::AAGUID_PROVIDERS.iter().map(|p| p.0).collect();
        all.sort();
        assert!(all.windows(2).all(|w| w[0] != w[1]), "a number is listed twice");
    }

    #[test]
    fn login_with_passkey_stored_by_v05() {
        let mut a = Authenticator { key: SigningKey::from_slice(&[7u8; 32]).unwrap(), cred_id: vec![9u8; 32], counter: 0 };
        let handle = Uuid::parse_str("11111111-2222-4333-8444-555555555555").unwrap();
        let stored: Value = serde_json::from_str(r#"{"cred":{"cred_id":"CQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQk","cred":{"type_":"ES256","key":{"EC_EC2":{"curve":"SECP256R1","x":"HhhTL9R1TALzBB2cdc6zO4P_2BrHzk_ogsyxyYvFiW4","y":"pGwxHE4v9A3ZajZT5uRURdMt_khuztdcepDGoYiBwKM"}}},"counter":0,"transports":null,"user_verified":true,"backup_eligible":false,"backup_state":false,"registration_policy":"required","extensions":{"cred_protect":"Ignored","hmac_create_secret":"NotRequested","appid":"NotRequested","cred_props":"Ignored"},"attestation":{"data":"None","metadata":"None"},"attestation_format":"none"}}"#).unwrap();
        let updated = login(&mut a, &stored, &handle, ORIGIN, UP_UV, |_| {}).expect("login with a 0.5 passkey");
        login(&mut a, &updated.expect("counter update is reported"), &handle, ORIGIN, UP_UV, |_| {}).expect("second login");
    }

    #[test]
    fn register_and_login() {
        let mut a = Authenticator::new();
        let handle = Uuid::new_v4();
        let passkey = register(&a, handle);
        let updated = login(&mut a, &passkey, &handle, ORIGIN, UP_UV, |_| {}).expect("login");
        assert!(updated.is_some(), "counter update is reported");
        // and again with the updated credential
        login(&mut a, &updated.unwrap(), &handle, ORIGIN, UP_UV, |_| {}).expect("second login");
    }

    /// An application made with a passkey keeps the `NewPasskey` as JSON until it is approved
    /// (routes/register.rs, admin/applications.rs); after the round trip it still signs in.
    #[test]
    fn new_passkey_survives_json() {
        let mut a = Authenticator::new();
        let handle = Uuid::new_v4();
        let p = super::NewPasskey { cred_id: a.id(), user_handle: handle, passkey: register(&a, handle), aaguid: Some("ab".into()) };
        let stored: super::NewPasskey = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert_eq!((stored.cred_id.as_str(), stored.user_handle), (a.id().as_str(), handle));
        // the login looks applications up by this key (passkeys::application_state)
        assert_eq!(serde_json::to_value(&p).unwrap()["cred_id"], a.id());
        login(&mut a, &stored.passkey, &stored.user_handle, ORIGIN, UP_UV, |_| {}).expect("login with the stored passkey");
    }

    #[test]
    fn rejects_bad_assertions() {
        let mut a = Authenticator::new();
        let handle = Uuid::new_v4();
        let passkey = register(&a, handle);

        assert!(login(&mut a, &passkey, &handle, "https://evil.example", UP_UV, |_| {}).is_err(), "foreign origin");
        assert!(login(&mut a, &passkey, &handle, ORIGIN, 0x04, |_| {}).is_err(), "no user presence");
        assert!(login(&mut a, &passkey, &handle, ORIGIN, 0x01, |_| {}).is_err(), "no user verification");
        assert!(
            login(&mut a, &passkey, &handle, ORIGIN, UP_UV, |b| {
                let mut sig = B64.decode(b["signature"].as_str().unwrap()).unwrap();
                let n = sig.len();
                sig[n - 1] ^= 1;
                b["signature"] = json!(B64.encode(sig));
            })
            .is_err(),
            "bad signature"
        );
        assert!(
            login(&mut a, &passkey, &handle, ORIGIN, UP_UV, |b| b["userHandle"] = json!(B64.encode(Uuid::new_v4().as_bytes()))).is_err(),
            "foreign user handle"
        );
        // A different authenticator presenting this credential id
        let mut other = Authenticator::new();
        other.cred_id = a.cred_id.clone();
        assert!(login(&mut other, &passkey, &handle, ORIGIN, UP_UV, |_| {}).is_err(), "wrong key");
    }

    #[test]
    fn rejects_counter_regression() {
        let mut a = Authenticator::new();
        let handle = Uuid::new_v4();
        let passkey = register(&a, handle);
        a.counter = 10;
        let updated = login(&mut a, &passkey, &handle, ORIGIN, UP_UV, |_| {}).unwrap().unwrap();
        a.counter = 3; // clone with an older counter
        assert!(login(&mut a, &updated, &handle, ORIGIN, UP_UV, |_| {}).is_err());
    }

    #[test]
    fn rejects_registration_problems() {
        let a = Authenticator::new();
        let (opts, state) = backend::start_registration(&rp(), Uuid::new_v4(), "x", "x", &[]).unwrap();
        let body = a.create(&opts, "https://evil.example", UP_UV_AT);
        let r = backend::finish_registration(&rp(), state, &a.id(), body["clientDataJSON"].as_str().unwrap(), body["attestationObject"].as_str().unwrap());
        assert!(r.is_err(), "foreign origin");

        let (opts, state) = backend::start_registration(&rp(), Uuid::new_v4(), "x", "x", &[]).unwrap();
        let body = a.create(&opts, ORIGIN, 0x04 | 0x40);
        let r = backend::finish_registration(&rp(), state, &a.id(), body["clientDataJSON"].as_str().unwrap(), body["attestationObject"].as_str().unwrap());
        assert!(r.is_err(), "no user presence");

        // Answer for another challenge
        let (opts1, _s1) = backend::start_registration(&rp(), Uuid::new_v4(), "x", "x", &[]).unwrap();
        let (_opts2, s2) = backend::start_registration(&rp(), Uuid::new_v4(), "x", "x", &[]).unwrap();
        let body = a.create(&opts1, ORIGIN, UP_UV_AT);
        let r = backend::finish_registration(&rp(), s2, &a.id(), body["clientDataJSON"].as_str().unwrap(), body["attestationObject"].as_str().unwrap());
        assert!(r.is_err(), "challenge mismatch");
    }

    #[test]
    fn ceremony_state_is_single_use_and_expires() {
        let (opts, state) = backend::start_authentication(&rp()).unwrap();
        let ch = opts["challenge"].as_str().unwrap().to_string();
        super::remember(ch.clone(), super::Pending { kind: "x".into(), user_id: None, user_handle: None, extra: None, rp_id: RP.into(), state }).unwrap();
        assert!(super::take(&ch).is_ok());
        assert!(super::take(&ch).is_err(), "second use");

        let (_, state) = backend::start_authentication(&rp()).unwrap();
        super::PENDING.insert(
            "old".into(),
            (
                std::time::Instant::now() - std::time::Duration::from_secs(1),
                super::Pending { kind: "x".into(), user_id: None, user_handle: None, extra: None, rp_id: RP.into(), state },
            ),
        );
        assert!(super::take("old").is_err(), "expired");
    }

    /// The ceremony is found by the challenge the authenticator signed, not the page's field.
    #[test]
    fn take_for_follows_signed_challenge() {
        let start = |kind: &str| {
            let (opts, state) = backend::start_authentication(&rp()).unwrap();
            let c = opts["challenge"].as_str().unwrap().to_string();
            super::remember(c.clone(), super::Pending { kind: kind.into(), user_id: None, user_handle: None, extra: None, rp_id: RP.into(), state }).unwrap();
            c
        };
        let cdj = |c: &str| B64.encode(json!({ "type": "webauthn.get", "challenge": c, "origin": ORIGIN }).to_string());
        let old = start("take-for-old");
        let new = start("take-for-new");
        // an answer to the earlier request, sent along with the newer challenge
        let body = json!({ "challenge": new, "clientDataJSON": cdj(&old) });
        assert_eq!(super::take_for(&body).ok().map(|p| p.kind).as_deref(), Some("take-for-old"));
        assert!(super::take_for(&body).is_err(), "single use");
        // no usable clientDataJSON: the body's field
        assert_eq!(super::take_for(&json!({ "challenge": new })).ok().map(|p| p.kind).as_deref(), Some("take-for-new"));
    }
}

#[cfg(test)]
mod confirm_tests {
    #[test]
    fn confirmation_is_per_session() {
        assert!(!super::recently_confirmed(424242));
        super::mark_confirmed(424242);
        assert!(super::recently_confirmed(424242));
        assert!(!super::recently_confirmed(424243));
        super::mark_confirmed(0);
        assert!(!super::recently_confirmed(0), "no session id, no confirmation");
    }
}
