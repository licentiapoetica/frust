/*
 * f0ck-core.js: the shared part of the f0ckm client, used by every frontend.
 *
 * The default frontend loads it right before f0ckm.js; the alternative frontends (views/frontends/*)
 * load it on every page through their shell. It holds what the shared page scripts (messages.js,
 * admin.js, settings.js, comments.js, ...) expect from the page, so they work in any frontend:
 *
 *   getCsrfToken, escHTML, f0ckTimeAgo, f0ckFormatDateFull, updateGlobalTimestamps, ModAction,
 *   f0ckPasskeyLogin (WebAuthn login of registered users),
 *   F0ckLive (the live WebSocket /api/notifications/ws: tab id, reconnect, active pings)
 *
 * f0ckCommentFx (comment text effects [rb] [reich] [krebs] [glitch] [badapple], see the end of the file),
 * f0ckLoadEmojis / f0ckEmojify (custom emojis :name: in comments, for the frontends' renderers),
 * updateBrandImage / updateBrandText / updateBrandStyle / applyBrandEvent (the navbar brand, see below),
 * the exclude-tag buttons of the frontends' tag lists (f0ckAddExcludeButton, f0ckSyncExcluded, see below),
 * and fallbacks for what f0ckm.js provides on the default frontend (showFlash, flashMessage,
 * loadPageAjax, updateMotdUI). A fallback is only set when nothing defined the
 * name yet; f0ckm.js (loaded after this file) and the frontends' own scripts replace them. The
 * fallbacks call the frontend's hooks when it registered them:
 *
 *   window.f0ckFrontend = { flash(message, type), motd(text), brand(url, text) }
 *
 * Frontends get live events with F0ckLive.onMessage(data => ...) and start the connection with
 * F0ckLive.start() (connect + reconnect when the tab becomes visible or focused + active pings).
 * f0ckm.js registers its own handlers and calls F0ckLive.connect()/ping() itself.
 *
 * Contract for frontends: docs in views/frontends/README.md.
 */

if (typeof window.f0ckDebug !== 'function') {
  window.f0ckDebug = (...args) => {
    if (window.f0ckSession?.development) console.log(...args);
  };
}

window.getCsrfToken = () => {
  return (window.f0ckSession && window.f0ckSession.csrf_token) ||
         document.querySelector('meta[name="csrf-token"]')?.getAttribute('content') ||
         document.querySelector('input[name="csrf_token"]')?.value ||
         '';
};

window.escHTML = (str) => {
  if (!str) return '';
  const div = document.createElement('div');
  div.textContent = str;
  return div.innerHTML;
};

(() => {
  // Global Timeago — uses Intl.RelativeTimeFormat for native, correctly-localized output
  const timeAgo = (date) => {
      const i18n = window.f0ckI18n || {};
      const lang = i18n.lang || navigator.language || 'en';
      const seconds = Math.floor((new Date() - new Date(date)) / 1000);

      if (seconds < 5) return i18n.timeago_just_now || 'just now';

      const intervals = [
          { unit: 'year',   seconds: 31536000 },
          { unit: 'month',  seconds: 2592000  },
          { unit: 'week',   seconds: 604800   },
          { unit: 'day',    seconds: 86400    },
          { unit: 'hour',   seconds: 3600     },
          { unit: 'minute', seconds: 60       },
          { unit: 'second', seconds: 1        }
      ];

      for (const interval of intervals) {
          const count = Math.floor(seconds / interval.seconds);
          if (count >= 1) {
              try {
                  // Force fallback for custom/unrecognized locales like 'zange'
                  if (lang === 'zange') throw new Error('Force fallback');
                  const rtf = new Intl.RelativeTimeFormat(lang, { numeric: 'auto' });
                  return rtf.format(-count, interval.unit);
              } catch (e) {
                  // Intl not available — fall back to i18n strings
                  const key = count === 1 ? `timeago_${interval.unit}` : `timeago_${interval.unit}s`;
                  const tpl = i18n[key] || `{n} ${interval.unit}${count !== 1 ? 's' : ''}`;
                  const timeStr = tpl.replace('{n}', count).replace('{s}', count !== 1 ? 's' : '');
                  const agoTpl = i18n.timeago_ago || '{t} ago';
                  return agoTpl.replace('{t}', timeStr);
              }
          }
      }
      return i18n.timeago_just_now || 'just now';
  };

  // Expose globally so comments.js, user_comments.js, messages.js etc. can use the same i18n-aware implementation
  window.f0ckTimeAgo = timeAgo;

  // Format an ISO date string as DD.MM.YYYY - HH:MM:SS in local time
  const formatDateFull = (dateStr) => {
      const d = new Date(dateStr);
      if (isNaN(d.getTime())) return dateStr;
      const pad = n => String(n).padStart(2, '0');
      return `${pad(d.getDate())}.${pad(d.getMonth() + 1)}.${d.getFullYear()} - ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
  };
  window.f0ckFormatDateFull = formatDateFull;

  const updateGlobalTimestamps = () => {
      document.querySelectorAll('.timeago').forEach(el => {
          // On first run, seed data-iso from the server-rendered tooltip (raw ISO string)
          // so we always have a reliable source for time calculations even after the
          // tooltip is rewritten to the human-readable DD.MM.YYYY format.
          if (!el.dataset.iso && el.hasAttribute('tooltip')) {
              el.dataset.iso = el.getAttribute('tooltip');
          }

          // Use data-iso (seeded above) → data-ts (sidebar) → tooltip as fallback
          const isoStr = el.dataset.iso || el.getAttribute('data-ts');
          if (isoStr) {
              const newTime = timeAgo(isoStr);
              if (el.textContent !== newTime) {
                  el.textContent = newTime;
              }
              // Update tooltip to show nicely formatted local date instead of raw ISO string
              if (el.hasAttribute('tooltip')) {
                  const niceFull = formatDateFull(isoStr);
                  if (el.getAttribute('tooltip') !== niceFull) {
                      el.setAttribute('tooltip', niceFull);
                  }
              }
          }
      });

      // Also reformat tooltip on static date elements (e.g. .stat-joined on profiles)
      // that carry a data-iso attribute but are NOT .timeago (text content not updated).
      document.querySelectorAll('[data-iso][tooltip]:not(.timeago)').forEach(el => {
          const isoStr = el.dataset.iso;
          if (isoStr) {
              const niceFull = formatDateFull(isoStr);
              if (el.getAttribute('tooltip') !== niceFull) {
                  el.setAttribute('tooltip', niceFull);
              }
          }
      });
  };
  // Expose globally so AJAX content hooks can re-stamp immediately after injection
  window.updateGlobalTimestamps = updateGlobalTimestamps;
})();

// Mod Action Modal
class ModAction {
  static confirm(title, promptHtml, callback, options = {}) {
    const modal = document.getElementById('mod-action-modal');
    if (!modal) return window.flashMessage('Error: Mod modal not found', 3000, 'error');
    const titleEl = document.getElementById('mod-action-title');
    const contentEl = document.getElementById('mod-action-content');
    const reasonEl = document.getElementById('mod-reason');
    const confirmBtn = document.getElementById('mod-action-confirm');
    const cancelBtn = document.getElementById('mod-action-cancel');
    const errorEl = document.getElementById('mod-action-error');

    const singleLine = options.singleLine || false;
    const hideReason = options.hideReason || false;
    const allowEmpty = options.allowEmpty || false;
    const i18n = window.f0ckI18n || {};

    titleEl.innerText = title;
    if (options.unsafeContent) {
      contentEl.innerHTML = promptHtml; // Trusted admin-only content — skip sanitizer
    } else {
      contentEl.innerHTML = Sanitizer.clean(promptHtml);
    }

    reasonEl.value = '';
    errorEl.style.display = 'none';
    modal.style.display = 'flex';

    // Apply single-line mode: style the textarea to look and act like a text input
    if (singleLine) {
      reasonEl.rows = 1;
      reasonEl.style.resize = 'none';
      reasonEl.style.overflow = 'hidden';
      reasonEl.style.height = 'auto';
    } else {
      reasonEl.rows = 3;
      reasonEl.style.resize = '';
      reasonEl.style.overflow = '';
      reasonEl.style.height = '';
    }

    if (hideReason) {
      reasonEl.style.display = 'none';
    } else {
      reasonEl.style.display = 'block';
      reasonEl.placeholder = options.placeholder ||
        (allowEmpty ? (i18n.reason_optional || 'Reason (optional)') : (i18n.reason_required_label || 'Reason (required)'));
      reasonEl.focus();
    }

    confirmBtn.innerText = options.confirmText || (hideReason ? (i18n.confirm_yes || 'Yes') : (i18n.confirm_btn || 'Confirm'));
    cancelBtn.innerText = options.cancelText || (hideReason ? (i18n.confirm_no || 'No') : (i18n.cancel_btn || 'Cancel'));

    confirmBtn.style.display = options.hideConfirm ? 'none' : '';
    cancelBtn.style.display = options.hideCancel ? 'none' : '';

    const close = () => {
      modal.style.display = 'none';
      cleanup();
    };

    const onConfirm = async () => {
      const reason = reasonEl.value.trim();
      if (!hideReason && !allowEmpty && !reason) {
        errorEl.innerText = (window.f0ckI18n && window.f0ckI18n.reason_required) || 'Reason is required.';
        errorEl.style.display = 'block';
        return;
      }
      errorEl.style.display = 'none';
      confirmBtn.disabled = true;
      confirmBtn.innerText = (window.f0ckI18n && window.f0ckI18n.processing) || 'Processing...';

      try {
        await callback(hideReason ? null : reason);
        close();
      } catch (e) {
        errorEl.innerText = e.message || 'Error occurred';
        errorEl.style.display = 'block';
        confirmBtn.disabled = false;
        confirmBtn.innerText = options.confirmText || (hideReason ? (i18n.confirm_yes || 'Yes') : (i18n.confirm_btn || 'Confirm'));
      }
    };

    // Block Enter from inserting newlines in single-line mode; instead submit
    const enterHandler = singleLine ? (e) => {
      if (e.key === 'Enter') { e.preventDefault(); onConfirm(); }
    } : null;
    if (enterHandler) reasonEl.addEventListener('keydown', enterHandler);

    const cleanup = () => {
      confirmBtn.onclick = null;
      cancelBtn.onclick = null;
      confirmBtn.style.display = '';
      cancelBtn.style.display = '';
      if (enterHandler) reasonEl.removeEventListener('keydown', enterHandler);
      confirmBtn.disabled = false;
    };

    confirmBtn.onclick = onConfirm;
    cancelBtn.onclick = close;

    modal.onclick = (e) => {
      if (e.target === modal) close();
    };
  }
}
window.ModAction = ModAction;

/**
 * Asks in the page instead of the browser's confirm(). Resolves to true (yes) or false.
 *   yes       the button's text
 *   password  a password field's first value (asks for one when it is a string)
 *   run       async (password) => {...}: done before the dialog closes; what it throws is shown in it
 */
window.f0ckAsk = (text, { yes = 'Yes', no = 'Cancel', password = null, run = null } = {}) => new Promise(done => {
  if (document.querySelector('dialog.f0ck-ask[open]')) { done(false); return; }
  const make = (tag, cls, content) => { const n = document.createElement(tag); n.className = cls; if (content) n.textContent = content; return n; };
  const dlg = make('dialog', 'f0ck-ask');
  const form = make('form', 'f0ck-ask-form');
  const problem = make('p', 'f0ck-ask-problem');
  problem.setAttribute('role', 'alert');
  problem.hidden = true;
  const field = make('input', 'f0ck-ask-field');
  field.type = 'password';
  field.maxLength = 100;
  field.autocomplete = 'off';
  field.required = true;
  field.value = password || '';
  const label = make('label', 'f0ck-ask-label', 'Password of the post');
  label.append(field);
  const buttons = make('div', 'f0ck-ask-buttons');
  const cancel = make('button', 'f0ck-ask-no', no);
  cancel.type = 'button';
  const ok = make('button', 'f0ck-ask-yes', yes);
  ok.type = 'submit';
  buttons.append(cancel, ok);
  form.append(make('p', 'f0ck-ask-text', text), ...(password === null ? [] : [label]), problem, buttons);
  dlg.append(form);
  const close = answer => { dlg.close(); dlg.remove(); done(answer); };
  cancel.addEventListener('click', () => close(false));
  dlg.addEventListener('cancel', e => { e.preventDefault(); close(false); });
  // (a click beside it lands on the dialog itself, its contents are the form)
  dlg.addEventListener('mousedown', e => { if (e.target === dlg) close(false); });
  // the page's own keys and form scripts don't see any of it
  ['keydown', 'keyup', 'click'].forEach(t => dlg.addEventListener(t, e => e.stopPropagation()));
  form.addEventListener('submit', async e => {
    e.preventDefault();
    e.stopPropagation();
    if (!run) { close(true); return; }
    ok.disabled = true;
    try {
      await run(password === null ? null : field.value);
      if (dlg.isConnected) close(true);
    } catch (err) {
      problem.textContent = err.message || 'Failed';
      problem.hidden = false;
      ok.disabled = false;
    }
  });
  document.body.append(dlg);
  dlg.showModal();
  (password === '' ? field : ok).focus();
});

// ── Live connection (/api/notifications/ws) ───────────────────────────────────────────────
// One socket per tab. The server knows the tab by tabId (kept per tab in sessionStorage) and uses
// the connection for notifications, DMs, presence and live page updates.
window.F0ckLive = (() => {
  const messageHandlers = [];
  const openHandlers = [];
  const maxRetries = 20;
  let ws = null;
  let retryCount = 0;
  let retryTimer = null;
  let started = false;

  // The server answers every connection of somebody banned with "go to /banned". On that page itself
  // this would load it over and over, so there the connection ends with it. (It can connect again
  // after an in-place change to another page.)
  const onBannedPage = () => /^\/banned\/?$/.test(location.pathname);
  let bannedHere = false;

  let tabId = null;
  try {
    tabId = sessionStorage.getItem('f0ck_tab_id');
    if (!tabId) {
      tabId = Math.random().toString(36).slice(2);
      sessionStorage.setItem('f0ck_tab_id', tabId);
    }
  } catch (e) {
    tabId = Math.random().toString(36).slice(2);
  }

  const url = () => {
    const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
    let u = `${proto}//${location.host}/api/notifications/ws?tabId=${tabId}`;
    try {
      const fp = localStorage.getItem('f0ck_anon_ssh_fp');
      if (fp) u += `&fp=${encodeURIComponent(fp)}`;
      const hw = localStorage.getItem('f0ck_anon_hw_fp') || window.f0ckAnonSSH?.hwFingerprint;
      if (hw) u += `&hw=${encodeURIComponent(hw)}`;
    } catch (e) {}
    return u;
  };

  const connect = () => {
    if (bannedHere && onBannedPage()) return;
    bannedHere = false;
    if (ws) {
      // Detach first: close() fires onclose, which would schedule a retry
      ws.onclose = null;
      ws.close();
    }
    clearTimeout(retryTimer);
    window.f0ckDebug(`[F0ckLive] Opening live socket (tabId: ${tabId})...`);
    const sock = new WebSocket(url());
    ws = sock;
    sock.onopen = () => {
      window.f0ckDebug('[F0ckLive] Live socket connected');
      retryCount = 0;
      document.documentElement.dataset.sseReady = '1';
      document.dispatchEvent(new CustomEvent('f0ck:sse_ready'));
      openHandlers.forEach((fn) => { try { fn(); } catch (err) { console.error('[F0ckLive] open handler', err); } });
    };
    sock.onmessage = (e) => {
      let data;
      try { data = JSON.parse(e.data); } catch (err) { console.error('[F0ckLive] bad message', err); return; }
      window.f0ckDebug('[F0ckLive] Received message:', data.type);
      if (data.type === 'banned' && onBannedPage()) {
        bannedHere = true;
        clearTimeout(retryTimer);
        sock.onclose = null;
        sock.close();
        if (ws === sock) ws = null;
        return;
      }
      messageHandlers.forEach((fn) => { try { fn(data); } catch (err) { console.error('[F0ckLive] handler', err); } });
    };
    // onerror is always followed by onclose, so reconnecting is handled there only
    sock.onclose = (ev) => {
      if (ws !== sock) return; // replaced by a newer socket
      // Expected (server restart, proxy, network change) and handled by reconnecting below
      window.f0ckDebug('[F0ckLive] Socket closed', ev.code, ev.reason);
      ws = null;
      // Tab hidden: don't retry now, ensure() reconnects when it is visible again
      if (document.hidden) {
        window.f0ckDebug('[F0ckLive] Tab hidden, deferring socket retry until visible.');
        return;
      }
      // Exponential backoff, capped at 30s; past maxRetries keep trying every 30s
      const delay = Math.min(Math.pow(2, retryCount) * 1000, 30000);
      if (retryCount < maxRetries) {
        window.f0ckDebug(`[F0ckLive] Reconnecting socket in ${delay}ms... (attempt ${retryCount + 1}/${maxRetries})`);
        retryTimer = setTimeout(connect, delay);
        retryCount++;
      } else {
        console.warn('[F0ckLive] Max socket retries reached, retrying every 30s.');
        retryCount = 0;
        retryTimer = setTimeout(connect, 30000);
      }
    };
  };

  const isOpen = () => !!ws && ws.readyState < WebSocket.CLOSING;

  // Leaving the page: close cleanly (code 1000) instead of letting the browser drop the socket
  // (1006), and let the page into the back/forward cache, which an open socket keeps it out of.
  let closedForPagehide = false;
  window.addEventListener('pagehide', () => {
    clearTimeout(retryTimer);
    if (!ws) return;
    closedForPagehide = true;
    ws.onclose = null;
    try { ws.close(1000); } catch (e) {}
    ws = null;
  });
  // Back from the back/forward cache: open it again
  window.addEventListener('pageshow', (e) => {
    if (e.persisted && closedForPagehide) {
      closedForPagehide = false;
      retryCount = 0;
      connect();
    }
  });

  // Reconnect if the socket died (e.g. while the tab was hidden)
  const ensure = () => {
    if (!isOpen()) {
      retryCount = 0;
      connect();
    }
  };

  // Tell the server this tab is the active one (online status, where to deliver) and revive the socket
  const ping = () => {
    if (document.hidden) return;
    fetch(`/api/notifications/active?tabId=${tabId}`).catch(() => {});
    ensure();
  };

  // For frontends without f0ckm.js: connect and keep the tab marked active
  const start = () => {
    if (started) return;
    started = true;
    connect();
    document.addEventListener('visibilitychange', () => { if (!document.hidden) ping(); });
    window.addEventListener('focus', ping);
  };

  return {
    get tabId() { return tabId; },
    get ws() { return ws; },
    onMessage(fn) { messageHandlers.push(fn); },
    onOpen(fn) { openHandlers.push(fn); },
    connect, ensure, ping, isOpen, start,
  };
})();

