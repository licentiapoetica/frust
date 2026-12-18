// The admin dashboard's extra lock (server/src/admin_confirm.rs), loaded for admins in every
// frontend (snippets/f0ck-core-script.html). When the server refuses a request because the admin has
// to confirm first (403 with the x-admin-confirm header), a dialog asks for the passkey or the
// password and the same request is sent again, so nothing typed on the page is lost. Opening a
// dashboard page works the same way; a full page load shows views/admin/confirm.html instead.
(() => {
  if (window.f0ckAdminConfirm) return;

  const csrf = () => (window.f0ckSession && window.f0ckSession.csrf_token)
    || document.querySelector('meta[name="csrf-token"]')?.content || '';
  const wants = (info) => ({ level: info.level, fresh: !!info.fresh, second: !!info.second, any: !!info.any });

  // Both resolve when the server accepted it, and reject with an Error whose message can be shown.
  const passkey = (info) => window.f0ckPasskeyAssert('/api/v2/admin/confirm', { 'X-CSRF-Token': csrf() },
    'No passkey was used: the prompt was closed, or this key holds none of your passkeys for this site.', wants(info));
  const password = async (info, value) => {
    const res = await fetch('/api/v2/admin/confirm', {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'Content-Type': 'application/json', 'Accept': 'application/json', 'X-CSRF-Token': csrf() },
      body: JSON.stringify(Object.assign(wants(info), { current_password: value })),
    });
    const data = await res.json().catch(() => ({ msg: 'Error ' + res.status }));
    if (!data.success) throw new Error(data.msg || 'Not confirmed');
  };

  const el = (tag, cls, text) => {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text) e.textContent = text;
    return e;
  };
  const button = (cls, text) => {
    const b = el('button', 'admin-confirm-btn' + (cls ? ' ' + cls : ''), text);
    b.type = 'button';
    return b;
  };

  // Resolves with true once confirmed, false when it was closed.
  const dialog = (info) => new Promise((resolve) => {
    const box = el('dialog', 'admin-confirm');
    box.setAttribute('aria-labelledby', 'admin-confirm-title');
    // (no <h3>: the light themes make every heading black)
    const title = el('div', 'admin-confirm-title', 'Admin dashboard');
    title.id = 'admin-confirm-title';
    const error = el('p', 'admin-confirm-error');
    error.setAttribute('role', 'alert');
    const actions = el('div', 'admin-confirm-actions');
    box.append(title, el('p', 'admin-confirm-text', info.text));
    let done = false;
    let busy = false;
    const finish = (ok) => {
      if (done) return;
      done = true;
      if (box.open) box.close();
      box.remove();
      resolve(ok);
    };
    const run = async (confirming) => {
      if (busy) return;
      busy = true;
      error.textContent = '';
      box.classList.add('is-busy');
      try {
        await confirming();
        finish(true);
      } catch (e) {
        error.textContent = (e && e.message) || 'Not confirmed';
      } finally {
        busy = false;
        box.classList.remove('is-busy');
      }
    };

    if (info.password) {
      const form = el('form', 'admin-confirm-form');
      const input = el('input', 'admin-confirm-input');
      input.type = 'password';
      input.autocomplete = 'current-password';
      input.placeholder = 'Password';
      input.setAttribute('aria-label', 'Password');
      const ok = button('', 'Confirm');
      ok.type = 'submit';
      form.append(input, ok);
      form.addEventListener('submit', (e) => {
        e.preventDefault();
        e.stopPropagation();
        if (input.value) run(() => password(info, input.value));
      });
      box.append(form);
    }
    if (info.passkey) {
      const use = button('is-primary', 'Use a passkey');
      use.addEventListener('click', () => run(() => passkey(info)));
      actions.append(use);
    }
    if (info.blocked) {
      const link = el('a', 'admin-confirm-btn is-primary', 'Passkey settings');
      link.href = '/settings#passkeys';
      link.addEventListener('click', () => finish(false));
      actions.append(link);
    }
    const cancel = button('', info.blocked ? 'Close' : 'Cancel');
    cancel.addEventListener('click', () => finish(false));
    actions.append(cancel);
    box.append(error, actions);
    box.addEventListener('close', () => finish(false));
    // the site's shortcuts (r, arrows, ...) stay out of it
    box.addEventListener('keydown', (e) => e.stopPropagation());
    document.body.append(box);
    box.showModal();
    // Nothing to choose: go straight to the browser's passkey prompt
    if (info.passkey && !info.password) run(() => passkey(info));
  });

  let asking = null;
  const ask = (info) => {
    if (!asking) asking = dialog(info).finally(() => { asking = null; });
    return asking;
  };

  // What the refusal asks for: in its JSON, or in the confirm page
  const infoOf = async (res) => {
    try {
      const text = await res.clone().text();
      if ((res.headers.get('content-type') || '').includes('application/json')) return JSON.parse(text).confirm || null;
      const data = new DOMParser().parseFromString(text, 'text/html').getElementById('admin-confirm-data');
      return data ? JSON.parse(data.textContent) : null;
    } catch (e) {
      return null;
    }
  };

  // Only something the admin just did asks: not a page loaded ahead of a click, nor a page that
  // refreshes itself in the background.
  const mayAsk = (input, init) => {
    const isReq = typeof Request !== 'undefined' && input instanceof Request;
    const method = String((init && init.method) || (isReq ? input.method : 'GET')).toUpperCase();
    if (method !== 'GET' && method !== 'HEAD') return true;
    const headers = new Headers((init && init.headers) || (isReq ? input.headers : undefined));
    if (['Purpose', 'X-Purpose', 'Sec-Purpose'].some((h) => (headers.get(h) || '').includes('prefetch'))) return false;
    return navigator.userActivation ? navigator.userActivation.isActive : true;
  };

  const send = window.fetch;
  window.fetch = async function (input, init) {
    let may = false;
    try { may = mayAsk(input, init); } catch (e) { /* fetch says what's wrong with it */ }
    // a Request's body can only be sent once
    const again = typeof Request !== 'undefined' && input instanceof Request ? input.clone() : input;
    let res = await send.call(this, input, init);
    // a setting may ask for two different passkeys, one after the other
    for (let i = 0; may && i < 4 && res.status === 403 && res.headers.get('x-admin-confirm'); i++) {
      const info = await infoOf(res);
      if (!info || !(await ask(info))) return res;
      res = await send.call(this, again instanceof Request ? again.clone() : again, init);
    }
    return res;
  };

  window.f0ckAdminConfirm = { passkey, password };
})();
