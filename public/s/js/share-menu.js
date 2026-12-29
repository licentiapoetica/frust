/* Share menu (views/snippets/share-modal.html) and the public links list
   (views/snippets/share-row.html, also on /admin/shares; server: crate::share).
   Opens the menu with a class (without JavaScript the #share-modal link opens it via :target),
   copies links, offers the browser's own share sheet, and sends the forms with fetch: a new link
   appears in the list (and is copied), a deleted one leaves it. Delegated listeners on the
   document, so it keeps working after f0ckm swaps in the next item. */
(() => {
  const modal = () => document.getElementById('share-modal');

  const markNative = (root) => {
    if (!navigator.share) return;
    root.querySelectorAll('.sm-native').forEach((b) => b.classList.add('sm-native-on'));
  };

  const open = () => {
    const m = modal();
    if (!m) return;
    markNative(m);
    m.classList.add('sm-open');
    document.body.classList.add('sm-modal-open');
    const first = m.querySelector('#share-item-url');
    if (first) first.select();
  };

  const close = () => {
    resetCopied();
    const m = modal();
    if (m) m.classList.remove('sm-open');
    document.body.classList.remove('sm-modal-open');
    if (location.hash === '#share-modal') history.replaceState(history.state, '', location.pathname + location.search);
  };

  // The copy button whose link is in the clipboard says so itself: a check mark, plus "Copied" where
  // it has a text. It stays until something else is copied or the menu closes; copying the same
  // link again shows the button's own content for a blink, so the click is seen.
  let copied = null; // { btn, nodes, timer }
  const resetCopied = () => {
    if (!copied) return;
    clearTimeout(copied.timer);
    copied.btn.replaceChildren(...copied.nodes);
    copied.btn.classList.remove('sm-copied');
    copied = null;
  };
  const markCopied = (btn) => {
    const again = !!copied && copied.btn === btn;
    resetCopied();
    if (!btn) return;
    const show = () => {
      const check = document.createElement('i');
      check.className = 'fa-solid fa-check';
      const hasText = btn.textContent.trim() !== '';
      btn.replaceChildren(check, ...(hasText ? [' Copied'] : []));
      btn.classList.add('sm-copied');
    };
    copied = { btn, nodes: [...btn.childNodes], timer: 0 };
    if (again) copied.timer = setTimeout(show, 150);
    else show();
  };

  const copyText = async (text, btn, input) => {
    try {
      await navigator.clipboard.writeText(text);
      markCopied(btn);
      return true;
    } catch (_) {
      if (input) {
        input.select();
        try {
          if (document.execCommand('copy')) {
            markCopied(btn);
            return true;
          }
        } catch (_) { /* nothing left to try */ }
      }
      return false;
    }
  };

  const scopeOf = (el) => el.closest('#share-modal') || el.closest('.adm-shares') || document;

  const setStatus = (scope, msg, error) => {
    const s = scope.querySelector('.sm-status');
    if (!s) return;
    s.textContent = msg || '';
    s.classList.toggle('sm-status-error', !!error);
  };

  const syncEmpty = (scope) => {
    const list = scope.querySelector('.sm-links');
    const empty = scope.querySelector('.sm-empty');
    if (list && empty) empty.classList.toggle('sm-hidden', list.children.length > 0);
  };

  document.addEventListener('click', (e) => {
    const opener = e.target.closest('[data-share-open]');
    if (opener) {
      e.preventDefault();
      open();
      return;
    }
    const m = modal();
    if (m && (e.target === m || e.target.closest('#share-modal [data-share-close]'))) {
      e.preventDefault();
      close();
      return;
    }
    const copy = e.target.closest('[data-share-copy]');
    if (copy) {
      e.preventDefault();
      const input = document.querySelector(copy.dataset.shareCopy);
      if (input) copyText(input.value, copy, input);
      return;
    }
    const native = e.target.closest('[data-share-native]');
    if (native && navigator.share) {
      e.preventDefault();
      navigator.share({ url: native.dataset.shareNative }).catch(() => {});
    }
  }, true); // capture: before the item page's own click handlers, which may stop the event

  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape' && modal()?.classList.contains('sm-open')) close();
  });

  // Opened by its hash (a no-JavaScript link, or a reload of one): use the class instead
  const fromHash = () => {
    if (location.hash === '#share-modal') open();
  };
  window.addEventListener('hashchange', fromHash);
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', fromHash);
  else fromHash();

  document.addEventListener('submit', async (e) => {
    const form = e.target.closest('.sm-create, .sm-revoke, .sm-prune');
    if (!form) return;
    e.preventDefault();
    const scope = scopeOf(form);
    const body = new URLSearchParams(new FormData(form));
    body.delete('back');
    const btn = form.querySelector('button[type="submit"]');
    if (btn) btn.disabled = true;
    let data = {};
    try {
      const res = await fetch(form.getAttribute('action'), {
        method: 'POST',
        credentials: 'same-origin',
        headers: {
          Accept: 'application/json',
          'X-Requested-With': 'XMLHttpRequest',
          'Content-Type': 'application/x-www-form-urlencoded',
          'X-CSRF-Token': (window.getCsrfToken && window.getCsrfToken()) || body.get('csrf_token') || '',
        },
        body,
      });
      data = await res.json().catch(() => ({}));
    } catch (_) {
      data = { msg: 'Network error' };
    }
    if (btn) btn.disabled = false;
    if (!data.success) {
      setStatus(scope, data.msg || 'That didn\'t work', true);
      return;
    }

    if (form.classList.contains('sm-create')) {
      const list = scope.querySelector('.sm-links');
      if (list && data.row_html) list.insertAdjacentHTML('afterbegin', data.row_html);
      const note = form.querySelector('[name="note"]');
      if (note) note.value = '';
      const pw = form.querySelector('[name="password"]');
      if (pw) pw.value = '';
      const url = data.link && data.link.url;
      const input = url && list && list.querySelector('.sm-url');
      const copied = url ? await copyText(url, null, input) : false;
      setStatus(scope, copied ? 'Link made and copied.' : 'Link made.');
      if (input) input.select();
    } else if (form.classList.contains('sm-revoke')) {
      const row = form.closest('.sm-link');
      if (row) row.remove();
      setStatus(scope, data.msg || 'Link deleted.');
    } else {
      scope.querySelectorAll('.sm-link:not(.sm-link-active)').forEach((r) => r.remove());
      form.remove();
      setStatus(scope, data.msg || 'Done.');
    }
    syncEmpty(scope);
  });
})();