// ── Text of a flash message ───────────────────────────────────────────────────────────────
// Always text, never HTML: tag names, file names and server messages end up in it. `link`
// ({ href, text }, an address on this site) is added after it.
// "How to fix it: /encoding" in a server's message (plain text): the path becomes a link, in a new
// tab so that a half filled in upload form stays.
window.f0ckLinkHelp = (el) => {
  const text = el.textContent;
  const at = text.search(/\/encoding\b/);
  if (at < 0) return;
  const a = document.createElement('a');
  a.className = 'f0ck-flash-link';
  a.href = '/encoding';
  a.target = '_blank';
  a.textContent = '/encoding';
  el.replaceChildren(text.slice(0, at), a, text.slice(at + '/encoding'.length));
};

window.f0ckFlashText = (el, message, link) => {
  el.textContent = String(message ?? '');
  window.f0ckLinkHelp(el);
  if (!link || !/^\/(?![\/\\])/.test(link.href || '')) return;
  const a = document.createElement('a');
  a.className = 'f0ck-flash-link';
  a.href = link.href;
  a.textContent = link.text || link.href;
  if (el.textContent) el.append(' (', a, ')');
  else el.append(a);
};

// ── Fallbacks for frontends without f0ckm.js ──────────────────────────────────────────────
(() => {
  const fe = () => window.f0ckFrontend || {};
  const def = (name, fn) => { if (typeof window[name] === 'undefined') window[name] = fn; };

  // A plain toast when the frontend has no flash hook (styled in /s/css/f0ck-shell.css)
  const toast = (message, type, link) => {
    let box = document.getElementById('f0ck-core-flash');
    if (!box) {
      box = document.createElement('div');
      box.id = 'f0ck-core-flash';
      document.body.appendChild(box);
    }
    const el = document.createElement('div');
    el.className = `f0ck-core-toast f0ck-core-toast-${type || 'info'}`;
    window.f0ckFlashText(el, message, link);
    box.appendChild(el);
    setTimeout(() => el.remove(), 4000);
  };
  const flash = (message, type, link) => {
    if (typeof fe().flash === 'function') fe().flash(message, type || 'info', link);
    else toast(message, type, link);
  };

  def('showFlash', (message, type = 'success', link) => flash(message, type, link));
  def('flashMessage', (message, _duration, type = 'info', link) => flash(message, type, link));
  // No AJAX navigation outside the default frontend: a normal page load
  def('loadPageAjax', (url) => { location.assign(url || location.href); return Promise.resolve(); });
  def('updateMotdUI', (text) => { if (typeof fe().motd === 'function') fe().motd(text); });
})();

// ── Exclude-tag buttons (alternative frontends) ───────────────────────────────────────────
// Next to each tag of an item: a plain form, so it also works without JavaScript (nojs.rs sends
// the visitor back). It posts the wanted state: `remove=1` when the tag is excluded already.
//   <span data-tag="…" class="… [f0ck-tag-excluded]">
//     <a>tag</a>
//     <form method="post" action="/api/v2/settings/excluded_tags" data-tag-id="…"
//           class="f0ck-exclude-form [is-excluded]">
//       csrf_token, back, tag_id, [remove=1]
//       <button type="submit" class="f0ck-exclude-btn"><… class="f0ck-excl-off"><… class="f0ck-excl-on"></button>
//     </form>
//   </span>
// With JavaScript the post goes through fetch and every such form on the page gets the new state.
// The frontend's CSS shows .f0ck-excl-off or .f0ck-excl-on (.is-excluded). Tag lists rebuilt by a
// frontend's script get the button from f0ckAddExcludeButton(span, tag, { off, on }).
(() => {
  const RATINGS = ['sfw', 'nsfw', 'nsfl'];
  const i18n = () => window.f0ckI18n || {};
  const title = (on) => (on
    ? (i18n().unexclude_tag || 'Excluded (click to unexclude)')
    : (i18n().exclude_tag || 'Exclude tag'));

  const setState = (form, on) => {
    form.classList.toggle('is-excluded', on);
    let rm = form.querySelector('input[name="remove"]');
    if (on && !rm) {
      rm = document.createElement('input');
      rm.type = 'hidden';
      rm.name = 'remove';
      rm.value = '1';
      form.appendChild(rm);
    } else if (!on && rm) {
      rm.remove();
    }
    const btn = form.querySelector('.f0ck-exclude-btn');
    if (btn) {
      btn.title = title(on);
      btn.setAttribute('aria-pressed', on ? 'true' : 'false');
    }
    form.closest('[data-tag]')?.classList.toggle('f0ck-tag-excluded', on);
  };

  const excludedIds = () => new Set((window.f0ckSession?.excluded_tags || []).map(Number));

  // tags: the excluded tags as the API returns them ([{id, tag, normalized}]). Other lists of them
  // (w0bm's filter dialog) listen for the `f0ck:excludedTags` event (detail: the tags).
  window.f0ckSyncExcluded = (tags) => {
    const ids = new Set((tags || []).map((t) => Number(t.id)));
    if (window.f0ckSession) window.f0ckSession.excluded_tags = [...ids];
    document.querySelectorAll('form.f0ck-exclude-form').forEach((f) => setState(f, ids.has(Number(f.dataset.tagId))));
    document.dispatchEvent(new CustomEvent('f0ck:excludedTags', { detail: tags || [] }));
  };

  // Appends the button to a tag badge the frontend built (tag: as /api/v2/tags returns it).
  // icons: HTML of the "exclude" and "excluded" symbols in the frontend's style.
  window.f0ckAddExcludeButton = (span, tag, icons) => {
    const norm = String(tag.normalized ?? tag.tag ?? '').toLowerCase();
    if (!span || !tag || !tag.id || !tag.can_exclude || RATINGS.includes(norm) || !window.f0ckSession?.logged_in) return null;
    const form = document.createElement('form');
    form.method = 'post';
    form.action = '/api/v2/settings/excluded_tags';
    form.className = 'f0ck-exclude-form';
    form.dataset.tagId = String(tag.id);
    const hidden = (name, value) => {
      const i = document.createElement('input');
      i.type = 'hidden';
      i.name = name;
      i.value = value;
      form.appendChild(i);
    };
    hidden('csrf_token', window.getCsrfToken());
    hidden('back', location.pathname + location.search);
    hidden('tag_id', String(tag.id));
    const btn = document.createElement('button');
    btn.type = 'submit';
    btn.className = 'f0ck-exclude-btn';
    btn.innerHTML = `<span class="f0ck-excl-off">${icons?.off || '&#8856;'}</span><span class="f0ck-excl-on">${icons?.on || '&#10003;'}</span>`;
    form.appendChild(btn);
    span.append(' ', form);
    setState(form, excludedIds().has(Number(tag.id)));
    return form;
  };

  document.addEventListener('submit', async (e) => {
    const form = e.target;
    if (!(form instanceof HTMLFormElement) || !form.classList.contains('f0ck-exclude-form')) return;
    e.preventDefault();
    if (form.dataset.busy) return;
    form.dataset.busy = '1';
    const remove = form.classList.contains('is-excluded');
    const name = form.closest('[data-tag]')?.dataset.tag || '';
    const csrf = window.getCsrfToken();
    const headers = { 'X-CSRF-Token': csrf, 'X-Requested-With': 'XMLHttpRequest' };
    try {
      // removing goes through the DELETE endpoint (`remove=1` is for the plain form)
      const res = remove
        ? await fetch(`${form.getAttribute('action')}/${encodeURIComponent(form.dataset.tagId)}`, { method: 'DELETE', headers })
        : await fetch(form.getAttribute('action'), {
          method: 'POST',
          headers: { ...headers, 'Content-Type': 'application/json' },
          body: JSON.stringify({ tag_id: Number(form.dataset.tagId), csrf_token: csrf }),
        });
      const data = await res.json().catch(() => ({}));
      if (!data.success) {
        window.flashMessage(data.msg || 'Failed to update excluded tags', 3000, 'error');
        return;
      }
      window.f0ckSyncExcluded(data.tags);
      const tpl = remove
        ? (i18n().tag_unexcluded_msg || 'Tag "{tag}" removed from excluded tags')
        : (i18n().tag_excluded_msg || 'Tag "{tag}" added to excluded tags');
      window.flashMessage(tpl.replace('{tag}', name), 2500, 'info');
    } catch (err) {
      console.error(err);
      window.flashMessage('Failed to update excluded tags', 3000, 'error');
    } finally {
      delete form.dataset.busy;
    }
  });
})();

