// Passkey login and confirmation (registered users), shared by every frontend and the private
// society's gate (views/index.html), which has no f0ck-core.js: the WebAuthn round trip of
// /api/v2/settings/passkeys/{login,confirm}/{begin,finish}, and of the admin dashboard's lock
// (admin-confirm.js). Loaded by snippets/f0ck-core-script.html.
(() => {
  // Why passkeys can't be used on this page ('' when they can). Browsers offer passkeys only on a
  // secure page (https://, or localhost): on plain http they hide the whole API, which is no reason
  // to blame the browser. passkey.js, passkey-signup.js, settings and the gate use it too.
  window.f0ckPasskeyUnsupported = () => {
    if (window.PublicKeyCredential && navigator.credentials) return '';
    if (window.isSecureContext === false) {
      return 'Passkeys only work on a secure page: open this site over https:// (or on localhost). On '
        + window.location.origin + ' your browser turns them off.';
    }
    return 'Passkeys are not supported in this browser.';
  };

  const toB64url = (buf) => btoa(String.fromCharCode(...new Uint8Array(buf))).split('+').join('-').split('/').join('_').replace(/=+$/, '');

  // A passkey can hand the page a secret that is always the same (WebAuthn's PRF extension; not every
  // passkey and browser has it). The private messages' key is locked with it (messages.js). It never goes
  // to the server: send single fields of a credential, never getClientExtensionResults().
  const KEPT = 'f0ck_dm_passkey';
  window.f0ckPasskeySecret = {
    // the `extensions` of a prompt that should give it
    ask: () => ({ prf: { eval: { first: new TextEncoder().encode('f0ck private messages 1') } } }),
    // { id, key } (base64url), or null when this passkey has none
    of: async (cred) => {
      const first = cred.getClientExtensionResults?.().prf?.results?.first;
      if (!first) return null;
      const base = await crypto.subtle.importKey('raw', first, 'HKDF', false, ['deriveBits']);
      const info = new TextEncoder().encode('f0ck dm key');
      return { id: toB64url(cred.rawId), key: toB64url(await crypto.subtle.deriveBits({ name: 'HKDF', hash: 'SHA-256', salt: new Uint8Array(32), info }, base, 256)) };
    },
    // From the login to the page that follows it, where messages.js takes it (and it is gone): the
    // messages open without a second prompt
    keep: async (cred) => {
      try {
        const got = await window.f0ckPasskeySecret.of(cred);
        if (got) sessionStorage.setItem(KEPT, JSON.stringify({ ...got, at: Date.now() }));
      } catch { /* the messages ask for it themselves */ }
    },
    take: () => {
      try {
        const got = JSON.parse(sessionStorage.getItem(KEPT));
        sessionStorage.removeItem(KEPT);
        return got && Date.now() - got.at < 5 * 60000 ? got : null;
      } catch { return null; }
    },
  };

  // Resolves when the server accepted the passkey, rejects with an Error whose message can be shown.
  // `beginBody`: sent along to <base>/begin. `secret`: also unlock the private messages with it.
  const f0ckPasskeyAssert = window.f0ckPasskeyAssert = async (base, headers, notAllowedMsg, beginBody, secret) => {
    const unsupported = window.f0ckPasskeyUnsupported();
    if (unsupported) throw new Error(unsupported);
    const b64urlToArr = (s) => Uint8Array.from(atob(s.split('-').join('+').split('_').join('/')), (c) => c.charCodeAt(0));
    const hdrs = Object.assign({ 'Content-Type': 'application/json' }, headers || {});
    const beginRes = await fetch(base + '/begin', { method: 'POST', headers: hdrs, body: JSON.stringify(beginBody || {}) });
    const beginData = await beginRes.json();
    if (!beginData.success) throw new Error(beginData.msg || 'Server error');
    const opts = beginData.options;
    let cred;
    try {
      cred = await navigator.credentials.get({ publicKey: {
        challenge: b64urlToArr(opts.challenge),
        rpId: opts.rpId,
        allowCredentials: (opts.allowCredentials || []).map((c) => ({ type: c.type, id: b64urlToArr(c.id) })),
        userVerification: opts.userVerification || 'preferred',
        timeout: opts.timeout || 60000,
        ...(secret ? { extensions: window.f0ckPasskeySecret.ask() } : {}),
      } });
    } catch (e) {
      // Browsers answer NotAllowedError both for a closed prompt and for a security key / password
      // manager without a passkey for this site (on purpose: sites can't probe for passkeys)
      if (e && e.name === 'NotAllowedError') throw new Error(notAllowedMsg);
      throw e;
    }
    const finishRes = await fetch(base + '/finish', {
      method: 'POST',
      headers: hdrs,
      body: JSON.stringify({
        challenge: opts.challenge,
        credentialId: toB64url(cred.rawId),
        clientDataJSON: toB64url(cred.response.clientDataJSON),
        authenticatorData: toB64url(cred.response.authenticatorData),
        signature: toB64url(cred.response.signature),
        userHandle: cred.response.userHandle ? toB64url(cred.response.userHandle) : null,
      }),
    });
    const finishData = await finishRes.json();
    if (!finishData.success) throw new Error(finishData.msg || 'Authentication failed');
    if (secret) await window.f0ckPasskeySecret.keep(cred);
  };

  // Login: the session is set when this resolves (reload the page then). Each frontend has its own
  // button for it.
  const PASSKEY_NOT_SET_UP = 'No passkey for this site was found on your security key or password manager. Is it set up here yet? Sign in with your password, then add it under Settings → Passkeys. (Closed the prompt, or your password manager is locked? Just try again.)';
  window.f0ckPasskeyLogin = () => f0ckPasskeyAssert('/api/v2/settings/passkeys/login', null, PASSKEY_NOT_SET_UP, null, true);

  // Confirm the signed-in owner with one of the account's passkeys (account changes that otherwise
  // need the current password: always for passkey-only accounts, by choice for a new API key).
  window.f0ckPasskeyConfirm = () => {
    const csrf = (window.f0ckSession && window.f0ckSession.csrf_token) || document.querySelector('meta[name="csrf-token"]')?.content || '';
    return f0ckPasskeyAssert('/api/v2/settings/passkeys/confirm', { 'X-CSRF-Token': csrf },
      'No passkey of your account was used: the prompt was closed, or this security key / password manager holds none of them. Try again with one listed under Settings → Passkeys.');
  };

  // `doFetch()` returns a fetch promise. When the server answers `{ reauth: "passkey" }`, confirm with
  // a passkey and send the request once more. Resolves with the JSON answer.
  window.f0ckWithReauth = async (doFetch) => {
    let data = await (await doFetch()).json();
    if (data && data.reauth === 'passkey') {
      await window.f0ckPasskeyConfirm();
      data = await (await doFetch()).json();
    }
    return data;
  };
})();
