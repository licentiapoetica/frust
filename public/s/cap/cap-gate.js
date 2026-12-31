/*
 * Captcha popup before uploads, comments and adding tags (`cap.uploads` / `cap.comments` / `cap.tags`).
 *
 *   try { await window.f0ckCaptchaGate('upload'); } catch { return; }   // rejects when cancelled
 *
 * Asks the server whether this account needs a captcha right now (it may still hold a pass from an
 * earlier one). If so, shows the popup from views/snippets/cap-gate.html, loads the widget (Cap or
 * the moving letters, as set for that action) on first use, and after solving trades the token for a
 * pass (POST /api/cap/pass). The server enforces the same rule, so skipping this only gets the
 * request refused.
 *
 * Adding tags needs no call: every script's request to /api/v2/tags/… that is refused for the captcha
 * opens the popup and is sent again once it is solved.
 */
(() => {
  if (window.f0ckCaptchaGate) return;
  const tpl = document.getElementById('cap-gate-template');
  if (!tpl) return;
  const scopes = new Set((tpl.dataset.scopes || '').split(',').filter(Boolean));
  const pending = new Map(); // scope -> promise, so parallel calls share one popup

  const loadScript = (src) => new Promise((resolve, reject) => {
    const s = document.createElement('script');
    s.src = src;
    s.onload = resolve;
    s.onerror = () => reject(new Error('Failed to load ' + src));
    document.head.appendChild(s);
  });
  const loadCap = async (widget) => {
    if (!window.f0ckCapLoad) await loadScript(tpl.dataset.configSrc);
    await window.f0ckCapLoad(widget);
  };
  const csrf = () => window.f0ckSession?.csrf_token || window.scrollerCsrf || document.querySelector('meta[name="csrf-token"]')?.content || '';

  const show = (scope) => new Promise((resolve, reject) => {
    const overlay = document.importNode(tpl.content.firstElementChild, true);
    const own = [...overlay.querySelectorAll('template[data-scope]')].find((t) => t.dataset.scope === scope);
    const widget = document.importNode(own.content.firstElementChild, true);
    own.replaceWith(widget);
    const errorEl = overlay.querySelector('.cap-gate-error');
    const before = document.activeElement;
    let done = false;
    const finish = (ok, err) => {
      if (done) return;
      done = true;
      document.removeEventListener('keydown', onKey, true);
      overlay.remove();
      // back to the comment or the tag being typed
      if (before?.isConnected && before !== document.body) before.focus({ preventScroll: true });
      ok ? resolve() : reject(err || new Error('Captcha cancelled'));
    };
    const onKey = (e) => { if (e.key === 'Escape') { e.stopPropagation(); finish(false); } };
    overlay.querySelector('.cap-gate-cancel')?.addEventListener('click', () => finish(false));
    overlay.addEventListener('click', (e) => { if (e.target === overlay) finish(false); });
    document.addEventListener('keydown', onKey, true);

    widget.addEventListener('solve', async (e) => {
      errorEl.textContent = '';
      try {
        const res = await fetch('/api/cap/pass', {
          method: 'POST',
          credentials: 'same-origin',
          headers: { 'Content-Type': 'application/json', 'X-CSRF-Token': csrf() },
          body: JSON.stringify({ scope, 'cap-token': e.detail?.token || '' }),
        });
        const data = await res.json().catch(() => ({}));
        if (data.success) return finish(true);
        errorEl.textContent = data.error || data.msg || 'Captcha failed, please try again.';
      } catch {
        errorEl.textContent = 'Network error, please try again.';
      }
      try { widget.reset(); } catch {}
    });

    document.body.appendChild(overlay);
    loadCap(widget).then(() => {
      // moving letters: ready to type
      if (!done && widget.localName === 'cap-letters') widget.input?.focus();
    }).catch((err) => {
      errorEl.textContent = 'Captcha failed to load.';
      console.error('[captcha]', err);
    });
  });

  window.f0ckCaptchaGate = async (scope) => {
    if (!scopes.has(scope)) return;
    if (pending.has(scope)) return pending.get(scope);
    const p = (async () => {
      const status = await fetch(`/api/cap/pass?scope=${encodeURIComponent(scope)}`, { credentials: 'same-origin', cache: 'no-store' })
        .then((r) => r.json()).catch(() => null);
      // Unknown state (network error): go ahead, the server still checks
      if (!status || status.required !== true) return;
      await show(scope);
    })();
    pending.set(scope, p);
    try { return await p; } finally { pending.delete(scope); }
  };

  const send = window.fetch;
  window.fetch = async function (input, init) {
    const res = await send.call(this, input, init);
    if (res.status !== 403 || typeof input !== 'string' || !input.startsWith('/api/v2/tags/')) return res;
    const data = await res.clone().json().catch(() => null);
    if (data?.captcha_required !== 'tag') return res;
    // cancelled: the script gets the refusal and shows its message
    try { await window.f0ckCaptchaGate('tag'); } catch { return res; }
    return send.call(this, input, init);
  };
})();