// ── Comment polls ─────────────────────────────────────────────────────────────────────────
// One renderer and one set of handlers for every frontend (f0ckm's comments.js and
// user_comments.js, w0bm, f0ckv2, and the server-rendered polls of f0ckgle / f0ckyou):
//   f0ckPoll.render(poll, back) HTML of a poll (the object from server/src/social/polls.rs);
//                               the same markup as views/snippets/comment-poll.html, keep them equal
//   f0ckPoll.replace(poll)      redraws every copy of that poll on the page
//   f0ckPoll.remove(pollId)     takes it off the page
//   f0ckPoll.refresh(pollId)    fetches it again (GET /api/polls/:id) and redraws it
// "+N" after an option's newest voters opens a dialog with all of them (GET /api/polls/:id/voters).
// Votes and deletions are plain forms (they work without JavaScript); here they go through fetch
// and the poll is redrawn in place. Live events (comments channel, type poll / poll_deleted) redraw
// the polls other people changed. Each change fires `f0ck:poll` on document (detail: { poll_id,
// comment_id, poll }; poll null when deleted), so renderers that keep comment data can update it.
window.f0ckPoll = (() => {
  const esc = (v) => String(v ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const tr = (key, fallback) => (window.f0ckI18n || {})[key] || fallback;
  const avatar = (v) => (v.avatar_file ? `/a/${v.avatar_file}` : v.avatar ? v.avatar_thumb : '/a/default.png');
  const widgets = (id) => document.querySelectorAll(`.comment-poll[data-poll-id="${CSS.escape(String(id))}"]`);
  const announce = (pollId, commentId, poll) => {
    document.dispatchEvent(new CustomEvent('f0ck:poll', { detail: { poll_id: Number(pollId), comment_id: Number(commentId), poll } }));
  };

  const render = (p, back) => {
    if (!p) return '';
    const page = String(back || (location.pathname + location.search)).split('#')[0];
    const hidden = `<input type="hidden" name="csrf_token" value="${esc(window.getCsrfToken())}"><input type="hidden" name="back" value="${esc(`${page}#c${p.comment_id}`)}">`;
    const total = Number(p.total_votes) || 0;
    const options = (p.options || []).map((o) => {
      const mine = p.user_vote_option_id != null && Number(p.user_vote_option_id) === Number(o.id);
      const inner = `<progress class="poll-option-bar" max="100" value="${Number(o.pct) || 0}">${Number(o.pct) || 0}%</progress><span class="poll-option-text">${esc(o.text)}</span><span class="poll-option-pct" title="${Number(o.vote_count) || 0}">${Number(o.pct) || 0}%</span>${mine ? `<span class="poll-vote-check" title="${esc(tr('poll_voted', 'You voted'))}">✓</span>` : ''}`;
      // your own option takes the vote back, unless the site doesn't allow that (can_unvote)
      const clickable = p.can_vote && (!mine || p.can_unvote);
      const btn = clickable
        ? `<button type="submit" class="poll-option-btn"${mine ? ` name="remove" value="1" title="${esc(tr('poll_unvote', 'Take back your vote'))}"` : ` name="option_id" value="${Number(o.id)}"`}>${inner}</button>`
        : `<span class="poll-option-btn">${inner}</span>`;
      const voters = Array.isArray(o.voters) && o.voters.length
        ? `<div class="poll-option-voters">${o.voters.map((v) => `<a href="/user/${encodeURIComponent(String(v.username || '').toLowerCase())}" title="${esc(v.username)}"><img class="poll-voter-avatar" src="${esc(avatar(v))}" alt="${esc(v.username)}" loading="lazy"></a>`).join('')}${Number(o.vote_count) > o.voters.length ? `<a class="poll-voters-more" href="#poll-voters-${Number(o.id)}" data-option-id="${Number(o.id)}" title="${esc(tr('poll_voters_all', 'All voters'))}">+${Number(o.vote_count) - o.voters.length}</a>` : ''}</div>`
        : '';
      return `<li class="poll-option${mine ? ' poll-option-voted' : ''}">${btn}${voters}</li>`;
    }).join('');
    const list = `<ul class="poll-options">${options}</ul>`;
    const body = p.can_vote
      ? `<form class="poll-form" method="post" action="/api/polls/${Number(p.id)}/vote">${hidden}${list}</form>`
      : `<div class="poll-form">${list}</div>`;
    const badge = p.is_anonymous
      ? `<span class="poll-badge poll-anon-badge">${esc(tr('poll_anonymous', 'Anonymous'))}</span>`
      : `<span class="poll-badge poll-public-badge">${esc(tr('poll_public', 'Public votes'))}</span>`;
    const closed = p.is_closed ? `<span class="poll-badge poll-expired-badge">${esc(tr('poll_expired', 'Poll closed'))}</span>` : '';
    const del = p.can_delete
      ? `<form class="poll-delete-form" method="post" action="/api/polls/${Number(p.id)}/delete">${hidden}<button type="submit" class="poll-delete-btn" title="${esc(tr('poll_delete', 'Delete poll'))}"><span class="poll-delete-label">${esc(tr('poll_delete', 'Delete poll'))}</span></button></form>`
      : '';
    const word = total === 1 ? tr('poll_vote_single', 'vote') : tr('poll_votes', 'votes');
    const cls = `comment-poll${p.is_closed ? ' is-closed' : ''}${p.user_vote_option_id ? ' has-voted' : ''}`;
    return `<div class="${cls}" id="poll-${Number(p.id)}" data-poll-id="${Number(p.id)}" data-comment-id="${Number(p.comment_id)}"><div class="poll-question">${esc(p.question)}</div>${body}<div class="poll-footer"><span class="poll-total">${total} ${esc(word)}</span>${badge}${closed}${del}</div></div>`;
  };

  const replace = (poll) => {
    if (!poll) return;
    widgets(poll.id).forEach((el) => {
      const back = el.querySelector('input[name="back"]')?.value;
      el.outerHTML = render(poll, back);
    });
    announce(poll.id, poll.comment_id, poll);
  };

  const remove = (pollId, commentId) => {
    let cid = commentId;
    widgets(pollId).forEach((el) => {
      cid = cid || el.dataset.commentId;
      el.remove();
    });
    announce(pollId, cid, null);
  };

  // several live events for one poll (a burst of votes) end in one fetch
  const timers = new Map();
  const refresh = (pollId, delay = 250) => {
    clearTimeout(timers.get(pollId));
    return new Promise((resolve) => {
      timers.set(pollId, setTimeout(async () => {
        timers.delete(pollId);
        try {
          const res = await fetch(`/api/polls/${encodeURIComponent(pollId)}`, { headers: { Accept: 'application/json' } });
          const data = await res.json().catch(() => ({}));
          if (data.success && data.poll) replace(data.poll);
          else if (res.status === 404) remove(pollId);
          resolve(data.poll || null);
        } catch (err) {
          resolve(null);
        }
      }, delay));
    });
  };

  // "+N" under an option: a dialog with everyone who picked it (newest first). Without JavaScript
  // the link opens the page's own copy by :target (server-rendered pages only).
  let dialog = null;
  let opener = null;
  const closeVoters = () => {
    if (!dialog || dialog.hidden) return;
    dialog.hidden = true;
    opener?.focus();
  };
  const openVoters = async (link) => {
    const widget = link.closest('.comment-poll');
    if (!widget) return;
    if (!dialog) {
      dialog = document.createElement('div');
      dialog.id = 'f0ck-poll-voters';
      dialog.className = 'poll-voters-modal';
      dialog.hidden = true;
      dialog.setAttribute('role', 'dialog');
      dialog.setAttribute('aria-modal', 'true');
      dialog.innerHTML = `<div class="poll-voters-backdrop"></div><div class="poll-voters-box"><div class="poll-voters-head"><span class="poll-voters-title"></span><span class="poll-voters-count"></span><button type="button" class="poll-voters-close">${esc(tr('poll_close', 'Close'))}</button></div><ul class="poll-voters-list"></ul></div>`;
      document.body.appendChild(dialog);
      dialog.addEventListener('click', (e) => {
        if (e.target.closest('.poll-voters-backdrop, .poll-voters-close')) closeVoters();
      });
      document.addEventListener('keydown', (e) => { if (e.key === 'Escape') closeVoters(); });
    }
    opener = link;
    const list = dialog.querySelector('.poll-voters-list');
    dialog.querySelector('.poll-voters-title').textContent = link.closest('.poll-option')?.querySelector('.poll-option-text')?.textContent || '';
    dialog.querySelector('.poll-voters-count').textContent = '';
    list.innerHTML = '';
    dialog.classList.add('is-loading');
    dialog.hidden = false;
    dialog.querySelector('.poll-voters-close').focus();
    try {
      const res = await fetch(`/api/polls/${encodeURIComponent(widget.dataset.pollId)}/voters?option=${encodeURIComponent(link.dataset.optionId)}`, { headers: { Accept: 'application/json' } });
      const data = await res.json().catch(() => ({}));
      if (!data.success) {
        window.flashMessage(data.message || 'Could not load the voters', 3000, 'error');
        closeVoters();
        return;
      }
      const n = Number(data.option?.vote_count) || 0;
      dialog.querySelector('.poll-voters-title').textContent = data.option?.text || '';
      dialog.querySelector('.poll-voters-count').textContent = `${n} ${n === 1 ? tr('poll_vote_single', 'vote') : tr('poll_votes', 'votes')}`;
      list.innerHTML = (data.voters || []).map((v) => `<li><a class="poll-voters-user" href="/user/${encodeURIComponent(String(v.username || '').toLowerCase())}"><img class="poll-voter-avatar" src="${esc(avatar(v))}" alt="" loading="lazy"><span class="poll-voters-name">${esc(v.display_name || v.username)}</span></a></li>`).join('');
    } catch (err) {
      window.flashMessage('Network error', 3000, 'error');
      closeVoters();
    } finally {
      dialog.classList.remove('is-loading');
    }
  };
  document.addEventListener('click', (e) => {
    const more = e.target.closest?.('.comment-poll .poll-voters-more');
    if (more) {
      e.preventDefault();
      e.stopImmediatePropagation();
      openVoters(more);
      return;
    }
    // a voter picked in the dialog: the dialog closes (the frontend may open the profile in place)
    if (dialog && !dialog.hidden && e.target.closest?.('#f0ck-poll-voters .poll-voters-user')) closeVoters();
  }, true);

  document.addEventListener('submit', async (e) => {
    const form = e.target;
    if (!(form instanceof HTMLFormElement)) return;
    const isVote = form.classList.contains('poll-form');
    const isDelete = form.classList.contains('poll-delete-form');
    if (!isVote && !isDelete) return;
    e.preventDefault();
    e.stopImmediatePropagation();
    const widget = form.closest('.comment-poll');
    const pollId = widget?.dataset.pollId;
    if (!widget || !pollId || widget.classList.contains('is-busy')) return;
    // Deleting asks first, on the button itself (no confirm(): browsers may block dialogs): the
    // first click arms it for a few seconds and shows the question, the second deletes.
    if (isDelete) {
      const btn = form.querySelector('.poll-delete-btn');
      const label = btn?.querySelector('.poll-delete-label');
      if (btn && !btn.classList.contains('is-armed')) {
        btn.classList.add('is-armed');
        if (label) label.textContent = tr('poll_delete_confirm', 'Delete this poll?');
        setTimeout(() => {
          btn.classList.remove('is-armed');
          if (label) label.textContent = tr('poll_delete', 'Delete poll');
        }, 4000);
        return;
      }
    }
    // FormData leaves out the clicked button, which carries the choice (option_id / remove)
    const body = new URLSearchParams(new FormData(form));
    if (e.submitter && e.submitter.name) body.set(e.submitter.name, e.submitter.value);
    widget.classList.add('is-busy');
    try {
      const res = await fetch(form.getAttribute('action'), {
        method: 'POST',
        headers: { 'X-CSRF-Token': window.getCsrfToken(), 'X-Requested-With': 'XMLHttpRequest', Accept: 'application/json' },
        body,
      });
      const data = await res.json().catch(() => ({}));
      if (!data.success) {
        window.flashMessage(data.message || (isDelete ? 'Could not delete the poll' : 'Vote failed'), 3000, 'error');
        // show what the poll looks like now (closed, deleted, ...)
        refresh(pollId, 0);
        return;
      }
      if (isDelete) {
        remove(pollId, widget.dataset.commentId);
        // the comment was only the poll and went with it: show that now, without waiting for the
        // live `delete` event (which may also come; both handlers take it twice)
        if (data.comment_deleted) {
          const gone = { type: 'delete', item_id: data.item_id, comment_id: String(data.comment_id) };
          // f0ckm: its comments.js; the other frontends: the shared comment part (comments-shared.js)
          if (typeof window.commentSystem?.handleLiveDeletion === 'function') window.commentSystem.handleLiveDeletion(gone);
          else window.f0ckComments?.live(gone);
          if (typeof window.f0ckFrontend?.comments === 'function') window.f0ckFrontend.comments(gone);
        }
      } else {
        replace(data.poll);
      }
    } catch (err) {
      window.flashMessage('Network error', 3000, 'error');
    } finally {
      widgets(pollId).forEach((el) => el.classList.remove('is-busy'));
    }
  }, true);

  window.F0ckLive.onMessage((d) => {
    if (d.type !== 'comments' || !d.data || !d.data.poll_id) return;
    const id = d.data.poll_id;
    if (d.data.type === 'poll_deleted') remove(id, d.data.comment_id);
    else if (d.data.type === 'poll' && widgets(id).length) refresh(id);
  });

  return { render, replace, remove, refresh };
})();

// ── Maintenance mode ──────────────────────────────────────────────────────────────────────
// Switched on in the admin panel (live event maintenance): everyone but admins reloads and gets
// the maintenance page right away instead of on the next click.
window.F0ckLive.onMessage((d) => {
  if (d.type === 'maintenance' && d.data && d.data.enabled && !(window.f0ckSession && window.f0ckSession.is_admin)) location.reload();
});

// ── Thumbnails ────────────────────────────────────────────────────────────────────────────
// A thumbnail's file name can't be told from the item's number (server/src/thumbs.rs): the server sends
// it as `thumb` (an account's avatar that is an item: `avatar_thumb`).
//   f0ckThumb(item)      its `thumb`; for a number (or an object with only an id) the one on the open
//                        page, else the address that looks it up, which only knows what the visitor may open
//   f0ckBlurThumb(url)   the blurred version of a thumbnail address
//   f0ckBustThumb(url)   remember that this thumbnail changed: f0ckm.js then loads it past the cache
window.f0ckThumb = (item) => {
  if (item && typeof item === 'object') {
    if (item.thumb) return item.thumb;
    item = item.item_id || item.id;
  }
  if (!/^\d+$/.test(String(item ?? ''))) return null;
  const here = document.querySelector(`.item-layout-container[data-item-id="${item}"][data-thumb]`)?.dataset.thumb
    || document.querySelector(`a.thumb[data-item-id="${item}"][data-bg]`)?.dataset.bg;
  const name = /^\/t\/([0-9a-f]{32})(?:_blur)?\.webp/.exec(here || '');
  return name ? `/t/${name[1]}.webp` : `/api/v2/thumb/${item}`;
};
window.f0ckBlurThumb = (url) => {
  if (!url) return url;
  return url.startsWith('/api/v2/thumb/') ? `${url.split('?')[0]}?blur=1` : url.replace(/(?:_blur)?\.webp/, '_blur.webp');
};
window.f0ckBustThumb = (url, time = Date.now()) => {
  const name = /\/t\/([0-9a-f]{32})/.exec(url || '');
  if (!name) return;
  try {
    const busted = JSON.parse(localStorage.getItem('bustedThumbs') || '{}');
    delete busted[name[1]];
    busted[name[1]] = time;
    const keys = Object.keys(busted);
    if (keys.length > 50) delete busted[keys[0]];
    localStorage.setItem('bustedThumbs', JSON.stringify(busted));
  } catch (_) {}
};

// ── Reverb between videos ─────────────────────────────────────────────────────────────────
// Whenever a video or song stops (paused, ended, next, prev, random) its sound melts into a soft
// reverb, and what plays next, or goes on, fades in, for whoever switches it on (Settings, localStorage
// videoEcho). Everything that plays feeds a reverb of its own the whole time, which nobody
// hears until the sound stops: whenever that is, the reverb is full of what was playing. It comes in
// at a set part of what was heard right before, so a pause never sounds louder than the video. An element's sound can be taken over only once and stays with Web Audio then, so only
// where that is sure to be heard: files of this site, audio allowed to play. Not in Safari (iOS stops
// such sound in the background), f0ckgle and chan (a new page per item).
window.f0ckEcho = (() => {
  // Set by the admin (websrv.video_echo.*, snippets/f0ck-core-script.html), tried out live in f0ckm's
  // tuner. level: how loud the reverb comes in, % of the most that doesn't get louder than the video; length: ms until it is practically
  // gone; next: ms the next one takes to fade in; tone: Hz above which the reverb is muffled
  const DEFAULTS = { level: 60, length: 2500, next: 600, tone: 20000 };
  const saved = { ...DEFAULTS };
  try { Object.assign(saved, JSON.parse(document.currentScript?.dataset.echo || '{}')); } catch { /* the defaults */ }
  const tune = { ...saved };
  const RESUME = 0.25; // s, of one that goes on
  const MOST = 0.55; // of the video's loudness: the reverb rises and falls, its peaks stay below the video
  const PLAYER = ':is(.media-object, .w0bm-media, .fy-player)';
  const Ctx = window.AudioContext;
  const able = !!Ctx && !/^Apple/.test(navigator.vendor || '');
  const wanted = () => { try { return localStorage.getItem('videoEcho') === 'true'; } catch { return false; } };
  const rooms = new Map(); // AudioContext -> { buffer, voices }
  const sources = new WeakMap(); // <video> -> the gain its sound goes through
  let ctx = null;
  let left = -Infinity; // when something stopped (performance.now())

  // A gain on its way to another one. Where it is just now is reckoned here: browsers don't agree on
  // what .value says during a ramp, nor on where a cancelled one leaves it.
  const ways = new WeakMap(); // GainNode -> { from, to, at, s }
  const glide = (node, to, s, from) => {
    const now = node.context.currentTime;
    const w = ways.get(node);
    const here = from ?? (w ? w.from + (w.to - w.from) * Math.min(1, Math.max(0, (now - w.at) / w.s)) : node.gain.value);
    ways.set(node, { from: here, to, at: now, s });
    node.gain.cancelScheduledValues(0);
    node.gain.setValueAtTime(here, now);
    node.gain.linearRampToValueAtTime(to, now + s);
  };

  // Noise that swells softly and fades, getting darker: no single echoes to be heard
  const room = (c) => {
    const rate = c.sampleRate;
    const n = Math.floor((rate * tune.length * 1.3) / 1000);
    const buf = c.createBuffer(2, n, rate);
    const fades = 4600 / tune.length; // 1/s: a hundredth is left after `length`
    for (let ch = 0; ch < 2; ch++) {
      const d = buf.getChannelData(ch);
      let low = 0;
      let open = 0;
      let loud = 0;
      for (let i = 0; i < n; i++) {
        if (i % 64 === 0) {
          const t = i / rate;
          open = 0.05 + 0.25 * Math.exp(-t * fades);
          loud = Math.min(1, t / 0.04) * Math.exp(-t * fades) * (1 - i / n);
        }
        low += (Math.random() * 2 - 1 - low) * open;
        d[i] = low * loud;
      }
    }
    return buf;
  };
  const roomOf = (c) => {
    let r = rooms.get(c);
    if (!r) rooms.set(c, r = { buffer: room(c), voices: [] });
    return r;
  };
  const meter = (c) => { const m = c.createAnalyser(); m.fftSize = 8192; return m; };
  const heard = new Float32Array(8192);
  const power = (m) => {
    m.getFloatTimeDomainData(heard);
    let sum = 0;
    for (let i = 0; i < heard.length; i++) sum += heard[i] * heard[i];
    return sum / heard.length;
  };
  // How loud it was right before it stopped: 50 ms, without the end of it, which browsers fade out
  const before = (m) => {
    m.getFloatTimeDomainData(heard);
    const n = Math.round(m.context.sampleRate / 100);
    const parts = []; // 10 ms each, the last one first
    for (let end = heard.length; end >= n; end -= n) {
      let sum = 0;
      for (let i = end - n; i < end; i++) sum += heard[i] * heard[i];
      parts.push(sum / n);
    }
    const middle = [...parts].sort((a, b) => a - b)[parts.length >> 1];
    const last = parts.findIndex((p) => p > middle / 4) + 1;
    const near = parts.slice(last, last + 5);
    return near.reduce((a, b) => a + b, 0) / (near.length || 1);
  };
  // One reverb: input → (meter) → reverb → tone → (meter) → wet, which is shut while its video plays.
  // Kept for the next video once it has rung out.
  const idle = (v) => v.free < performance.now() && !v.from.isConnected;
  const take = (c, src, from) => {
    const { buffer, voices } = roomOf(c);
    let v = voices.find(idle);
    if (v) v.drop();
    else {
      v = { input: c.createGain(), before: meter(c), reverb: c.createConvolver(), dull: c.createBiquadFilter(), after: meter(c), wet: c.createGain() };
      v.reverb.buffer = buffer;
      v.dull.frequency.value = tune.tone; // (a lowpass)
      v.dull.Q.value = 0;
      v.wet.gain.value = 0;
      v.input.connect(v.before).connect(v.reverb).connect(v.dull).connect(v.after).connect(v.wet).connect(c.destination);
      voices.push(v);
    }
    src.connect(v.input);
    // from: the element it listens to; free: when it has rung out (Infinity: it plays)
    return Object.assign(v, { from, free: Infinity, drop: () => src.disconnect(v.input) });
  };
  const begin = (v) => {
    v.free = Infinity;
    glide(v.wet, 0, RESUME);
  };
  const end = (v, c, always) => {
    left = performance.now();
    v.free = left + tune.length * 1.3 + 500;
    // a visualizer's context goes with its song (f0ckv2)
    if (c !== ctx) setTimeout(() => { const r = rooms.get(c); if (r?.voices.every(idle)) { r.voices.forEach((x) => x.wet.disconnect()); rooms.delete(c); } }, tune.length * 1.3 + 1000);
    if (!always && !wanted()) return;
    const now = power(v.after) * 2; // (the meter adds up two sides that differ)
    // (silence isn't blown up)
    glide(v.wet, now > 0 ? Math.min(4, (tune.level / 100) * MOST * Math.sqrt(before(v.before) / now)) : 0, 0.01);
  };
  // From when an element starts to when it stops, heard at the element itself: whoever stops it, and
  // however, and also when it has left the page by then.
  const follow = (m, c, src) => {
    let v = null;
    let on = false;
    const start = () => {
      on = true;
      // (its reverb may have gone to another one since)
      if (!v || v.from !== m || !rooms.get(c)?.voices.includes(v)) v = take(c, src, m);
      begin(v);
    };
    const stop = () => {
      if (on) end(v, c);
      on = false;
    };
    ['pause', 'ended', 'emptied'].forEach((t) => m.addEventListener(t, stop));
    m.addEventListener('play', () => {
      start();
      const dry = sources.get(m);
      if (dry && wanted()) glide(dry, 1, m.currentTime > 0 ? RESUME : tune.next / 1000, 0);
    });
    if (!m.paused) start();
  };
  const own = (v) => { try { return new URL(v.currentSrc || v.src).origin === location.origin; } catch { return false; } };
  const running = async () => {
    ctx ||= new Ctx({ latencyHint: 'playback' });
    if (ctx.state !== 'running') await Promise.race([ctx.resume(), new Promise((r) => { setTimeout(r, 1000); })]);
    return ctx.state === 'running';
  };
  const tap = async (v) => {
    if (!able || !v.matches(`${PLAYER} video`)) return;
    if (sources.has(v)) { if (ctx.state !== 'running') ctx.resume().catch(() => {}); return; }
    // (before the first click or key only a video that may play with sound anyway)
    if (!wanted() || !own(v) || (v.muted && navigator.userActivation?.hasBeenActive === false)) return;
    try {
      // a video taken over by a context that doesn't run is silent
      if (!await running() || sources.has(v) || !own(v) || !v.isConnected) return;
      const src = ctx.createMediaElementSource(v);
      const dry = ctx.createGain();
      sources.set(v, dry);
      if (performance.now() - left < 5000) glide(dry, 1, tune.next / 1000, 0);
      src.connect(dry).connect(ctx.destination);
      follow(v, ctx, src);
    } catch { /* taken by something else: plays on without it */ }
  };
  // (volumechange: players start muted and turn the sound on once it plays)
  ['play', 'volumechange'].forEach((t) => document.addEventListener(t, (e) => {
    if (e.target instanceof HTMLVideoElement && !e.target.paused) tap(e.target);
  }, true));
  // A song's source node: the visualizers have taken it over already (kept at the element)
  const feed = (c, src) => {
    if (!able || !wanted()) return;
    try { follow(src.mediaElement, c, src); } catch { /* another context's */ }
  };
  // what plays already: now, or with a click or key (the first one allows sound)
  const playing = () => document.querySelectorAll(`${PLAYER} video`).forEach((v) => { if (!v.paused && !sources.has(v)) tap(v); });
  document.querySelectorAll('audio').forEach((a) => { if (a._mediaElementSource) feed(a._mediaElementSource.context, a._mediaElementSource); });
  playing();
  ['pointerdown', 'pointerup', 'keydown'].forEach((t) => window.addEventListener(t, playing, { capture: true, passive: true }));

  // Tries other values in this tab (f0ckm's tuner)
  let remake = 0;
  const set = (values) => {
    const was = tune.length;
    Object.keys(DEFAULTS).forEach((k) => { if (Number.isFinite(+values[k])) tune[k] = +values[k]; });
    const each = (f) => rooms.forEach((r, c) => { if (c.state !== 'closed') f(r, c); });
    each((r, c) => r.voices.forEach((v) => v.dull.frequency.setTargetAtTime(tune.tone, c.currentTime, 0.02)));
    if (tune.length === was) return;
    // (a slider: once it rests)
    clearTimeout(remake);
    remake = setTimeout(() => each((r, c) => {
      r.buffer = room(c);
      r.voices.forEach((v) => { v.reverb.buffer = r.buffer; });
    }), 120);
  };
  // The same few notes every time, cut off like a paused video: to compare values by ear
  let sampling = false;
  const sample = async () => {
    if (!able || sampling || !await running().catch(() => false)) return;
    sampling = true;
    clearTimeout(remake);
    const r = roomOf(ctx);
    if (Math.abs(r.buffer.duration - (tune.length * 1.3) / 1000) > 0.01) { r.buffer = room(ctx); r.voices.forEach((x) => { x.reverb.buffer = r.buffer; }); }
    const bus = ctx.createGain();
    bus.connect(ctx.destination);
    const v = take(ctx, bus, { isConnected: false });
    begin(v);
    const start = ctx.currentTime + 0.05;
    [220, 277.18, 329.63, 440, 554.37, 659.25].forEach((hz, i) => {
      const o = ctx.createOscillator();
      const g = ctx.createGain();
      const at = start + i * 0.2;
      o.type = 'triangle';
      o.frequency.value = hz;
      g.gain.setValueAtTime(0, at);
      g.gain.linearRampToValueAtTime(0.16, at + 0.01);
      g.gain.exponentialRampToValueAtTime(0.02, at + 1.2);
      o.connect(g).connect(bus);
      o.start(at);
      o.stop(start + 1.6);
    });
    await new Promise((done) => { setTimeout(done, 1500); });
    glide(bus, 0, 0.01, 1);
    end(v, ctx, true);
    sampling = false;
  };
  return { feed, set, sample, tune, saved, defaults: DEFAULTS, able, wanted };
})();

// ── Skipping through items fast ──────────────────────────────────────────────────────────────
// Next / prev pressed again while the next item is still loading doesn't wait for it: that load is
// dropped and the item after it shows at once as its thumbnail, and so on with every press. Only the
// item the visitor stops on is loaded. The items ahead come from /ajax/near (one small request for
// 25 each way). Every frontend's prev / next links work: #prev / #next, .nav-prev / .nav-next (f0ckm)
// or [data-step="prev|next"]; keys click the link. A frontend that swaps pages itself sets
//   window.f0ckSkimHost = {    (at any time, also before this file)
//     busy(),    a prev / next step is loading and can still be dropped
//     cancel(),  drop it, the page stays as it is
//     go(url, dir),  load the item; a promise, done when it is shown
//     cube(),    true: the thumbnails turn in as the sides of a cube (f0ckm's "Cube between posts")
//     frame(),   the item's window around the player, which turns along with the cube; null: only the
//                player turns. { left, top, width, height (on the screen), up (px the page is scrolled:
//                the next item shows further down), side() (a copy of it without the picture),
//                name(side, item, from, steps) (it shows `item`'s address and title, `steps` further
//                than the item the page is at) }
//     queues,    true: the frontend handles presses itself when the items ahead aren't known
//   }
// and calls f0ckSkim.ready() when an item page is shown. Without a host the links load pages.
window.f0ckSkim = (() => {
  const REST = 220; // ms without a press: the visitor stopped here
  const AHEAD = 15; // fewer known items than this ahead: fetch more
  const SIDE = 25; // items /ajax/near gives each way (NEAR_ONLY in server/src/f0cklib/item.rs)
  const KEEP = 60000; // new uploads and changed filters: the list is asked for again
  const LINK = { next: 'a#next, a.nav-next, a[data-step="next"]', prev: 'a#prev, a.nav-prev, a[data-step="prev"]' };
  const MEDIA = '.media-object, .w0bm-media, .fy-player, .fg-media, .ch-media';

  let list = null; // { items, id (which feed), at, ends: { next, prev } }
  let loading = null; // the running /ajax/near request
  let target = null; // key of the item a plain step is loading
  let pos = null; // key of the item shown as a thumbnail while skipping
  let waiting = 0; // presses that came before the list did: +1 next, -1 prev
  let owed = 0; // presses past the end of the known items, while more are on their way (same signs)
  let timer = null;
  let run = 0;
  let box = null;
  let cube = null; // { el, faces, pics, sides, frame, at, goal, v, ... }: the box is a cube
  let rect = null;
  let leaving = false; // without a host: the browser is loading the next page

  const pageHost = {
    busy: () => leaving,
    cancel: () => { leaving = false; window.stop(); }, // or that page would come up while skipping
    go: (url) => { leaving = true; location.href = url; return new Promise(() => {}); },
  };
  const host = () => window.f0ckSkimHost || pageHost;

  const stepLink = (dir) => [...document.querySelectorAll(LINK[dir])].find((a) => !/^#?$/.test(a.getAttribute('href') || '')) || null;
  const cookie = (n) => (document.cookie.split('; ').find((c) => c.startsWith(`${n}=`)) || '').slice(n.length + 1);
  // /tag/x/<key>?strict=1 → what goes around the key
  const split = (href) => {
    const u = new URL(href, location.href);
    const m = /^(.*\/)([a-zA-Z0-9_-]{11}|\d+)\/?$/.exec(u.pathname);
    return m && u.origin === location.origin && !m[1].endsWith('/p/') && !u.searchParams.get('page') ? { before: m[1], key: m[2], after: u.search } : null;
  };
  const feed = () => {
    const a = stepLink('next') || stepLink('prev');
    return a ? split(a.href) : null;
  };
  const feedId = (f) => [f.before, f.after, cookie('ratings'), cookie('mime'), cookie('mode'), cookie('random_mode'), window.activeMode ?? ''].join(' ');
  const hereKey = () => split(location.href)?.key || null;
  const find = (key) => (list && key ? list.items.findIndex((e) => e.key === key || String(e.id) === key) : -1);

  // The feed an item address names, as /ajax/item takes it. null: one only this browser knows
  const nearUrl = (f, key) => {
    const q = new URLSearchParams();
    const from = new URLSearchParams(f.after);
    const parts = f.before.split('/').filter(Boolean).map((p) => { try { return decodeURIComponent(p); } catch { return p; } });
    if (parts[0] === '4' || parts[0] === 'favs') return null;
    if (parts[0] === 'search') {
      if (!from.get('q')) return null;
      q.set('search', from.get('q'));
      if (from.get('match') === 'all') q.set('match', 'all');
    } else {
      if (parts[0] === 'tag' && parts[1]) q.set('tag', parts[1]);
      else if (parts[0] === 'list' && parts[1]) q.set('hall', parts[1]);
      else if (parts[0] === 'user' && parts[2] === 'list' && parts[3]) { q.set('userHall', parts[3]); q.set('userHallOwner', parts[1]); }
      else if (parts[0] === 'user' && parts[1]) { q.set('user', parts[1]); if (parts[2] === 'favs') q.set('fav', 'true'); }
      let strict = from.get('strict') === '1' || !!window.f0ckSession?.strict_mode;
      try { strict = strict || localStorage.getItem('search_strict') === 'true'; } catch { /* no storage */ }
      if (strict) q.set('strict', '1');
      if (from.get('random') === '1') q.set('random', '1');
    }
    if (window.activeMode !== undefined) q.set('mode', window.activeMode);
    return `/ajax/near/${key}?${q}`;
  };

  // Blurred like the item page's player (f0ckm's settings, by rating)
  const isBlurred = (e) => {
    const setting = { sfw: 'blurSfw', nsfw: 'blurNsfw', nsfl: 'blurNsfl', untagged: 'blurUntagged' }[e.mode];
    try { return !!setting && localStorage.getItem(setting) === 'true' && localStorage.getItem('blurDetail') !== 'false'; } catch { return false; }
  };
  const thumbOf = (e, url = e.thumb) => (url && isBlurred(e) ? window.f0ckBlurThumb(url) : url);
  const warmed = new Map(); // the pictures themselves, so they stay loaded
  const shownIn = new WeakMap(); // .f0ck-skim-pic -> the item in it
  const keep = (url) => {
    if (!url || warmed.has(url)) return;
    const img = new Image();
    img.fetchPriority = 'low';
    img.src = url;
    warmed.set(url, img);
    if (warmed.size > 80) warmed.delete(warmed.keys().next().value);
  };
  // A preview that isn't there yet is made when it is asked for, which can take a second or two. The
  // browser has six connections to a server without HTTP/2: only MAKING of them wait for such ones,
  // the thumbnails and the item itself need the others. Items skipped past are not asked for any more.
  const MAKING = 2;
  let making = 0;
  let toMake = [];
  const makeNext = () => {
    while (making < MAKING && toMake.length) {
      const e = toMake.shift();
      if (!e.preview || e.made) continue;
      making++;
      e.making = true;
      const img = new Image();
      const done = (ok) => {
        making--;
        e.making = false;
        if (ok) e.made = true; else e.preview = null;
        if (ok && box) box.querySelectorAll('.f0ck-skim-pic').forEach((el) => { if (shownIn.get(el) === e) paint(el, e); });
        makeNext();
      };
      img.onload = () => done(true);
      img.onerror = () => done(false);
      img.src = thumbOf(e, e.preview);
    }
  };
  const warm = (from, dir, n) => {
    const missing = [];
    for (let i = 0; i <= n; i++) {
      const e = list?.items[from + (dir === 'prev' ? -i : i)];
      if (!e) continue;
      keep(e.preview && e.made ? thumbOf(e, e.preview) : thumbOf(e));
      if (e.preview && !e.made && !e.making) missing.push(e);
    }
    // while skipping the next ones are passed before theirs could be there: the farther ones first
    toMake = pos === null ? missing : missing.reverse();
    makeNext();
  };

  // Gets the items around `key`, joined to the known ones when they overlap
  const load = (key) => {
    if (loading) return loading;
    const f = feed();
    const url = f && key ? nearUrl(f, key) : null;
    if (!url) return Promise.resolve(false);
    const id = feedId(f);
    loading = fetch(url, { credentials: 'same-origin', headers: { Accept: 'application/json' } })
      .then((r) => (r.ok ? r.json() : null))
      .then((d) => {
        const got = d && d.success && Array.isArray(d.near) ? d.near : [];
        const at = got.findIndex((e) => e.key === key || String(e.id) === key);
        if (at < 0) { if (pos === null) list = null; return false; }
        // fewer than a full side: the feed ends there (a search's sides are cut at its pages)
        const full = f.before === '/search/' ? 1 : SIDE;
        const ends = { prev: at < full, next: got.length - 1 - at < full };
        const mid = list && list.id === id ? list.items.findIndex((e) => e.id === got[at].id) : -1;
        let items = got;
        if (mid >= 0) {
          // what lies further away on the side this answer doesn't reach stays
          const has = new Set(got.map((e) => e.id));
          const before = ends.prev ? [] : list.items.slice(0, mid).filter((e) => !has.has(e.id));
          const after = ends.next ? [] : list.items.slice(mid + 1).filter((e) => !has.has(e.id));
          if (before.length) ends.prev = list.ends.prev;
          if (after.length) ends.next = list.ends.next;
          items = [...before, ...got, ...after];
        }
        list = { items, id, before: f.before, after: f.after, at: Date.now(), ends };
        return true;
      })
      .catch(() => false)
      .finally(() => { loading = null; });
    return loading;
  };

  const hide = () => {
    box?.remove();
    box = null;
    cube = null;
    rect = null;
    document.body.classList.remove('f0ck-skimming', 'f0ck-skimming-window');
  };
  const stop = () => {
    clearTimeout(timer);
    timer = null;
    run++;
    pos = null;
    target = null;
    waiting = 0;
    owed = 0;
    hide();
  };

  // The item being left stops playing as soon as its place shows the thumbnails, and nothing starts
  // behind them until the item stopped on loads (landing)
  const PLAYERS = ':is(.media-object, .item-cube-stage, .w0bm-media, .fy-player, .fg-media, .ch-media)';
  let landing = false;
  const quiet = () => {
    document.querySelectorAll(`${PLAYERS} :is(video, audio, f0ck-flash)`).forEach((m) => { try { m.pause(); } catch { /* not loaded */ } });
    document.querySelectorAll(`${PLAYERS} iframe[src*="youtube"][src*="enablejsapi=1"]`).forEach((f) => {
      f.contentWindow?.postMessage('{"event":"command","func":"pauseVideo","args":""}', '*');
    });
  };
  document.addEventListener('play', (e) => {
    if (box && !landing && e.target instanceof Element && e.target.closest(PLAYERS)) e.target.pause();
  }, true);

  // Where the player is, taken before anything slides out
  const measure = () => {
    const place = (m) => {
      const stage = m.closest('.item-cube-stage');
      if (!stage) return m.getBoundingClientRect();
      // f0ckm's cube is still turning: where the player will be, not where it is on its way in
      const r = stage.getBoundingClientRect();
      let [left, top] = [r.left + stage.clientLeft, r.top + stage.clientTop];
      for (let n = m; n && n !== stage; n = n.offsetParent) { left += n.offsetLeft; top += n.offsetTop; }
      return { left, top, width: m.offsetWidth, height: m.offsetHeight };
    };
    const seen = [...document.querySelectorAll(MEDIA)].filter((m) => !m.closest('.item-cube-ghost')).map(place).filter((r) => r.width > 40 && r.height > 40);
    if (!seen.length) return;
    rect = seen[seen.length - 1];
  };
  // The thumbnail is a square cut from the middle of the picture. With the item's size known it goes
  // exactly where it is in the whole picture as the player will show it, on a blurred stretched copy
  // for the rest: nothing moves or changes its shape when the real file takes over. The item's preview
  // (the whole picture, small) covers both once it is loaded.
  const picture = () => {
    const el = document.createElement('div');
    el.className = 'f0ck-skim-pic';
    ['f0ck-skim-rest', 'f0ck-skim-thumb', 'f0ck-skim-whole'].forEach((c) => {
      const img = document.createElement('img');
      img.alt = '';
      img.decoding = 'sync'; // no empty frame
      img.className = c;
      el.appendChild(img);
    });
    return el;
  };
  const place = (el, e) => {
    let [w, h] = [1, 1];
    let scale = Math.min(rect.width, rect.height);
    const grows = e.image && document.querySelector('.fy-player, .fg-media, .ch-media');
    const now = grows && document.querySelector('#f0ck-image');
    const room = now ? parseFloat(getComputedStyle(now).maxHeight) || 0 : 0;
    const least = room ? parseFloat(getComputedStyle(grows).minHeight) || 0 : 0;
    if (e.w > 0 && e.h > 0) {
      [w, h] = [e.w, e.h];
      scale = Math.min(rect.width / w, (room || rect.height) / h);
      // small pictures stay small, except where .media-object enlarges them (f0ckm, f0ckv2)
      if (e.image && !document.querySelector('.media-object')) scale = Math.min(scale, 1);
    }
    // where the box is as tall as its item it starts at the same place and grows
    if (room) el.style.setProperty('--pic-top', `${Math.max(0, (least - h * scale) / 2)}px`);
    else el.style.removeProperty('--pic-top');
    el.style.setProperty('--pic-w', `${w * scale}px`);
    el.style.setProperty('--pic-h', `${h * scale}px`);
    el.style.setProperty('--pic-thumb', `${Math.min(w, h) * scale}px`);
  };
  const paint = (el, e) => {
    shownIn.set(el, e);
    place(el, e);
    const [rest, thumb, whole] = el.children;
    let late = false; // the thumbnail is shown already: the preview fades in over it
    const square = () => { late = true; if (e.thumb) [rest, thumb].forEach((img) => { img.src = thumbOf(e); }); };
    const there = () => {
      // an item without a stored size has its preview's proportions (640 pixels: made smaller)
      if (!(e.w > 0 && e.h > 0)) {
        const real = Math.max(whole.naturalWidth, whole.naturalHeight) < 640 ? 1 : 100;
        [e.w, e.h] = [whole.naturalWidth * real, whole.naturalHeight * real];
        if (rect) place(el, e);
      }
      el.classList.toggle('is-late', late && !!thumb.naturalWidth);
      el.classList.add('is-whole');
    };
    el.classList.remove('is-whole');
    const src = e.made ? thumbOf(e, e.preview) : null; // (else it comes when it is made, makeNext)
    whole.onload = src ? there : null;
    whole.onerror = src ? () => { e.preview = null; square(); } : null;
    if (!src) { whole.removeAttribute('src'); square(); return; }
    whole.src = src;
    if (whole.complete && whole.naturalWidth) there();
  };
  // The loaded page's picture or video can be shown (at most WAIT ms: a big file on a slow line)
  const WAIT = 1500;
  const FADE = 150; // like the transition of .f0ck-skim
  const mediaShown = () => {
    const m = [...document.querySelectorAll('#f0ck-image, #w0bm-image, video#my-video')].find((x) => x.getClientRects().length); // not loaded yet it may have no size, only a hidden one has no box
    if (!m) return Promise.resolve();
    const there = m.localName === 'video'
      ? new Promise((r) => { if (m.readyState >= 2) r(); else ['loadeddata', 'error'].forEach((t) => m.addEventListener(t, r, { once: true })); })
      : (m.decode ? m.decode().catch(() => {}) : Promise.resolve());
    return Promise.race([there, new Promise((r) => { setTimeout(r, WAIT); })]);
  };
  // A cube of thumbnails: every step turns it a quarter further. One motion however fast the presses
  // come: it follows them like on a spring, keeping its speed, and the item is on the side that comes
  // to the front. A side gets another picture only while it is out of sight, so faster than the cube
  // turns the items between are left out.
  const PULL = 12; // how fast it follows, 1/s
  const MAX = 6; // quarter turns a second at most: more would only flicker
  const sideAt = (n) => ((n % 4) + 4) % 4;
  const drawCube = () => {
    cube.el.style.setProperty('--skim-angle', `${(cube.at % 4) * -90}deg`);
    cube.faces.forEach((f, n) => {
      const away = Math.abs(((((n - cube.at) % 4) + 6) % 4) - 2); // quarter turns from the front
      f.style.setProperty('--skim-light', (1 - 0.55 * Math.min(1, away)).toFixed(3));
    });
  };
  const spin = (c, now) => {
    if (cube !== c) return;
    const dt = Math.min(0.05, Math.max(0, now - c.last) / 1000);
    c.last = now;
    // critically damped: it arrives without swinging past
    const x = c.at - c.goal;
    const k = c.v + PULL * x;
    const e = Math.exp(-PULL * dt);
    const v = (c.v - PULL * k * dt) * e;
    c.v = Math.max(-MAX, Math.min(MAX, v));
    c.at = c.v === v ? c.goal + (x + k * dt) * e : c.at + c.v * dt;
    c.moving = Math.abs(c.at - c.goal) > 0.001 || Math.abs(c.v) > 0.01;
    if (!c.moving) { c.at = c.goal; c.v = 0; }
    drawCube();
    if (c.moving) requestAnimationFrame((t) => spin(c, t));
    else c.rested.splice(0).forEach((f) => f());
  };
  const buildCube = (e, frame) => {
    const el = document.createElement('div');
    el.className = 'f0ck-skim-cube';
    const sides = [];
    const pics = [];
    const faces = [0, 1, 2, 3].map((n) => {
      const face = document.createElement('div');
      face.className = `f0ck-skim-face f0ck-skim-face-${n}`;
      if (frame) face.appendChild(sides[n] = frame.side());
      const spot = document.createElement('div'); // where the player is
      spot.className = 'f0ck-skim-spot';
      face.appendChild(spot).appendChild(pics[n] = picture());
      el.appendChild(face);
      return face;
    });
    if (e) paint(pics[0], e);
    box.classList.add('is-cube');
    box.appendChild(el);
    cube = { el, faces, pics, sides, frame, here: e, at: 0, goal: 0, v: 0, last: 0, moving: false, rested: [] };
    drawCube();
  };
  const turnCube = (e, dir) => {
    const step = dir === 'prev' ? -1 : 1;
    // the side ahead is out of sight still: it takes the picture
    let goal = (cube.goal - cube.at) * step >= 1 ? cube.goal : cube.goal + step;
    while (Math.abs(goal - cube.at) < 1 && shownIn.get(cube.pics[sideAt(goal)]) !== e) goal += step;
    cube.goal = goal;
    const front = sideAt(goal);
    cube.front = front;
    if (shownIn.get(cube.pics[front]) !== e) {
      paint(cube.pics[front], e);
      if (cube.frame && cube.here) cube.frame.name(cube.sides[front], e, cube.here, list.items.indexOf(e) - find(cube.here.key));
    }
    if (cube.moving) return;
    cube.moving = true;
    cube.last = performance.now();
    const c = cube;
    requestAnimationFrame((t) => spin(c, t));
  };
  // Without the cube the pictures fade into each other. The one before stays until the next is loaded.
  const BLEND = 220; // ms, like f0ck-skim-out (comment-fx.css)
  const blendIn = (e) => {
    const pic = picture();
    pic.classList.add('is-coming');
    box.querySelectorAll('.f0ck-skim-pic.is-coming').forEach((p) => p.remove()); // passed before it was there
    box.appendChild(pic);
    const come = () => {
      if (!pic.isConnected || !pic.classList.contains('is-coming')) return;
      pic.classList.replace('is-coming', 'is-in');
      while (box && box.children.length > 3) box.firstChild.remove(); // hammering: only the last ones, or it stutters
      for (let p = pic.previousElementSibling; p; p = p.previousElementSibling) {
        if (p.classList.contains('is-out')) continue;
        p.classList.add('is-out');
        const gone = p;
        setTimeout(() => gone.remove(), BLEND);
      }
    };
    [...pic.children].slice(1).forEach((img) => img.addEventListener('load', come, { once: true }));
    paint(pic, e);
    if ([...pic.children].slice(1).some((img) => img.getAttribute('src') && img.complete && img.naturalWidth)) come();
  };
  const at = (el, r) => [['left', r.left], ['top', r.top], ['w', r.width], ['h', r.height]].forEach(([n, v]) => el.style.setProperty(`--skim-${n}`, `${v}px`));
  const show = (e, dir) => {
    if (!rect) measure();
    if (!box) {
      if (!rect) return;
      const turns = !!host().cube?.();
      const frame = (turns && host().frame?.()) || null;
      if (frame?.up) rect = { left: rect.left, top: rect.top + frame.up, width: rect.width, height: rect.height };
      box = document.createElement('div');
      box.className = 'f0ck-skim';
      box.setAttribute('aria-hidden', 'true');
      box.inert = true;
      at(box, frame || rect);
      if (frame) [['left', rect.left - frame.left], ['top', rect.top - frame.top], ['w', rect.width], ['h', rect.height]].forEach(([n, v]) => box.style.setProperty(`--spot-${n}`, `${v}px`));
      document.body.appendChild(box);
      document.body.classList.add('f0ck-skimming');
      if (frame) document.body.classList.add('f0ck-skimming-window');
      const here = list.items[find(hereKey())];
      if (turns) buildCube(here, frame);
      else if (here) { box.appendChild(picture()); paint(box.firstChild, here); }
    }
    if (cube) turnCube(e, dir);
    else blendIn(e);
    landing = false;
    quiet();
  };

  // The real file materializes: the thumbnail dissolves in fine grain from the middle outwards, every
  // grain fading by itself, with a faint shimmer where it is just going. Only drawn over the loaded
  // page: nothing waits for it, and the next press ends it (drop). Reduced motion: a plain fade.
  const DISSOLVE = 480; // ms
  const GRAIN = 4; // px
  let leavingBox = null;
  const drop = () => { leavingBox?.remove(); leavingBox = null; };
  const reveal = (old, pic) => {
    drop();
    leavingBox = old;
    const end = () => { if (leavingBox === old) leavingBox = null; old.remove(); };
    const whole = !!pic?.classList.contains('is-whole');
    const thumb = pic?.querySelector(whole ? '.f0ck-skim-whole' : '.f0ck-skim-thumb');
    const [w, h, side] = ['--pic-w', '--pic-h', '--pic-thumb'].map((n) => Math.round(parseFloat(pic?.style.getPropertyValue(n)) || 0));
    const canvas = document.createElement('canvas');
    const g = canvas.getContext('2d');
    if (!g || !w || !h || !thumb?.complete || !thumb.naturalWidth || window.matchMedia('(prefers-reduced-motion: reduce)').matches) {
      if (pic) { old.classList.remove('is-cube'); old.replaceChildren(pic); }
      old.classList.add('is-leaving');
      setTimeout(end, FADE);
      return;
    }
    const sharp = Math.min(window.devicePixelRatio || 1, 2);
    const sized = (el) => { el.width = Math.round(w * sharp); el.height = Math.round(h * sharp); const x = el.getContext('2d'); x.scale(el.width / w, el.height / h); return x; };
    // what the thumbnail looked like (the blur of its sides: a tiny copy drawn large)
    const still = document.createElement('canvas');
    const s = sized(still);
    if (whole) s.drawImage(thumb, 0, 0, w, h);
    else {
      const tiny = document.createElement('canvas');
      tiny.width = tiny.height = 12;
      tiny.getContext('2d').drawImage(thumb, 0, 0, 12, 12);
      s.imageSmoothingQuality = 'high';
      s.drawImage(tiny, -w * 0.05, -h * 0.05, w * 1.1, h * 1.1);
      s.drawImage(thumb, (w - side) / 2, (h - side) / 2, side, side);
    }

    canvas.className = 'f0ck-skim-fx';
    ['--pic-w', '--pic-h', '--pic-top'].forEach((n) => { const v = pic.style.getPropertyValue(n); if (v) canvas.style.setProperty(n, v); });
    sized(canvas);
    // one pixel a grain: how much of the thumbnail is left, and the shimmer over it
    const cols = Math.ceil(w / GRAIN);
    const rows = Math.ceil(h / GRAIN);
    const layer = () => { const el = document.createElement('canvas'); el.width = cols; el.height = rows; const x = el.getContext('2d'); return { el, x, px: x.createImageData(cols, rows) }; };
    const left = layer();
    const shine = layer();
    const SOFT = 0.4; // how long one grain fades, as a part of DISSOLVE
    const when = new Float32Array(cols * rows);
    for (let y = 0, i = 0; y < rows; y++) {
      for (let x = 0; x < cols; x++, i++) {
        const away = Math.hypot((x + 0.5) / cols - 0.5, (y + 0.5) / rows - 0.5) / Math.SQRT1_2;
        when[i] = (away * 0.65 + Math.random() * 0.35) * (1 - SOFT);
        shine.px.data.set([205, 255, 240], i * 4);
      }
    }
    const start = performance.now();
    const draw = (now) => {
      if (!canvas.isConnected) return;
      const p = Math.max(0, (now - start) / DISSOLVE);
      if (p >= 1) { end(); return; }
      for (let i = 0; i < when.length; i++) {
        const gone = Math.max(0, Math.min(1, (p - when[i]) / SOFT));
        const eased = gone * gone * (3 - 2 * gone);
        left.px.data[i * 4 + 3] = 255 * (1 - eased);
        shine.px.data[i * 4 + 3] = 255 * 0.08 * 4 * eased * (1 - eased);
      }
      left.x.putImageData(left.px, 0, 0);
      shine.x.putImageData(shine.px, 0, 0);
      g.clearRect(0, 0, w, h);
      g.imageSmoothingEnabled = false;
      g.drawImage(left.el, 0, 0, cols * GRAIN, rows * GRAIN);
      g.globalCompositeOperation = 'source-in';
      g.drawImage(still, 0, 0, w, h);
      g.globalCompositeOperation = 'source-over';
      g.drawImage(shine.el, 0, 0, cols * GRAIN, rows * GRAIN);
      requestAnimationFrame(draw);
    };
    draw(start);
    old.classList.remove('is-cube');
    old.replaceChildren(canvas);
    requestAnimationFrame(draw);
  };
  // it stays where it was on the screen
  window.addEventListener('scroll', () => drop(), { passive: true, capture: true });

  const land = async (dir) => {
    timer = null;
    if (owed && loading) { timer = setTimeout(() => land(dir), 60); return; } // not there yet
    const mine = ++run;
    landing = true;
    const url = `${list.before}${encodeURIComponent(pos)}${list.after}`;
    try { await host().go(url, dir); } catch (err) { console.error('[skim]', err); }
    // the item is there under the cube: let it finish its turn
    if (mine === run && cube?.moving) await new Promise((r) => { cube.rested.push(r); setTimeout(r, 1500); }); // (no frames in a hidden tab)
    if (mine === run) await mediaShown();
    if (mine !== run) return; // pressed again meanwhile
    const old = box;
    const front = cube ? cube.pics[cube.front] : old?.lastChild;
    if (old && cube?.frame) at(old, rect); // the item's own window is back around the picture
    box = null;
    stop();
    if (old) reveal(old, front);
    ready();
  };

  // One item further from `from`. false: not known
  const advance = (from, dir, by = 1) => {
    const i = find(from);
    if (i < 0) return false;
    const to = Math.max(0, Math.min(list.items.length - 1, i + (dir === 'prev' ? -by : by)));
    if (host().busy()) host().cancel();
    clearTimeout(timer);
    run++;
    pos = list.items[to].key;
    target = null;
    show(list.items[to], dir);
    warm(to, dir, 8);
    timer = setTimeout(() => land(dir), REST);
    const left = dir === 'prev' ? to : list.items.length - 1 - to;
    if (left < AHEAD && !list.ends[dir]) {
      owed += (by - Math.abs(to - i)) * (dir === 'prev' ? -1 : 1);
      if (!loading) {
        load(pos).then(() => {
          const n = owed;
          owed = 0;
          if (n && pos !== null) advance(pos, n < 0 ? 'prev' : 'next', Math.abs(n));
        });
      }
    }
    return true;
  };

  // A press of next / prev. true: handled here, the link's own click must not happen
  const press = (dir, link) => {
    drop();
    const f = feed();
    if (pos === null && !host().busy()) {
      stop();
      measure();
      target = split(link.href)?.key || null;
      if (list && f && (list.id !== feedId(f) || Date.now() - list.at > KEEP)) list = null;
      if (list) {
        // the list must agree with the page about what comes next
        const e = list.items[find(hereKey()) + (dir === 'prev' ? -1 : 1)];
        if (find(hereKey()) < 0 || !e || e.key !== target) list = null;
      }
      if (!list) load(hereKey());
      if (host() === pageHost) { leaving = true; setTimeout(() => { leaving = false; }, 8000); } // a load stopped with Esc
      return false;
    }
    const from = pos ?? target;
    if (from && !waiting && advance(from, dir)) return true;
    if (!from || (!loading && host().queues)) return false;
    // the list is on its way: the press counts when it is here
    if (!loading) load(from);
    if (!loading) return true;
    waiting += dir === 'prev' ? -1 : 1;
    if (Math.abs(waiting) === 1) {
      const mine = run;
      loading.then(() => {
        const n = waiting;
        waiting = 0;
        if (!n || mine !== run) return;
        const at = pos ?? target ?? hereKey();
        if (list && at) advance(at, n < 0 ? 'prev' : 'next', Math.abs(n));
      });
    }
    return true;
  };

  // An item page is shown: know what is around it before the visitor starts skipping
  const ready = () => {
    leaving = false;
    // the next step is loading already (pressed while this page came in): it needs its target
    if (pos !== null || host().busy()) return;
    target = null;
    const f = feed();
    const key = hereKey();
    if (!f || !key) return;
    if (list && (list.id !== feedId(f) || Date.now() - list.at > KEEP)) list = null;
    const i = find(key);
    if (i >= 0 && (list.ends.next || list.items.length - 1 - i >= AHEAD) && (list.ends.prev || i >= AHEAD)) { warm(i, 'next', 3); return; }
    load(key).then((ok) => { const at = find(hereKey()); if (ok && at >= 0) warm(at, 'next', 3); });
  };

  window.addEventListener('click', (e) => {
    if (e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    const a = e.target instanceof Element ? e.target.closest('a[href]') : null;
    if (!a) return;
    const dir = a.matches(LINK.next) ? 'next' : a.matches(LINK.prev) ? 'prev' : null;
    if (!dir) { drop(); if (pos !== null) stop(); return; }
    if (/^#?$/.test(a.getAttribute('href'))) {
      // the last one's dead link, but skipping has gone on from there
      if (pos !== null) { e.preventDefault(); e.stopImmediatePropagation(); press(dir, a); }
      return;
    }
    if (!split(a.href)) return; // the pages of a grid
    if (press(dir, a)) { e.preventDefault(); e.stopImmediatePropagation(); }
  }, true);
  window.addEventListener('popstate', () => { drop(); stop(); });
  // back from the browser's page cache
  window.addEventListener('pageshow', (e) => { if (e.persisted) { stop(); ready(); } });
  document.addEventListener('f0ck:excludedTags', () => { if (pos !== null) stop(); list = null; });

  const api = { ready, stop, active: () => pos !== null };
  const start = () => setTimeout(ready, 300);
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', start, { once: true });
  else start();
  return api;
})();

// ── Regenerated thumbnails ────────────────────────────────────────────────────────────────
// Thumbnails are cached for an hour under the same URL (app.rs THUMB_CACHE). On a rethumb, fetch
// them past the cache once so the browser's copy is the new one: pages rendered later with the plain
// address show it in every frontend. (f0ckm.js also swaps the images on the open page.)
window.F0ckLive.onMessage((d) => {
  if (d.type !== 'rethumb' || !d.data || !d.data.item_id) return;
  const thumb = window.f0ckThumb(d.data);
  // not on this page, and not for this visitor to know
  if (!thumb || !thumb.startsWith('/t/')) return;
  const urls = [thumb, window.f0ckBlurThumb(thumb)];
  if (d.data.has_coverart) urls.push(thumb.replace('/t/', '/ca/'));
  urls.forEach((u) => { fetch(u, { cache: 'reload', credentials: 'same-origin' }).catch(() => {}); });
});

// ── Replaced files ──────────────────────────────────────────────────────────────────────────
// An item got another file (POST /api/v2/items/:id/file, live event item_file). On every page that
// has the old one: players and links go over to the new address, and the texts about the file marked
//   <… data-f0ck-file="size|dims|mime|codec|name" data-item="<item id>">
// get the new values. `cover`: a song's picture, an <img> or an element with it in --cover (then
// data-no-cover: the picture without one; else .has-cover and its icon tell). Then the document gets `f0ck:item_file` (detail: the event's data).
const f0ckItemFile = (f) => {
  const plain = (n) => /^[\w-]+\.\w+$/.test(n || '');
  if (!f || !plain(f.old) || !plain(f.file) || f.old === f.file) return;
  // pictures keep their address: past the cache
  const fresh = (u) => `${u}?t=${Date.now()}`;
  const cover = (el) => {
    if (el instanceof HTMLImageElement) { el.src = fresh(f.cover || f.thumb); return; }
    const url = f.cover ? fresh(f.cover) : el.dataset.noCover;
    if (url) el.style.setProperty('--cover', `url('${url}')`);
    else el.style.removeProperty('--cover');
    if (el.dataset.noCover) return;
    el.classList.toggle('has-cover', !!f.cover);
    const icon = el.querySelector('i');
    if (icon) icon.hidden = !!f.cover;
  };
  // (without a player the old file didn't run: the frontend has put a message there)
  const flash = (el) => {
    if (!window.customElements.get('f0ck-flash')) return;
    let player = el.querySelector('f0ck-flash');
    if (!player) el.replaceChildren(player = document.createElement('f0ck-flash'));
    player.reload(el.dataset.swf).catch(() => {});
  };
  // (templates too: what w0bm's info popover shows is one)
  const roots = [document, ...[...document.querySelectorAll('template')].map(t => t.content)];
  const all = (sel) => roots.flatMap(r => [...r.querySelectorAll(sel)]);
  for (const attr of ['src', 'href', 'data-preview', 'data-src', 'data-swf']) {
    all(`[${attr}*="${f.old}"]`).forEach(el => {
      const player = el instanceof HTMLMediaElement && attr === 'src';
      const playing = player && !el.paused;
      if (el.localName === 'a' && el.textContent.trim() === f.old) el.textContent = f.file;
      el.setAttribute(attr, el.getAttribute(attr).replace(f.old, f.file));
      if (attr === 'data-swf') flash(el);
      if (attr === 'src' && el.hasAttribute('width') && !(el instanceof HTMLIFrameElement) && f.width) { el.width = f.width; el.height = f.height; }
      if (!player) return;
      if (el.dataset.size) el.dataset.size = f.size;
      if (el.hasAttribute('poster')) f.cover ? el.setAttribute('poster', fresh(f.cover)) : el.removeAttribute('poster');
      el.load();
      if (playing) el.play().catch(() => {});
    });
  }
  all(`[data-f0ck-file][data-item="${Number(f.item_id)}"]`).forEach(el => {
    const kind = el.dataset.f0ckFile;
    // "1280 × 720 px", "1280x720": only the numbers change
    const dims = [f.width, f.height];
    if (kind === 'cover') cover(el);
    else if (kind === 'dims') el.textContent = el.textContent.replace(/\d+/g, n => dims.shift() ?? n);
    else if (kind === 'codec') el.textContent = f.codec || '';
    else if (f[kind]) el.textContent = f[kind];
  });
  document.dispatchEvent(new CustomEvent('f0ck:item_file', { detail: f }));
};
window.F0ckLive.onMessage((d) => { if (d.type === 'item_file') f0ckItemFile(d.data); });

// The form (snippets/replace-file.html): the button picks the file, the question comes before the
// upload, and the text beside it tells how far it is.
(() => {
  const formOf = (el) => el?.closest?.('.f0ck-replace-form');
  const say = (form, text, error = false, link) => {
    const el = form.querySelector('.f0ck-replace-text');
    window.f0ckFlashText(el, text, link);
    el.classList.toggle('is-error', error);
  };
  const upload = (form) => new Promise((done, fail) => {
    const body = new FormData(form);
    body.delete('back');
    const x = new XMLHttpRequest();
    x.open('POST', form.getAttribute('action'));
    x.setRequestHeader('Accept', 'application/json');
    x.setRequestHeader('X-Requested-With', 'XMLHttpRequest');
    x.setRequestHeader('X-CSRF-Token', form.elements.csrf_token.value);
    x.upload.addEventListener('progress', e => {
      if (e.lengthComputable && e.loaded < e.total) say(form, `Uploading ${Math.floor(e.loaded / e.total * 100)} %`);
    });
    x.upload.addEventListener('load', () => say(form, 'Checking the file…'));
    x.addEventListener('load', () => {
      let r = null;
      try { r = JSON.parse(x.responseText); } catch { /* a proxy's error page */ }
      if (r?.success) done(r);
      else fail(Object.assign(new Error(r?.msg || `The upload failed (${x.status})`), { repost: r?.repost }));
    });
    x.addEventListener('error', () => fail(new Error('Network error')));
    x.send(body);
  });

  document.addEventListener('click', (e) => {
    const btn = e.target.closest?.('.f0ck-replace-form button[type="submit"]');
    if (!btn) return;
    e.preventDefault();
    formOf(btn).elements.file.click();
  });
  document.addEventListener('change', async (e) => {
    const form = formOf(e.target);
    const file = form && e.target.name === 'file' && e.target.files[0];
    if (!file) return;
    const btn = form.querySelector('button[type="submit"]');
    btn.disabled = true;
    try {
      if (Number(form.dataset.max) && file.size > Number(form.dataset.max)) throw new Error(`File too large (max ${form.dataset.maxText})`);
      if (!await window.f0ckAsk(`Replace this file with "${file.name}"? The old file is deleted.`, { yes: 'Replace' })) return;
      say(form, 'Uploading…');
      const r = await upload(form);
      f0ckItemFile(r.file);
      say(form, '');
      window.showFlash?.('File replaced', 'success');
    } catch (err) {
      say(form, err.message, true, err.repost ? { href: `/${err.repost}`, text: `#${err.repost}` } : undefined);
    } finally {
      btn.disabled = false;
      e.target.value = '';
    }
  });
})();

// ── Navbar brand ──────────────────────────────────────────────────────────────────────────
// The image and the text set in the admin panel (live event brand_image, admin.js after a save).
// Every frontend that shows them marks them inside .navbar-brand: <img data-brand-img> and
// <span data-brand-text data-text="admin text" data-fallback="site name">. The text sits next to
// the image; with no image and no text the site name shows. The frontend's brand hook, if any, is
// called as well.
(() => {
  const each = (fn) => document.querySelectorAll('.navbar-brand').forEach((a) => {
    const img = a.querySelector('[data-brand-img]');
    const txt = a.querySelector('[data-brand-text]');
    if (img && txt) fn(img, txt);
  });
  const showText = (img, txt) => {
    const text = txt.dataset.text || (img.hidden ? (txt.dataset.fallback || '') : '');
    txt.textContent = text;
    txt.hidden = !text;
  };
  const hook = (data) => {
    const fe = window.f0ckFrontend;
    if (fe && typeof fe.brand === 'function') fe.brand(data.url, data.text);
  };

  window.updateBrandImage = (url) => {
    window.f0ckBrandImages = url ? [url] : [];
    each((img, txt) => {
      if (url) img.src = url;
      else img.removeAttribute('src');
      img.hidden = !url;
      showText(img, txt);
    });
    window.syncNavbarHeight?.();
    hook({ url: url || null });
  };
  window.updateBrandText = (text) => {
    each((img, txt) => {
      txt.dataset.text = text || '';
      img.alt = text || txt.dataset.fallback || '';
      showText(img, txt);
    });
    window.syncNavbarHeight?.();
    hook({ text: text || '' });
  };
  // Case ("" / "upper" / "lower"), font (font_css: the @font-face stylesheet, "" for the
  // frontend's own font), size (a percent, null: the frontend's own; left alone when undefined)
  // and weight (one of the font's weights, null: the frontend's own; left alone when undefined)
  // of the brand text: classes from the frontend's CSS
  window.updateBrandStyle = (kase, fontCss, size, weight) => {
    let link = document.getElementById('brand-font-css');
    if (fontCss) {
      if (!link) {
        link = document.createElement('link');
        link.rel = 'stylesheet';
        link.id = 'brand-font-css';
        document.head.appendChild(link);
      }
      if (link.getAttribute('href') !== fontCss) link.setAttribute('href', fontCss);
    } else if (link) link.remove();
    each((img, txt) => {
      txt.classList.toggle('brand-case-upper', kase === 'upper');
      txt.classList.toggle('brand-case-lower', kase === 'lower');
      txt.classList.toggle('brand-font', !!fontCss);
      if (size !== undefined) {
        Array.from(txt.classList).filter((c) => c.startsWith('brand-size-')).forEach((c) => txt.classList.remove(c));
        if (size) txt.classList.add('brand-size-' + size);
      }
      if (weight !== undefined) {
        Array.from(txt.classList).filter((c) => c.startsWith('brand-weight-')).forEach((c) => txt.classList.remove(c));
        if (weight && fontCss) txt.classList.add('brand-weight-' + weight);
      }
    });
    window.syncNavbarHeight?.();
  };
  // Live event payload: only the changed parts
  window.applyBrandEvent = (data) => {
    if (!data) return;
    if ('url' in data) window.updateBrandImage(data.url || null);
    if ('text' in data) window.updateBrandText(data.text || '');
    if ('case' in data || 'font_css' in data || 'size' in data || 'weight' in data) {
      window.updateBrandStyle(data.case || '', data.font_css || '', 'size' in data ? data.size : undefined, 'weight' in data ? data.weight : undefined);
    }
  };
})();

// ── Comment text effects ────────────────────────────────────────────────────────────────────
// [rb] [reich] [krebs] [glitch] [badapple]: w0bm's text modifiers, so a comment looks the same in every
// frontend. Runs on the renderer's already escaped HTML; only these spans are added. Styles:
// /s/css/comment-fx.css; [glitch] carries data-glitch, which /s/js/glitchfx.js animates (it picks up
// comments added later by itself). Server copy for the no-JavaScript comments: comment_fx in
// server/src/routes/comments.rs. The w0bm frontend keeps its own classes for the first three.
window.F0CK_COMMENT_FX = {
  rb: 'class="cfx-rb"',
  reich: 'class="cfx-reich"',
  krebs: 'class="cfx-krebs"',
  glitch: 'class="cfx-glitch" data-glitch="0.5"',
  // starts Bad Apple!! when clicked (see the end of this file)
  badapple: 'class="cfx-badapple" role="button" tabindex="0"',
};
// `[label](#bad-apple)` in escaped HTML as the link that starts Bad Apple!!; `[](#bad-apple)` is just
// the apple (comment-fx.css). For renderers without Markdown links (f0ckCommentFx, w0bm); server
// copy: bad_apple_links in server/src/routes/comments.rs.
window.f0ckBadAppleLinks = (html) => String(html ?? '').replace(/\[([^\]\n<]*)\]\(#bad-apple\)/g, '<a href="#bad-apple">$1</a>');
window.f0ckCommentFx = (html) => {
  let s = window.f0ckBadAppleLinks(html);
  for (const [tag, attrs] of Object.entries(window.F0CK_COMMENT_FX)) {
    if (!s.toLowerCase().includes('[/' + tag + ']')) continue;
    // innermost first, so nested tags work (up to 10 levels)
    const re = new RegExp('\\[' + tag + '\\]((?:(?!\\[' + tag + '\\])[\\s\\S])*?)\\[\\/' + tag + '\\]', 'gi');
    for (let i = 0; i < 10; i++) {
      const n = s.replace(re, '<span ' + attrs + '>$1</span>');
      if (n === s) break;
      s = n;
    }
  }
  return s;
};

// ── "[" suggestions: the text effects ──────────────────────────────────────────────────────
// Typing "[" (or "[gl") in a comment field or the site chat lists the effects it can use, each with
// a live sample and a description: [spoiler] [blur] and F0CK_COMMENT_FX above. Picking one (arrows,
// Enter / Tab, a click) puts [tag][/tag] in with the cursor between; Escape closes. Comment fields
// get it by themselves (watched below); a frontend whose comments render fewer tags lists them in
// window.f0ckFrontend.fxTags (f0ckv2: no [spoiler] / [blur]).
//   f0ckTagSuggest.attach({ textarea, list, tags }) → { hide, isOpen }
//     list: an element to show the suggestions in (the chat's); else one opens right above the field,
//     or below its box when there is no room above (.f0ck-tag-ac, comment-fx.css; its parent gets
//     .f0ck-tag-host as the positioning box)
// After an insert the field gets an input event, so its own counter / auto-grow follow.
window.f0ckTagSuggest = (() => {
  const DESC = {
    spoiler: ['chat_fx_spoiler', 'hidden until clicked'],
    blur: ['chat_fx_blur', 'blurred until clicked'],
    glitch: ['chat_fx_glitch', 'glitches'],
    rb: ['chat_fx_rb', 'rainbow'],
    reich: ['chat_fx_reich', 'blackletter'],
    krebs: ['chat_fx_krebs', 'flickering colours'],
    badapple: ['chat_fx_badapple', 'plays Bad Apple!! when clicked'],
  };
  const tr = (key, fallback) => window.f0ckI18n?.[key] || fallback;
  const escH = (v) => String(v ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const allTags = () => ['spoiler', 'blur', ...Object.keys(window.F0CK_COMMENT_FX || {}).filter((n) => n !== 'spoiler' && n !== 'blur')];
  // the effect's own markup (constant attributes) around a word
  const sample = (tag) => {
    const word = escH(tag === 'badapple' ? 'Bad Apple!!' : tr('chat_fx_sample', 'Text'));
    if (tag === 'spoiler') return `<span class="spoiler">${word}</span>`;
    if (tag === 'blur') return `<span class="blur-text">${word}</span>`;
    const attrs = (window.F0CK_COMMENT_FX || {})[tag];
    return attrs ? `<span ${attrs}>${word}</span>` : word;
  };

  const attach = ({ textarea, list, tags }) => {
    if (!textarea) return null;
    if (textarea._f0ckTagSuggest) return textarea._f0ckTagSuggest;
    let ac = list;
    const own = !list;
    if (own) {
      ac = document.createElement('div');
      ac.className = 'f0ck-tag-ac';
      ac.setAttribute('role', 'listbox');
      ac.hidden = true;
      textarea.parentElement?.classList.add('f0ck-tag-host');
      textarea.after(ac);
    }
    let matches = [];
    let idx = -1;
    const bracket = () => {
      const pos = textarea.selectionStart;
      if (pos == null || pos !== textarea.selectionEnd) return null;
      const m = textarea.value.slice(0, pos).match(/\[([a-z]*)$/i);
      return m ? { query: m[1].toLowerCase(), at: pos - m[0].length } : null;
    };
    const hide = () => { ac.hidden = true; ac.innerHTML = ''; matches = []; idx = -1; };
    const setActive = (i) => {
      const items = ac.querySelectorAll('.f0ck-tag-item');
      items.forEach((el) => el.classList.remove('is-active'));
      if (items[i]) { items[i].classList.add('is-active'); items[i].scrollIntoView({ block: 'nearest' }); }
      idx = i;
    };
    const insert = (tag) => {
      const hit = bracket();
      if (!hit) return;
      const open = `[${tag}]`;
      textarea.setRangeText(open + `[/${tag}]`, hit.at, textarea.selectionStart, 'start');
      textarea.setSelectionRange(hit.at + open.length, hit.at + open.length);
      textarea.focus();
      hide();
      textarea.dispatchEvent(new Event('input', { bubbles: true }));
    };
    const render = () => {
      const hit = bracket();
      if (!hit) return hide();
      const usable = (tags || window.f0ckFrontend?.fxTags || allTags());
      matches = usable.filter((n) => n.startsWith(hit.query));
      if (!matches.length) return hide();
      ac.innerHTML = matches.map((tag) => {
        const [key, fallback] = DESC[tag] || [];
        return `<div class="f0ck-tag-item" role="option" data-tag="${escH(tag)}">`
          + `<code class="f0ck-tag-name">[${escH(tag)}]</code>`
          + `<span class="f0ck-tag-sample">${sample(tag)}</span>`
          + (key ? `<span class="f0ck-tag-desc">${escH(tr(key, fallback))}</span>` : '')
          + '</div>';
      }).join('');
      // right above the field, opening upward, whatever the form's layout (a flex column puts an
      // absolute box at its top): the field's top edge seen from the host box's bottom, as
      // --f0ck-tag-bottom (comment-fx.css)
      if (own) ac.style.setProperty('--f0ck-tag-bottom', `${ac.parentElement.clientHeight - textarea.offsetTop}px`);
      ac.hidden = false;
      // no room above the field (f0ckm's modern layout: the field at the top of the sidebar, under
      // the navbar): below the field's box instead (.f0ck-tag-below, comment-fx.css)
      if (own) {
        const r = textarea.getBoundingClientRect();
        ac.classList.toggle('f0ck-tag-below', r.top < ac.offsetHeight + 90 && window.innerHeight - r.bottom > r.top);
      }
      setActive(0);
    };
    ac.addEventListener('mousedown', (e) => {
      const item = e.target.closest('.f0ck-tag-item');
      if (!item) return;
      e.preventDefault();
      insert(item.dataset.tag);
    });
    textarea.addEventListener('input', render);
    textarea.addEventListener('click', () => { if (bracket()) render(); else hide(); });
    textarea.addEventListener('blur', () => setTimeout(hide, 150));
    textarea.addEventListener('keydown', (e) => {
      if (ac.hidden) return;
      if (e.key === 'ArrowDown') {
        e.preventDefault();
        setActive((idx + 1) % matches.length);
      } else if (e.key === 'ArrowUp') {
        e.preventDefault();
        setActive((idx <= 0 ? matches.length : idx) - 1);
      } else if ((e.key === 'Enter' || e.key === 'Tab') && !e.ctrlKey && !e.metaKey && matches.length) {
        e.preventDefault();
        e.stopImmediatePropagation();
        insert(matches[idx >= 0 ? idx : 0]);
      } else if (e.key === 'Escape') {
        hide();
      }
    });
    const ctl = { hide, isOpen: () => !ac.hidden };
    textarea._f0ckTagSuggest = ctl;
    return ctl;
  };

  // every comment field, on its first focus (also the reply / edit fields made later)
  const COMMENT_FIELDS = 'form[action^="/api/comments"] textarea[name="content"], .comment-input textarea:not([readonly]), textarea.edit-textarea';
  document.addEventListener('focusin', (e) => {
    const ta = e.target;
    if (ta instanceof HTMLTextAreaElement && !ta._f0ckTagSuggest && ta.matches(COMMENT_FIELDS)) attach({ textarea: ta });
  });

  return { attach, tags: allTags };
})();

// ── Links to this site ──────────────────────────────────────────────────────────────────────
// Comment/message renderers show a full URL to this site as its path: https://f0ck.me/123-slug
// becomes /123-slug (link and text). "This site" is the host being browsed or the configured
// domain, with or without www. and any scheme. f0ckSitePath(href) is that path or null;
// f0ckSiteLink(href, text) gives { href, text, internal } for a renderer's link, shortening the
// text only when it is the URL itself (not for [custom text](url)). Server copy for visitors
// without JavaScript: site_path in server/src/routes/comments.rs.
// On the .onion address under a title of its own (websrv.onion_title), f0ckDomain is that title and the
// domain is only there as a number, f0ckDomainKey (host_key in server/src/tor_service.rs).
const f0ckHostKey = (h) => {
  let k = 0x811c9dc5;
  for (const b of new TextEncoder().encode(h)) k = Math.imul(k ^ b, 0x01000193) >>> 0;
  return k;
};
window.f0ckSitePath = (href) => {
  const m = /^(?:https?:)?\/\/([^/?#\s]+)([^\s]*)$/i.exec(String(href || ''));
  if (!m) return null;
  const host = (h) => String(h || '').toLowerCase().replace(/^www\./, '');
  const h = host(m[1]);
  if (!h) return null;
  if (![location.host, location.hostname, window.f0ckDomain].some(o => o && host(o) === h) && f0ckHostKey(h) !== window.f0ckDomainKey) return null;
  const path = m[2] || '/';
  return path.startsWith('/') ? path : '/' + path;
};
window.f0ckSiteLink = (href, text) => {
  href = String(href || '');
  const path = window.f0ckSitePath(href);
  if (path) {
    const bare = href.replace(/^(?:https?:)?\/\//i, '');
    return { href: path, text: (text === href || text === bare) ? path : text, internal: true };
  }
  return { href, text, internal: href.startsWith('/') && !href.startsWith('//') };
};

// ── Custom emojis ───────────────────────────────────────────────────────────────────────────
// :name: in comments, for the alternative frontends' comment renderers (f0ckm.js has its own).
// f0ckLoadEmojiData() loads /api/v2/emojis once and resolves to { map: { name: url }, packs } (the
// packs as the API groups them, for the tabbed picker: emoji-picker.js); f0ckLoadEmojis() resolves to
// just the map. Both reload after the live event emojis_updated. f0ckEmojify(html, map) swaps known
// names in escaped HTML for <img>.
(() => {
  let loading = null;
  window.f0ckLoadEmojiData = () => {
    if (!loading) {
      loading = fetch('/api/v2/emojis', { credentials: 'same-origin' })
        .then((r) => r.json())
        .then((d) => {
          const map = {};
          (d.emojis || []).forEach((e) => { if (e.name && e.url) map[e.name] = e.url; });
          return { map, packs: Array.isArray(d.packs) ? d.packs : [] };
        })
        .catch(() => { loading = null; return { map: {}, packs: [] }; });
    }
    return loading;
  };
  window.f0ckLoadEmojis = () => window.f0ckLoadEmojiData().then((d) => d.map);
  window.addEventListener('f0ck:emojis_updated', () => { loading = null; });
  window.f0ckEmojify = (html, map) => {
    if (!map) return html;
    return String(html ?? '').replace(/:([a-z0-9_\-]+):/g, (m, n) => (map[n]
      ? `<img class="f0ck-emoji" src="${window.escHTML(map[n]).replace(/"/g, '&quot;')}" alt=":${n}:" title=":${n}:" loading="lazy">`
      : m));
  };
})();

// ── Page swaps of the alternative frontends ─────────────────────────────────────────────────────
// w0bm.js and f0ckv2's f0ck.js change pages without reloading: they fetch the next page, swap the
// page part of <body> (everything before their anchor: #w0bm-flash / #footer-data) and use these for
// what differs between their own pages and the shared pages in their shell (views/frontends/README.md):
//   styles(doc, anchor) the stylesheets of <head>: adds the new page's (f0ck-shell.css and the
//                     shell's CSS on a shared page), waits for them; returns a function that removes
//                     the ones the new page doesn't have, and the tail elements it doesn't have (call
//                     it after the swap: no unstyled moment). Tail elements: what tail() added, and
//                     the [data-swap-tail] ones the page loaded first has after the anchor (a shared
//                     page loaded first brings the mod dialog; it mustn't stay, unstyled, on the
//                     frontend's own pages). Not the rest: scripts add their own elements there.
//   scripts(list)     runs the scripts of the swapped-in part in order: page scripts every time
//                     (/s/js/views/*, data-v2-page, anything inside a shared page, like f0ckm.js does
//                     with #main), libraries only the first time
//   tail(doc, anchor) what the new page has after the anchor and this one lacks (a shared page's mod
//                     dialog, admin.js, mention_autocomplete.js, ...): elements added (and removed
//                     again on a page without them, see styles), scripts run once
//   shown()           the shared scripts' re-init after a swap, as after f0ckm's AJAX loads
//                     (initMessagesPage, f0ck:contentLoaded)
window.F0ckPageSwap = (() => {
  // scripts that ran, by path (a library whose ?v= changed after a deploy still mustn't run twice).
  // The page's own scripts count once it is parsed: the ones after f0ck-core.js (upload.js,
  // admin.js, ...) aren't in the document yet when this runs.
  const srcKey = (src) => { try { return new URL(src, location.href).pathname; } catch { return src; } };
  const loaded = new Set();
  const known = () => { for (const s of document.scripts) if (s.src) loaded.add(srcKey(s.src)); };
  known();
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', known, { once: true });
  // elements tail() added (and the first page's tail, see styles): they go again on a page that
  // doesn't have them
  let extras = [];
  let adopted = false;
  const adoptTail = (anchorId) => {
    if (adopted || !anchorId) return;
    const anchor = document.getElementById(anchorId);
    if (!anchor) return;
    adopted = true;
    for (let n = anchor.nextElementSibling; n; n = n.nextElementSibling) {
      if (n.id && n.hasAttribute('data-swap-tail')) extras.push(n);
    }
  };
  const sheetKey = (l) => { try { return new URL(l.getAttribute('href'), location.href).pathname; } catch { return l.getAttribute('href') || ''; } };
  const sheets = (root) => [...root.querySelectorAll('link[rel~="stylesheet"][href]')];
  const waitSheet = (l) => new Promise((res) => {
    l.addEventListener('load', res, { once: true });
    l.addEventListener('error', res, { once: true });
    setTimeout(res, 2500);
  });

  const styles = async (doc, anchorId) => {
    adoptTail(anchorId);
    const want = sheets(doc.head);
    const have = sheets(document.head);
    const haveKeys = new Set(have.map(sheetKey));
    const wantKeys = new Set(want.map(sheetKey));
    const waits = [];
    want.forEach((l) => {
      if (haveKeys.has(sheetKey(l))) return;
      const n = document.createElement('link');
      [...l.attributes].forEach((a) => n.setAttribute(a.name, a.value));
      document.head.appendChild(n);
      if (!n.disabled && !/alternate/i.test(n.rel)) waits.push(waitSheet(n));
    });
    await Promise.all(waits);
    return () => {
      have.forEach((l) => { if (!wantKeys.has(sheetKey(l))) l.remove(); });
      const docSheets = new Set(sheets(doc).map(sheetKey));
      extras = extras.filter((el) => {
        const keep = el.tagName === 'LINK' ? docSheets.has(sheetKey(el)) : !!(el.id && doc.getElementById(el.id));
        if (!keep) el.remove();
        return keep;
      });
    };
  };

  const executable = (s) => {
    const type = (s.getAttribute('type') || '').trim().toLowerCase();
    return !type || ['text/javascript', 'application/javascript', 'module'].includes(type);
  };
  const isPageScript = (s) => s.hasAttribute('data-v2-page') || !!s.closest?.('.f0ck-shell-page')
    || /^\/s\/js\/views\//.test(new URL(s.src, location.href).pathname);
  const run = (old) => new Promise((res) => {
    const s = document.createElement('script');
    [...old.attributes].forEach((a) => { if (a.name !== 'nonce') s.setAttribute(a.name, a.value); });
    s.async = false;
    s.addEventListener('load', res, { once: true });
    s.addEventListener('error', res, { once: true });
    old.replaceWith(s);
    loaded.add(srcKey(s.src));
  });
  // (only scripts with a src: the templates have no inline scripts)
  const scripts = async (list) => {
    for (const old of list) {
      if (!old.isConnected || !executable(old) || !old.src) continue;
      const page = isPageScript(old);
      if (loaded.has(srcKey(old.src)) && !page) { old.remove(); continue; }
      await run(old);
    }
  };

  const tail = async (doc, anchorId) => {
    const anchor = doc.getElementById(anchorId);
    if (!anchor) return;
    const after = [];
    for (let n = anchor.nextSibling; n; n = n.nextSibling) after.push(n);
    const haveSheets = new Set(sheets(document).map(sheetKey));
    const todo = [];
    after.forEach((n) => {
      if (n.nodeType !== 1) return;
      if (n.tagName === 'SCRIPT') {
        if (executable(n) && n.src && !loaded.has(srcKey(n.src))) {
          const s = document.importNode(n, false);
          document.body.appendChild(s);
          todo.push(s);
        }
        return;
      }
      if (n.tagName === 'LINK') {
        if (/stylesheet/i.test(n.rel) && !haveSheets.has(sheetKey(n))) {
          const el = document.importNode(n, true);
          document.body.appendChild(el);
          extras.push(el);
        }
        return;
      }
      if (n.id && !document.getElementById(n.id)) {
        const el = document.importNode(n, true);
        el.querySelectorAll('script').forEach((x) => x.remove());
        document.body.appendChild(el);
        extras.push(el);
      }
    });
    for (const s of todo) await run(s);
  };

  const shown = () => {
    if ((document.getElementById('dm-inbox-list') || document.getElementById('dm-thread')) && typeof window.initMessagesPage === 'function') {
      try { window.initMessagesPage(); } catch (e) { console.error('[F0ckPageSwap] initMessagesPage', e); }
    }
    window.F0ckActions?.scan?.(document);
    document.dispatchEvent(new Event('f0ck:contentLoaded'));
  };

  return { styles, scripts, tail, shown, loaded };
})();

// ── User interest & behavioural recommendation engine (client tracking) ───────────────────────
// Learns the visitor's tags and creators (localStorage, also for guests) and reports views to
// /api/v2/track/*. getTopAffinities() feeds /api/v2/recommendations (session_tags /
// session_creators): f0ckm's recommendations tab (sidebar-activity.js) and the frontends' own
// recommendation lists. f0ckm.js starts the tracking on its item pages; a frontend calls
// startTrackingItem({ itemId, tags, creator }) on its item page itself.
(function() {
  const STORAGE_TAGS = 'f0ck_guest_tag_affinity';
  const STORAGE_CREATORS = 'f0ck_guest_creator_affinity';

  let currentTrackingItem = null;

  const loadStoredMap = (key) => {
    try {
      const data = localStorage.getItem(key);
      return data ? JSON.parse(data) : {};
    } catch (_) {
      return {};
    }
  };

  const saveStoredMap = (key, map) => {
    try {
      localStorage.setItem(key, JSON.stringify(map));
    } catch (_) {}
  };

  const updateLocalAffinity = (key, name, delta) => {
    if (!name || typeof name !== 'string') return;
    const cleanName = name.trim().toLowerCase();
    if (!cleanName) return;

    const map = loadStoredMap(key);
    const existing = map[cleanName] || { score: 0, count: 0, ts: Date.now() };
    existing.score = Math.max(-10, Math.min(500, (existing.score || 0) + delta));
    existing.count = (existing.count || 0) + 1;
    existing.ts = Date.now();
    map[cleanName] = existing;

    // Prune to top 60 to prevent storage bloat
    const entries = Object.entries(map);
    if (entries.length > 60) {
      entries.sort((a, b) => b[1].score - a[1].score);
      const pruned = Object.fromEntries(entries.slice(0, 50));
      saveStoredMap(key, pruned);
    } else {
      saveStoredMap(key, map);
    }
  };

  const f0ckInterestEngine = {
    getTopAffinities: () => {
      const tagsMap = loadStoredMap(STORAGE_TAGS);
      const creatorsMap = loadStoredMap(STORAGE_CREATORS);

      const topTags = Object.entries(tagsMap)
        .filter(([, v]) => v.score > 0)
        .sort((a, b) => b[1].score - a[1].score)
        .slice(0, 15)
        .map(([k]) => k);

      const topCreators = Object.entries(creatorsMap)
        .filter(([, v]) => v.score > 0)
        .sort((a, b) => b[1].score - a[1].score)
        .slice(0, 10)
        .map(([k]) => k);

      return { topTags, topCreators };
    },

    recordInteraction: ({ itemId, tags = [], creator = '', duration = 0, percent = 0, type = 'dwell' }) => {
      // not on a public link's page (crate::share): it isn't a visit of the site
      if (!itemId || window.f0ckSession?.share_view) return;

      // Behavioral weighting: time spent is a primary signal
      let delta = 1.0;
      if (type === 'skip' || (duration < 2.5 && percent < 15)) {
        delta = -1.5;
      } else if (type === 'click_suggestion') {
        delta = 2.5;
      } else if (type === 'finish' || percent >= 75 || duration >= 20) {
        delta = 3.0;
      } else if (duration >= 8 || percent >= 35) {
        delta = 1.5;
      }

      // Update local storage (for persistent guest learning across browser restarts)
      if (Array.isArray(tags)) {
        tags.forEach(t => updateLocalAffinity(STORAGE_TAGS, t, delta));
      }
      if (creator) {
        updateLocalAffinity(STORAGE_CREATORS, creator, delta);
      }

      // Send beacon to backend
      const payload = {
        item_id: itemId,
        duration: Math.round(duration * 10) / 10,
        percent: Math.round(percent),
        type
      };
      // sendBeacon can't set headers: logged-in users need the CSRF token in the body or get a 403
      const csrf = window.f0ckSession?.csrf_token;
      if (csrf) payload.csrf_token = csrf;

      try {
        if (navigator.sendBeacon) {
          const blob = new Blob([JSON.stringify(payload)], { type: 'application/json' });
          navigator.sendBeacon('/api/v2/track/interaction', blob);
        } else {
          fetch('/api/v2/track/interaction', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json', ...(csrf ? { 'X-CSRF-Token': csrf } : {}) },
            body: JSON.stringify(payload),
            keepalive: true
          }).catch(() => {});
        }
      } catch (_) {}
    },

    recordSuggestionClick: (itemId, tags = [], creator = '') => {
      if (!itemId) return;
      f0ckInterestEngine.recordInteraction({ itemId, tags, creator, type: 'click_suggestion' });
    },

    recordTagSearch: (rawTag) => {
      if (!rawTag || typeof rawTag !== 'string') return;
      const tags = rawTag.split(',')
        .map(t => t.trim().toLowerCase())
        .filter(t => t && !t.startsWith('title:') && !t.startsWith('src:'));

      if (!tags.length) return;

      // Update local storage (for immediate in-session recommendations & guest learning)
      tags.forEach(t => updateLocalAffinity(STORAGE_TAGS, t, 2.0));

      // Dispatch tracking to backend
      const payload = { tag: tags.join(',') };
      // sendBeacon can't set headers: logged-in users need the CSRF token in the body or get a 403
      const csrf = window.f0ckSession?.csrf_token;
      if (csrf) payload.csrf_token = csrf;
      try {
        if (navigator.sendBeacon) {
          const blob = new Blob([JSON.stringify(payload)], { type: 'application/json' });
          navigator.sendBeacon('/api/v2/track/search', blob);
        } else {
          fetch('/api/v2/track/search', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json', ...(csrf ? { 'X-CSRF-Token': csrf } : {}) },
            body: JSON.stringify(payload),
            keepalive: true
          }).catch(() => {});
        }
      } catch (_) {}
    },

    flushCurrentTracking: () => {
      if (!currentTrackingItem) return;
      const { itemId, startTime, maxPercent, tags, creator } = currentTrackingItem;
      currentTrackingItem = null;

      const duration = (Date.now() - startTime) / 1000;
      let type = 'dwell';
      if (duration < 2.5 && maxPercent < 15) {
        type = 'skip';
      } else if (maxPercent >= 75 || duration >= 20) {
        type = 'finish';
      }

      f0ckInterestEngine.recordInteraction({
        itemId,
        tags,
        creator,
        duration,
        percent: maxPercent,
        type
      });
    },

    // ctx: { itemId, tags, creator } from a frontend's page; without it (f0ckm.js calls it as an
    // event listener) the item is read from f0ckm's item page.
    startTrackingItem: (ctx) => {
      f0ckInterestEngine.flushCurrentTracking();

      const given = ctx && typeof ctx === 'object' && !(ctx instanceof Event) && ctx.itemId ? ctx : null;
      let itemId;
      let tags;
      let creator;
      if (given) {
        itemId = parseInt(given.itemId, 10);
        tags = Array.isArray(given.tags) ? given.tags.filter(Boolean) : [];
        creator = given.creator || '';
      } else {
        // Only track if on an item page
        const currentIdStr = typeof window.getCurrentItemId === 'function' ? window.getCurrentItemId() : null;
        itemId = currentIdStr ? parseInt(currentIdStr, 10) : null;
        tags = Array.from(document.querySelectorAll('#tags .tag-text, #tags .tag-badge, .tag-link'))
          .map(el => el.textContent.trim().replace(/^#/, ''))
          .filter(Boolean);
        const creatorEl = document.querySelector('#a_username, [data-username]');
        creator = creatorEl ? (creatorEl.dataset.username || creatorEl.textContent.trim()) : '';
      }
      if (!itemId) return;

      currentTrackingItem = {
        itemId,
        startTime: Date.now(),
        maxPercent: 0,
        tags,
        creator
      };

      // Attach media playback listeners
      const media = document.querySelector('video, audio');
      if (media) {
        const updatePercent = () => {
          if (!currentTrackingItem || !media.duration) return;
          const p = (media.currentTime / media.duration) * 100;
          if (p > currentTrackingItem.maxPercent) {
            currentTrackingItem.maxPercent = p;
          }
        };

        media.addEventListener('timeupdate', updatePercent, { passive: true });
        media.addEventListener('ended', () => {
          if (currentTrackingItem) currentTrackingItem.maxPercent = 100;
        }, { once: true });
      }
    }
  };

  window.f0ckInterestEngine = f0ckInterestEngine;

  window.addEventListener('beforeunload', f0ckInterestEngine.flushCurrentTracking);
  window.addEventListener('pagehide', f0ckInterestEngine.flushCurrentTracking);
})();

// ── Item views ────────────────────────────────────────────────────────────────────────────────
// A view counts when the item was actually seen: 3 seconds of a video or song played, or 3
// seconds on screen for anything else. Then POST /api/v2/view/<id> (routes/apiv2/index/views.rs
// decides whether it is a new one: one per viewer and item in 10 minutes, not the uploader's own, no
// bots). f0ckCountView(itemId, media) starts watching an item (again for the next item of a page
// that changes items without loading, f0ckm.js); pages with the view beacon (snippets/view-beacon.html)
// start for their item by themselves. Without JavaScript the beacon image counts the page load.
(() => {
  const NEED_MS = 3000;
  const counted = new Set();
  let stop = null;
  let watching = null; // [id, media] being watched

  // the page is still open after 3 seconds: fetch (the token in a header, an answer to read); a
  // counted view is announced as `f0ck:view-counted` ({ itemId }) for the page's view count
  const report = (id) => {
    counted.add(id);
    const csrf = window.f0ckSession?.csrf_token || document.querySelector('meta[name="csrf-token"]')?.content || '';
    const body = JSON.stringify(csrf ? { csrf_token: csrf } : {});
    fetch(`/api/v2/view/${id}`, {
      method: 'POST',
      credentials: 'same-origin',
      keepalive: true,
      headers: { 'Content-Type': 'application/json', Accept: 'application/json', ...(csrf ? { 'X-CSRF-Token': csrf } : {}) },
      body,
    })
      .then(res => res.json())
      .then(data => {
        if (data && data.counted) document.dispatchEvent(new CustomEvent('f0ck:view-counted', { detail: { itemId: id } }));
      })
      .catch(() => {
        try { navigator.sendBeacon?.(`/api/v2/view/${id}`, new Blob([body], { type: 'application/json' })); } catch { /* offline */ }
      });
  };

  window.f0ckCountView = (itemId, media) => {
    const id = parseInt(itemId, 10);
    media = media || null;
    // already watching this item on this element (a page asking twice)
    if (stop && watching && watching[0] === id && watching[1] === media) return;
    if (stop) stop();
    stop = null;
    watching = null;
    if (!id || counted.has(id)) return;
    watching = [id, media];
    let seen = 0;
    const done = () => {
      if (stop) stop();
      stop = null;
      watching = null;
      report(id);
    };
    if (media && (media instanceof HTMLVideoElement || media instanceof HTMLAudioElement)) {
      // played time: what the media advanced while playing (a seek is no playing)
      let last = null;
      const onTime = () => {
        const t = media.currentTime;
        if (last !== null && !media.paused && t > last && t - last < 2) seen += (t - last) * 1000;
        last = t;
        if (seen >= NEED_MS) done();
      };
      const onSeek = () => { last = null; };
      media.addEventListener('timeupdate', onTime);
      media.addEventListener('seeking', onSeek);
      stop = () => {
        media.removeEventListener('timeupdate', onTime);
        media.removeEventListener('seeking', onSeek);
      };
    } else {
      // on screen: the time the page is visible
      const timer = setInterval(() => {
        if (document.visibilityState === 'visible') seen += 250;
        if (seen >= NEED_MS) done();
      }, 250);
      stop = () => clearInterval(timer);
    }
  };

  // the item of the page on screen (its beacon); none: stop watching. Frontends that swap pages
  // without loading them call it for every page shown (f0ckv2).
  const fromBeacon = () => {
    const beacon = document.querySelector('img.f0ck-view-beacon[data-item-id]');
    window.f0ckCountView(beacon ? beacon.dataset.itemId : null, document.querySelector('#my-video, #f0ck-album-video'));
  };
  window.f0ckCountViewFromPage = fromBeacon;
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', fromBeacon);
  else fromBeacon();
})();

// Live countdowns (and local dates): every element with data-countdown="<unix seconds>" shows the time left
// ("6d 23h 05m 09s" ... "9s", the server renders the same), ticking every second; `countdown-soon`
// in the last minute, `f0ck:countdown-done` when it runs out. Looked up on every tick, so content swapped in later (ajax pages) ticks too.
(() => {
  const pad = (n) => String(n).padStart(2, '0');
  const text = (left) => {
    const d = Math.floor(left / 86400), h = Math.floor(left % 86400 / 3600), m = Math.floor(left % 3600 / 60), s = left % 60;
    if (d > 0) return `${d}d ${h}h ${pad(m)}m ${pad(s)}s`;
    if (h > 0) return `${h}h ${pad(m)}m ${pad(s)}s`;
    if (m > 0) return `${m}m ${pad(s)}s`;
    return `${s}s`;
  };
  // data-local-time="<unix seconds>": the date in the viewer's own time zone, into the attribute
  // data-local-time-attr names (after data-local-time-prefix); the server can only write its own zone
  const localTimes = () => {
    document.querySelectorAll('[data-local-time]').forEach((el) => {
      const at = parseInt(el.dataset.localTime, 10);
      const attr = el.dataset.localTimeAttr || 'title';
      if (!at || el.dataset.localTimeDone === String(at)) return;
      el.setAttribute(attr, (el.dataset.localTimePrefix || '') + new Date(at * 1000).toLocaleString());
      el.dataset.localTimeDone = String(at);
    });
  };
  const tick = () => {
    localTimes();
    const now = Math.floor(Date.now() / 1000);
    document.querySelectorAll('[data-countdown]').forEach((el) => {
      const at = parseInt(el.dataset.countdown, 10);
      if (!at) return;
      const left = Math.max(0, at - now);
      const t = text(left);
      if (el.textContent !== t) el.textContent = t;
      el.classList.toggle('countdown-soon', left < 60);
      // ran out while on screen: `f0ck:countdown-done` (bubbles) once, so the page can react
      // (not for one that was already at 0 when it appeared, which would just repeat)
      if (left > 0) el.dataset.countdownRunning = '1';
      else if (el.dataset.countdownRunning && el.dataset.countdownDone !== String(at)) {
        el.dataset.countdownDone = String(at);
        el.dispatchEvent(new CustomEvent('f0ck:countdown-done', { bubbles: true, detail: { at } }));
      }
    });
  };
  tick();
  setInterval(tick, 1000);
})();

// "Bad Apple!!" played with fake desktop windows over the whole page (package bad-apple-virus, from
// GitHub, copied to /s/bad-apple/ by `npm run vendor`; Esc closes it). Three ways to start it:
//  - the Konami code (↑↑↓↓←→←→BA). The player is fetched once ↑↑↓↓ has been typed; from then on the
//    keys that continue the code don't reach the site's own shortcuts (← → and a are prev/next on
//    item pages), so typing it never leaves the page;
//  - a link to #bad-apple, e.g. `[Don't click](#bad-apple)` in the MOTD (Markdown in f0ckm and w0bm;
//    f0ckMotdLinks for the frontends that show the MOTD as plain text);
//  - `[badapple]text[/badapple]` in comments (f0ckCommentFx → .cfx-badapple).
// websrv.bad_apple (snippets/f0ck-core-script.html): data-bad-apple="<theme>" on this script's tag,
// data-bad-apple-silent without sound; no attribute = switched off. While on, <html> has the class
// f0ck-bad-apple, which makes the links look clickable (comment-fx.css).
(() => {
  const tag = document.currentScript;
  const on = !!tag && tag.hasAttribute('data-bad-apple');

  // `[label](#bad-apple)` in a plain-text MOTD (f0ckv2, f0ckgle) as a link, or as its label while
  // it's switched off; `[](#bad-apple)` is just the apple (comment-fx.css). Works on the element's
  // text nodes, so the rest stays text.
  const MOTD_LINK = /\[([^\]\n]*)\]\(#bad-apple\)/g;
  window.f0ckMotdLinks = (el) => {
    if (!el) return;
    const walk = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
    const nodes = [];
    while (walk.nextNode()) if (walk.currentNode.nodeValue.includes('](#bad-apple)')) nodes.push(walk.currentNode);
    for (const node of nodes) {
      const frag = document.createDocumentFragment();
      let last = 0;
      const text = node.nodeValue;
      for (const m of text.matchAll(MOTD_LINK)) {
        frag.append(text.slice(last, m.index));
        if (on) {
          const a = document.createElement('a');
          a.href = '#bad-apple';
          a.textContent = m[1];
          frag.append(a);
        } else frag.append(m[1]);
        last = m.index + m[0].length;
      }
      frag.append(text.slice(last));
      node.replaceWith(frag);
    }
  };

  if (!on) return;
  document.documentElement.classList.add('f0ck-bad-apple');
  const options = { theme: tag.dataset.badApple || 'classic' };
  if (tag.hasAttribute('data-bad-apple-silent')) options.audio = [];
  const SEQ = ['ArrowUp', 'ArrowUp', 'ArrowDown', 'ArrowDown', 'ArrowLeft', 'ArrowRight', 'ArrowLeft', 'ArrowRight', 'b', 'a'];
  const ARMED = 4;
  let pos = 0, loading = null;
  const load = () => loading || (loading = new Promise((resolve, reject) => {
    if (window.BadApple) return resolve(window.BadApple);
    const s = document.createElement('script');
    // versioned like every other script (/s/ is cached for a day): a new player shows up at once
    s.src = '/s/bad-apple/bad-apple.js' + (tag.dataset.badAppleV ? '?v=' + encodeURIComponent(tag.dataset.badAppleV) : '');
    s.onload = () => (window.BadApple ? resolve(window.BadApple) : reject(new Error('BadApple missing')));
    s.onerror = () => reject(new Error('could not load ' + s.src));
    document.head.appendChild(s);
  }).catch((err) => { loading = null; window.f0ckDebug?.('[bad-apple]', err.message); return null; }));

  // The page's own players (the item's video/audio, Flash) pause while it plays; the ones that were
  // playing go on when it closes. Its own audio sits in a shadow root, out of reach of this query.
  const pausePage = () => {
    const paused = [...document.querySelectorAll('video, audio, f0ck-flash')].filter((m) => {
      const playing = m.localName === 'f0ck-flash' ? m.isPlaying : !m.paused && !m.ended;
      if (!playing) return false;
      try { m.pause(); return true; } catch { return false; }
    });
    return () => paused.forEach((m) => {
      if (!m.isConnected) return;
      try { m.play()?.catch?.(() => {}); } catch {}
    });
  };

  // Call it from a click or key press: the browser lets the song play then.
  const start = () => load().then((ba) => {
    if (!ba || ba.active) return;
    const resume = pausePage();
    ba.takeover({ ...options, onclose: resume });
  });

  // links and [badapple] in comments: before the page's own click handlers (comment clicks, ajax links)
  const TRIGGER = 'a[href="#bad-apple"], .cfx-badapple';
  window.addEventListener('click', (e) => {
    const el = e.target instanceof Element && e.target.closest(TRIGGER);
    if (!el || e.button !== 0) return;
    e.preventDefault();
    e.stopPropagation();
    start();
  }, true);

  window.addEventListener('keydown', (e) => {
    const t = e.target;
    if (e.ctrlKey || e.metaKey || e.altKey || window.BadApple?.active) return;
    // [badapple] is a role=button span: Enter and Space start it like a click
    if ((e.key === 'Enter' || e.key === ' ') && t instanceof Element && t.matches('.cfx-badapple')) {
      e.preventDefault();
      e.stopPropagation();
      start();
      return;
    }
    if (t && (t.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName))) { pos = 0; return; }
    const k = e.key && e.key.length === 1 ? e.key.toLowerCase() : e.key;
    if (k !== SEQ[pos]) {
      // ↑ is the only key that starts the code again: ↑↑↑↓↓… still counts
      pos = k === 'ArrowUp' ? (pos === 2 ? 2 : 1) : 0;
      return;
    }
    pos++;
    if (pos > ARMED) { e.preventDefault(); e.stopImmediatePropagation(); }
    if (pos === ARMED) load();
    if (pos === SEQ.length) {
      pos = 0;
      start();
    }
  }, true);
})();
