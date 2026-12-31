/**
 * messages.js: the keys of the private messages, on every page for logged-in visitors.
 *
 * Messages are encrypted in the browser: ECDH P-256 between the two members' keys, then AES-GCM. The
 * server stores ciphertext. This file holds the keys, the encryption and the unread badge; the page
 * itself (/messages) is /s/js/views/messages.js, which uses window.DMSystem.
 *
 * It runs everywhere so that a member has a key before anyone writes to them.
 *
 * The private key is in localStorage, one per account (several accounts can share a browser), and
 * with it the ones it replaced, so what they opened stays readable. With recovery words it is also on
 * the server, locked with them (PBKDF2, /api/dm/keyvault), and once per passkey, locked with the
 * secret that passkey gives (f0ckPasskeySecret, passkey-auth.js). DMSystem.status:
 *   ready      the key is here
 *   locked     it isn't, but the recovery words or a passkey bring it back (DMSystem.ways)
 *   elsewhere  it isn't and there are neither: another browser has it (or it is lost)
 *   none       no encryption here (logged out, or not a secure address: DMSystem.crypto is false)
 */
(() => {
  'use strict';
  if (window.__dmLoaded) return;
  window.__dmLoaded = true;

  const WORDS = 12;
  const OLD_KEYS = 5;
  const PLAIN = 'unencrypted'; // the iv of what is stored as it is (websrv.dm_unencrypted)
  const subtle = window.crypto?.subtle; // missing on plain http
  const EC = { name: 'ECDH', namedCurve: 'P-256' };

  const session = () => window.f0ckSession || {};
  const plainMode = () => session().dm_unencrypted === true;

  const store = (area) => ({
    get: (k) => { try { return area().getItem(k); } catch { return null; } },
    set: (k, v) => { try { area().setItem(k, v); return true; } catch { return false; } },
    del: (k) => { try { area().removeItem(k); } catch { /* ignore */ } },
  });
  const local = store(() => localStorage);
  const tab = store(() => sessionStorage);
  const slot = (name) => `f0ck_dm_${name}:${session().id}`;
  const LEGACY = 'f0ck_dm_privkey'; // before keys were kept per account

  // ── Server ──────────────────────────────────────────────────────────────────────────────────
  // Resolves to the JSON reply, with `status`; rejects only when there is none (offline)
  const api = async (method, url, body = null) => {
    const opts = { method, credentials: 'same-origin', headers: { Accept: 'application/json', 'X-CSRF-Token': session().csrf_token || '' } };
    if (body instanceof FormData) opts.body = body;
    else if (body) {
      opts.headers['Content-Type'] = 'application/x-www-form-urlencoded';
      opts.body = new URLSearchParams(body).toString();
    }
    const res = await fetch(url, opts);
    const data = await res.json().catch(() => ({ success: false }));
    return Object.assign(data, { status: res.status });
  };

  // ── Bytes ───────────────────────────────────────────────────────────────────────────────────
  const toB64 = (buf) => {
    let s = '';
    for (const b of new Uint8Array(buf)) s += String.fromCharCode(b);
    return btoa(s).replace(/\+/g, '-').replace(/\//g, '_').replace(/=/g, '');
  };
  const fromB64 = (s) => Uint8Array.from(atob(s.replace(/-/g, '+').replace(/_/g, '/')), (c) => c.charCodeAt(0));
  const random = (n) => crypto.getRandomValues(new Uint8Array(n));

  // ── Keys ────────────────────────────────────────────────────────────────────────────────────
  // A key as it is used here: { id: 'x.y', jwk (string), key (CryptoKey) }
  const idOf = (jwk) => `${jwk.x}.${jwk.y}`;
  const publicJwk = (jwk) => JSON.stringify({ kty: 'EC', crv: 'P-256', x: jwk.x, y: jwk.y, ext: true });
  const readPrivate = async (text) => {
    const jwk = JSON.parse(text);
    return { id: idOf(jwk), jwk: text, key: await subtle.importKey('jwk', { ...jwk, key_ops: ['deriveKey', 'deriveBits'] }, EC, false, ['deriveKey']) };
  };
  const readPublic = async (text) => {
    const { x, y } = JSON.parse(text);
    return { id: idOf({ x, y }), key: await subtle.importKey('jwk', { kty: 'EC', crv: 'P-256', x, y, ext: true }, EC, false, []) };
  };

  let status = 'none';
  let mine = null; // the current key
  let older = []; // the ones it replaced, newest first
  // what brings it back: { words, passkeys: [{ cred_id, iv, ciphertext }], credentials, rp }; null: not
  // asked yet. credentials: the account's passkeys ({ id, name, provider }), rp: the domain they belong to
  let ways = null;

  const readOlder = async () => {
    let list = [];
    try { list = JSON.parse(local.get(slot('oldkeys')) || '[]'); } catch { /* ignore */ }
    const keys = await Promise.all((Array.isArray(list) ? list : []).map((k) => readPrivate(k).catch(() => null)));
    older = keys.filter(Boolean);
  };
  const retire = (key) => {
    older = [key, ...older.filter((k) => k.id !== key.id)].slice(0, OLD_KEYS);
    local.set(slot('oldkeys'), JSON.stringify(older.map((k) => k.jwk)));
  };
  // `jwk` becomes this account's key in this browser
  const adopt = async (jwk) => {
    const key = await readPrivate(jwk);
    if (mine && mine.id !== key.id) retire(mine);
    if (!local.set(slot('privkey'), jwk)) throw new Error('This browser does not store anything for this site');
    mine = key;
    older = older.filter((k) => k.id !== key.id);
    shared.clear();
  };
  const register = (key, replace) => {
    const body = { pubkey: publicJwk(JSON.parse(key.jwk)) };
    if (replace) body.replace = '1';
    return api('POST', '/api/dm/pubkey', body);
  };
  const makeKey = async () => {
    const pair = await subtle.generateKey(EC, true, ['deriveKey', 'deriveBits']);
    return JSON.stringify(await subtle.exportKey('jwk', pair.privateKey));
  };
  const known = (s) => {
    status = s;
    // the next pages needn't ask the server again (the messages page always does)
    if (s === 'ready') tab.set(slot('ok'), mine.id); else tab.set(slot('ok'), s);
    return s;
  };

  const readVault = async () => {
    const r = await api('GET', '/api/dm/keyvault');
    if (r.success || r.status === 404) ways = { words: !!r.success, passkeys: r.passkeys || [], credentials: r.credentials || [], rp: r.rp_id || '' };
    return r;
  };
  const backedUp = () => ways.words || ways.passkeys.length > 0;

  const findKey = async (check) => {
    // (asked again, the status stays what it was until there is an answer)
    if (!session().logged_in || !session().id || session().is_anon || !subtle) return status;
    await readOlder();
    let have = null;
    const text = local.get(slot('privkey'));
    if (text) have = await readPrivate(text).catch(() => null);
    const before = tab.get(slot('ok'));
    if (!check && before && (have ? before === have.id : before === 'locked' || before === 'elsewhere')) {
      mine = have;
      status = have ? 'ready' : before;
      return status;
    }

    const reply = await api('GET', `/api/dm/pubkey/${session().id}`);
    if (!reply.success && reply.status !== 404) return status;
    const registered = reply.success ? await readPublic(reply.pubkey).catch(() => null) : null;
    if (!have && registered) {
      // a key from before they were kept per account: whose it is, the registered one says
      const legacy = await Promise.resolve(local.get(LEGACY)).then((t) => (t ? readPrivate(t) : null)).catch(() => null);
      if (legacy?.id === registered.id) { await adopt(legacy.jwk); have = mine; }
    }
    if (have && (!registered || registered.id === have.id)) {
      mine = have;
      if (!registered && !(await register(have, false)).success) return status;
      return known('ready');
    }
    // the account got another key in the meantime, elsewhere: this one is only good for old messages
    if (have) { retire(have); local.del(slot('privkey')); }
    mine = null;
    status = 'none';
    const vault = await readVault();
    if (ways && backedUp()) return known('locked');
    if (vault.status !== 404 || plainMode()) return registered && vault.status === 404 ? known('elsewhere') : status;
    // The first key, or one nothing depends on yet; the server refuses if there is something to lose
    const fresh = await readPrivate(await makeKey());
    const r = await register(fresh, false);
    if (r.conflict) return known('elsewhere');
    if (!r.success) return status;
    await adopt(fresh.jwk);
    return known('ready');
  };
  // Just logged in with a passkey, or added one: it opens the messages, or gets its copy of the key
  const afterPasskey = async (got) => {
    if (!ways) await readVault();
    if (!ways) return;
    if (status === 'locked') await openWith(got);
    else if (status === 'ready' && ways.credentials.some((c) => c.id === got.id) && !ways.passkeys.some((p) => p.cred_id === got.id)) await lockWith(got);
  };
  // One tab at a time: two at once would make two keys
  const load = (check) => {
    const run = async () => {
      const got = session().logged_in && !session().is_anon ? window.f0ckPasskeySecret?.take() : null;
      if (got) ways = null;
      try {
        await findKey(check || !!got);
        if (got && !plainMode()) await afterPasskey(got);
      } catch (e) { console.warn('[DM] keys:', e); }
      return status;
    };
    return navigator.locks?.request ? navigator.locks.request('f0ck-dm-keys', run) : run();
  };
  let loading = null;
  const ready = ({ check = false } = {}) => {
    if (!loading || check) loading = (loading || Promise.resolve()).then(() => load(check));
    return loading;
  };

  const hasBackup = async () => {
    if (!ways) await readVault();
    return !ways || backedUp();
  };

  // ── Recovery words ──────────────────────────────────────────────────────────────────────────
  // The word list (~50 KB) is loaded when words are made. Same version as this script.
  const version = (document.currentScript?.src || '').match(/[?&]v=([^&]+)/)?.[1];
  let wordlist = null;
  const loadWordlist = () => {
    if (window.DM_WORDLIST) return Promise.resolve();
    wordlist ||= new Promise((ok, no) => {
      const s = document.createElement('script');
      s.src = `/s/js/wordlist.js${version ? `?v=${version}` : ''}`;
      s.onload = ok;
      s.onerror = () => { wordlist = null; s.remove(); no(new Error('Word list failed to load')); };
      document.head.append(s);
    });
    return wordlist;
  };
  const makeWords = async () => {
    await loadWordlist();
    const list = window.DM_WORDLIST;
    return Array.from(crypto.getRandomValues(new Uint32Array(WORDS)), (n) => list[n % list.length]);
  };
  const wrapKey = async (words, salt, use) => {
    const base = await subtle.importKey('raw', new TextEncoder().encode(words.join(' ')), 'PBKDF2', false, ['deriveKey']);
    return subtle.deriveKey({ name: 'PBKDF2', salt, iterations: 600000, hash: 'SHA-256' }, base, { name: 'AES-GCM', length: 256 }, false, [use]);
  };
  // From now on `words` bring the key back (words from before don't any more)
  const saveWords = async (words) => {
    const salt = random(16);
    const iv = random(12);
    const locked = await subtle.encrypt({ name: 'AES-GCM', iv }, await wrapKey(words, salt, 'encrypt'), new TextEncoder().encode(mine.jwk));
    const r = await api('POST', '/api/dm/keyvault', { salt: toB64(salt), iv: toB64(iv), ciphertext: toB64(locked) });
    if (!r.success) throw new Error(r.msg || 'Save failed');
    if (ways) ways.words = true;
  };
  // The key from a locked copy is this browser's again
  const restore = async (jwk) => {
    const done = await register(await readPrivate(jwk), true);
    if (!done.success) throw new Error(done.msg || 'Failed');
    await adopt(jwk);
    known('ready');
  };
  // false: wrong words
  const recover = async (words) => {
    const r = await api('GET', '/api/dm/keyvault');
    if (!r.success) throw new Error(r.msg || 'No recovery words saved');
    let jwk;
    try {
      const key = await wrapKey(words, fromB64(r.vault.salt), 'decrypt');
      jwk = new TextDecoder().decode(await subtle.decrypt({ name: 'AES-GCM', iv: fromB64(r.vault.iv) }, key, fromB64(r.vault.ciphertext)));
    } catch { return false; }
    await restore(jwk);
    return true;
  };

  // ── Passkeys ────────────────────────────────────────────────────────────────────────────────
  // `got`: { id, key } of f0ckPasskeySecret
  const passkeyKey = (got, use) => subtle.importKey('raw', fromB64(got.key), 'AES-GCM', false, [use]);
  const openWith = async (got) => {
    const copy = ways.passkeys.find((p) => p.cred_id === got.id);
    if (!copy) return false;
    let jwk;
    try {
      jwk = new TextDecoder().decode(await subtle.decrypt({ name: 'AES-GCM', iv: fromB64(copy.iv) }, await passkeyKey(got, 'decrypt'), fromB64(copy.ciphertext)));
    } catch { return false; }
    await restore(jwk);
    return true;
  };
  const lockWith = async (got) => {
    const iv = random(12);
    const locked = await subtle.encrypt({ name: 'AES-GCM', iv }, await passkeyKey(got, 'encrypt'), new TextEncoder().encode(mine.jwk));
    const copy = { cred_id: got.id, iv: toB64(iv), ciphertext: toB64(locked) };
    const r = await api('POST', '/api/dm/keyvault/passkey', { ...copy, key_id: mine.id });
    if (!r.success) throw new Error(r.msg || 'Save failed');
    ways.passkeys = [...ways.passkeys.filter((p) => p.cred_id !== got.id), copy];
  };
  // Can this page ask for one of the account's passkeys? They belong to a domain (not the .onion one)
  let hasPrf = true;
  window.PublicKeyCredential?.getClientCapabilities?.().then((c) => { hasPrf = c['extension:prf'] !== false; }).catch(() => {});
  const canAsk = () => {
    const host = location.hostname;
    return !!subtle && hasPrf && !!ways?.rp && !!window.f0ckPasskeySecret && !window.f0ckPasskeyUnsupported() && (host === ways.rp || host.endsWith(`.${ways.rp}`));
  };
  // Passkeys that turned out to have no secret in this browser (some password managers' ones). Not asked
  // for again, so the prompt goes to the others; a login with one that has it by now still counts
  const unable = () => { try { return JSON.parse(local.get(slot('nosecret'))) || []; } catch { return []; } };
  const without = () => {
    const not = unable();
    return ways.credentials.map((c) => c.id).filter((id) => !not.includes(id) && !ways.passkeys.some((p) => p.cred_id === id));
  };
  // The answer stays in the browser: the server has nothing to check, the secret either fits or not.
  // Rejects with `cancelled` (nothing picked) or `unable` (this passkey has no secret, or another one)
  const ask = async (ids) => {
    let cred;
    try {
      cred = await navigator.credentials.get({ publicKey: {
        challenge: random(32),
        rpId: ways.rp,
        allowCredentials: ids.map((id) => ({ type: 'public-key', id: fromB64(id) })),
        userVerification: 'required',
        timeout: 60000,
        extensions: window.f0ckPasskeySecret.ask(),
      } });
    } catch (e) { throw Object.assign(new Error(e.message), { cancelled: true }); }
    const got = await window.f0ckPasskeySecret.of(cred);
    if (!got) {
      local.set(slot('nosecret'), JSON.stringify([...new Set([...unable(), toB64(cred.rawId)])].slice(-20)));
      throw Object.assign(new Error('No PRF'), { unable: true });
    }
    return got;
  };
  const passkey = {
    get canUnlock() { return canAsk() && ways.passkeys.length > 0; },
    get canSave() { return canAsk() && without().length > 0; },
    unlock: async () => {
      if (!await openWith(await ask(ways.passkeys.map((p) => p.cred_id)))) throw Object.assign(new Error('Wrong secret'), { unable: true });
    },
    // `id`: that one (also when it couldn't before), else any that has no copy yet
    save: async (id) => {
      const got = await ask(id ? [id] : without());
      await lockWith(got);
      local.set(slot('nosecret'), JSON.stringify(unable().filter((x) => x !== got.id)));
    },
    get canAsk() { return canAsk(); },
    // the account's passkeys: { id, name, provider, state: 'on' | 'off' | 'unable' }
    get list() {
      const not = unable();
      return (ways?.credentials || []).map((c) => ({ ...c, state: ways.passkeys.some((p) => p.cred_id === c.id) ? 'on' : not.includes(c.id) ? 'unable' : 'off' }));
    },
  };
  // A new key: what was written to the old one can't be read here any more
  const startOver = async () => {
    const fresh = await readPrivate(await makeKey());
    const gone = await api('DELETE', '/api/dm/keyvault');
    if (!gone.success) throw new Error(gone.msg || 'Failed');
    const r = await register(fresh, true);
    if (!r.success) throw new Error(r.msg || 'Failed');
    await adopt(fresh.jwk);
    if (ways) Object.assign(ways, { words: false, passkeys: [] });
    known('ready');
  };

  // ── Encryption with another member ──────────────────────────────────────────────────────────
  const peers = new Map(); // user id -> { at, keys: Promise<[current, ...older]> }
  const shared = new Map(); // 'my id|their id' -> Promise<CryptoKey>
  const peer = (userId, maxAge = Infinity) => {
    const id = Number(userId);
    const had = peers.get(id);
    if (had && Date.now() - had.at <= maxAge) return had.keys;
    const keys = api('GET', `/api/dm/pubkey/${id}`).then(async (r) => {
      if (!r.success && r.status !== 404) throw new Error(r.msg || 'Failed');
      const all = r.success ? [r.pubkey, ...(r.old || [])] : [];
      return (await Promise.all(all.map((k) => readPublic(k).catch(() => null)))).filter(Boolean);
    });
    peers.set(id, { at: Date.now(), keys });
    keys.catch(() => peers.delete(id));
    return keys;
  };
  const sharedKey = (my, their) => {
    const id = `${my.id}|${their.id}`;
    if (!shared.has(id)) {
      shared.set(id, subtle.deriveKey({ name: 'ECDH', public: their.key }, my.key, { name: 'AES-GCM', length: 256 }, false, ['encrypt', 'decrypt']));
    }
    return shared.get(id);
  };
  const open = async (userId, iv, data) => {
    if (!subtle) return null;
    const attempt = async (theirs, tried) => {
      for (const my of [mine, ...older].filter(Boolean)) {
        for (const their of theirs) {
          const id = `${my.id}|${their.id}`;
          if (tried.has(id)) continue;
          tried.add(id);
          try { return await subtle.decrypt({ name: 'AES-GCM', iv: fromB64(iv) }, await sharedKey(my, their), data); } catch { /* the next one */ }
        }
      }
      return null;
    };
    const tried = new Set();
    // not with any key known here: they may have a new one
    return await attempt(await peer(userId), tried) || attempt(await peer(userId, 10000), tried);
  };
  const seal = async (userId, data) => {
    // the key they have now, not the one from when the page was opened
    const [their] = await peer(userId, 5000);
    if (!mine || !their) throw Object.assign(new Error('No key'), { nokey: true });
    const iv = random(12);
    return { iv: toB64(iv), data: await subtle.encrypt({ name: 'AES-GCM', iv }, await sharedKey(mine, their), data) };
  };

  // the text of a stored message ({ ciphertext, iv }) from or to a member; null: not readable
  const decrypt = async (userId, m) => {
    if (!m.ciphertext) return null;
    if (!m.iv || m.iv === PLAIN) return m.ciphertext;
    try {
      const buf = await open(userId, m.iv, fromB64(m.ciphertext));
      return buf && new TextDecoder().decode(buf);
    } catch { return null; }
  };
  const encrypt = async (userId, text) => {
    if (plainMode()) return { ciphertext: text, iv: PLAIN };
    const { iv, data } = await seal(userId, new TextEncoder().encode(text));
    return { ciphertext: toB64(data), iv };
  };
  const sealFile = async (userId, buffer) => (plainMode() ? { iv: PLAIN, data: buffer } : seal(userId, buffer));
  const openFile = async (userId, iv, buffer) => (iv === PLAIN ? buffer : open(userId, iv, buffer));

  // ── Unread badge (navbar, page title) ───────────────────────────────────────────────────────
  let count = 0;
  const title = () => {
    const bare = document.title.replace(/^\[\d+\]\s*/, '');
    const want = count > 0 ? `[${count}] ${bare}` : bare;
    if (document.title !== want) document.title = want;
  };
  // pages set their own title when they change in place (an observer would loop)
  setInterval(() => { if (count > 0) title(); }, 1000);

  const updateDmBadge = (n) => {
    count = Math.max(0, Number(n) || 0);
    const badge = document.getElementById('dm-badge');
    if (badge) {
      badge.textContent = count > 99 ? '99+' : String(count);
      badge.style.display = count > 0 ? 'inline-flex' : 'none';
    }
    title();
  };
  const incrementDmBadge = () => { if (document.getElementById('dm-badge')) updateDmBadge(count + 1); };
  const refreshDmBadge = async () => {
    try {
      const r = await api('GET', '/api/dm/unread');
      if (r.success) updateDmBadge(r.count);
    } catch { /* offline */ }
  };
  // read or deleted in another tab, by the other side, or without an announcement (do not disturb)
  window.addEventListener('dm:update', (e) => { if (['read', 'delete', 'new'].includes(e.detail?.kind)) refreshDmBadge(); });

  // f0ckm's profile page: its message button
  const setupProfileDmBtn = () => {
    const btn = document.getElementById('send-dm-btn');
    if (btn) btn.onclick = () => { if (btn.dataset.username) location.href = `/messages/${encodeURIComponent(btn.dataset.username.toLowerCase())}`; };
  };

  window.DMSystem = {
    get status() { return status; },
    crypto: !!subtle,
    get plain() { return plainMode(); },
    WORDS,
    get ways() { return ways; },
    readWays: readVault,
    passkey,
    api, ready, hasBackup, makeWords, saveWords, recover, startOver,
    peer, decrypt, encrypt, sealFile, openFile,
    updateDmBadge, incrementDmBadge, refreshDmBadge, setupProfileDmBtn,
  };

  const init = () => {
    setupProfileDmBtn();
    if (!session().logged_in) return;
    ready();
    if (document.getElementById('dm-badge')) refreshDmBadge();
    window.initMessagesPage?.();
  };
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', init, { once: true });
  else init();
})();
