/* The comment part of every frontend, with JavaScript (views/snippets/comments/section.html).
 *
 * The server renders everything (routes/comments.rs comment_section, comment_render.rs). This script
 * makes the plain forms live and keeps the part current:
 *   - every form ([data-cm-form], [data-cm-action]) is sent with fetch; afterwards the [data-cm-region]
 *     parts are swapped in from /api/comments/<item>/html (the same template). Comments that didn't
 *     change keep their element, so playing media, open menus and "show more" stay as they were.
 *   - live events (f0ckComments.live, called by f0ck-frontend.js) and a reconnect refresh it
 *   - reply in place (the form moves under the comment), quote, edit (mods), sort, captcha
 *     (f0ckCaptchaGate), attachments (/api/v2/comments/upload), custom emojis and the picker
 *     (emoji-picker.js), @mentions (mention_autocomplete.js), play times that seek the player, hover
 *     previews of >>id, Ctrl+Enter, a character counter, danmaku (danmaku.js, when the page has it).
 * Frontends only style the cm-* classes; hooks they may set on window.f0ckFrontend: flash(msg, type),
 * seek(seconds), commentPosted(comment).
 */
(() => {
  if (window.f0ckComments) return;

  const fe = () => window.f0ckFrontend || {};
  const say = (msg, ok) => {
    if (!msg) return;
    // the same type words as f0ck-core.js / flashMessage
    if (typeof fe().flash === 'function') return fe().flash(msg, ok ? 'success' : 'error');
    if (typeof window.flashMessage === 'function') return window.flashMessage(msg, ok ? 'success' : 'error');
    if (!ok) window.alert(msg);
  };
  const roots = () => [...document.querySelectorAll('[data-cm]')];
  const rootOf = (el) => el && el.closest('[data-cm]');
  const csrf = (root) => root?.querySelector('input[name="csrf_token"]')?.value
    || document.querySelector('meta[name="csrf-token"]')?.content || '';

  // ── Sending ──────────────────────────────────────────────────────────────────────────────────
  const formObject = (form) => {
    const o = {};
    new FormData(form).forEach((v, k) => {
      if (v instanceof File) return;
      if (k in o) o[k] = [].concat(o[k], v); else o[k] = v;
    });
    return o;
  };
  const send = async (url, body, token) => {
    const r = await fetch(url, {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'Content-Type': 'application/json', Accept: 'application/json', 'X-Requested-With': 'XMLHttpRequest', 'X-CSRF-Token': token || '' },
      body: JSON.stringify(body),
    });
    let data = {};
    try { data = await r.json(); } catch (_) { /* not JSON */ }
    return { ok: r.ok && data.success !== false, status: r.status, data };
  };
  const failMsg = (res) => res.data?.msg || res.data?.message || res.data?.error || `Failed (${res.status})`;

  // ── Refreshing ───────────────────────────────────────────────────────────────────────────────
  const busy = new WeakMap();
  const refresh = async (root, focusId) => {
    if (!root) return;
    // one refresh at a time; one more after it if asked meanwhile (keeping a comment to go to)
    const running = busy.get(root);
    if (running) { busy.set(root, { again: true, focus: focusId || running.focus }); return; }
    busy.set(root, { again: false, focus: null });
    try {
      const q = new URLSearchParams({ csort: root.dataset.sort || '', back: root.dataset.back || location.pathname });
      const r = await fetch(`/api/comments/${root.dataset.itemId}/html?${q}`, { credentials: 'same-origin', headers: { 'X-Requested-With': 'XMLHttpRequest' } });
      if (!r.ok) return;
      const doc = new DOMParser().parseFromString(await r.text(), 'text/html');
      const fresh = doc.querySelector('[data-cm]');
      if (!fresh) return;
      swapRegions(root, fresh);
      decorate(root);
      // for a frontend that shows something of it elsewhere (w0bm: the count)
      root.dispatchEvent(new CustomEvent('f0ck:comments', { bubbles: true, detail: { count: Number(root.querySelector('.cm-count')?.textContent.replace(/\D/g, '') || 0) } }));
      if (focusId) highlight(root, focusId, true);
    } catch (_) { /* offline: the next event tries again */ } finally {
      const { again, focus } = busy.get(root) || {};
      busy.delete(root);
      if (again) refresh(root, focus);
    }
  };

  // keep the element of a comment that didn't change (its media, open menus, edit form). Compared as
  // the server sent it (stamped before the page touches it: times ticking, emojis as pictures); the
  // time's wording and the image captcha in the report menu change on every render and don't count
  const sig = (a) => {
    const meta = a.querySelector('.cm-meta')?.cloneNode(true);
    meta?.querySelectorAll('.cm-time').forEach((t) => { t.textContent = ''; });
    const actions = a.querySelector('.cm-actions')?.cloneNode(true);
    actions?.querySelectorAll('.cm-imgcap').forEach((c) => c.remove());
    return `${a.className.replace(/\bcm-(flash|editing|target)\b/g, '')}|${meta?.textContent}|${a.querySelector('.cm-text')?.innerHTML}|${a.querySelector('.cm-poll')?.innerHTML || ''}|${actions?.innerHTML}`;
  };
  const stamp = (scope) => scope.querySelectorAll('.cm-comment').forEach((a) => { if (!a.dataset.cmSig) a.dataset.cmSig = sig(a); });
  const swapRegions = (root, fresh) => {
    const home = parkForm(root);
    fresh.querySelectorAll('[data-cm-region]').forEach((nr) => {
      const name = nr.dataset.cmRegion;
      const old = root.querySelector(`[data-cm-region="${name}"]`);
      if (!old) return;
      // the region element itself stays: it may be the box that scrolls (w0bm's sidebar), and a new
      // one would start at the top again; where it is scrolled to is read before anything moves
      const top = old.scrollTop;
      const kept = new Map();
      old.querySelectorAll('.cm-comment').forEach((a) => kept.set(a.id, a));
      const region = document.adoptNode(nr);
      stamp(region);
      region.querySelectorAll('.cm-comment').forEach((a) => {
        const o = kept.get(a.id);
        if (o && (o.dataset.cmSig === a.dataset.cmSig || o.classList.contains('cm-editing'))) a.replaceWith(o);
      });
      [...old.attributes].forEach((at) => { if (!region.hasAttribute(at.name)) old.removeAttribute(at.name); });
      [...region.attributes].forEach((at) => old.setAttribute(at.name, at.value));
      old.replaceChildren(...region.childNodes);
      if (old.scrollTop !== top) old.scrollTop = top;
    });
    root.dataset.sort = fresh.dataset.sort || root.dataset.sort;
    // the post form appears / goes when the thread gets locked or unlocked
    const f = fresh.querySelector('[data-cm-form]');
    const mine = root.querySelector('[data-cm-form]');
    if (!f !== !mine) {
      const notice = root.querySelector('.cm-login, .cm-notice');
      if (mine && !f) {
        const n = fresh.querySelector('.cm-login, .cm-notice');
        mine.replaceWith(document.adoptNode(n || document.createElement('span')));
      } else if (f && notice) {
        notice.replaceWith(document.adoptNode(f));
        setupForm(root.querySelector('[data-cm-form]'));
      }
    }
    unparkForm(root, home);
  };

  // ── Reply in place ───────────────────────────────────────────────────────────────────────────
  const parkForm = (root) => {
    const form = root.querySelector('[data-cm-form]');
    const at = form?.dataset.cmReplyAt;
    if (!form || !at) return null;
    const mark = root.querySelector('.cm-form-home');
    if (mark) mark.replaceWith(form);
    return at;
  };
  const unparkForm = (root, at) => {
    const form = root.querySelector('[data-cm-form]');
    const target = at && root.querySelector(`#c${at}`);
    if (!form) return;
    if (!target) return cancelReply(form);
    placeForm(root, form, target);
  };
  const placeForm = (root, form, article) => {
    if (!root.querySelector('.cm-form-home')) {
      const mark = document.createElement('span');
      mark.className = 'cm-form-home';
      mark.hidden = true;
      form.before(mark);
    }
    article.after(form);
    form.classList.add('cm-form-inline');
  };
  const reply = (root, id) => {
    const form = root.querySelector('[data-cm-form]');
    const article = root.querySelector(`#c${id}`);
    if (!form || !article) return false;
    form.elements.parent_id.value = id;
    form.dataset.cmReplyAt = id;
    const bar = form.querySelector('.cm-replying');
    if (bar) {
      bar.hidden = false;
      const link = bar.querySelector('.cm-replying-to');
      if (link) { link.href = `#c${id}`; link.textContent = `#${id}`; }
    }
    placeForm(root, form, article);
    const ta = form.elements.content;
    ta.focus();
    ta.scrollIntoView({ block: 'nearest', behavior: 'smooth' });
    return true;
  };
  const cancelReply = (form) => {
    if (!form) return;
    form.elements.parent_id.value = '';
    delete form.dataset.cmReplyAt;
    const bar = form.querySelector('.cm-replying');
    if (bar) bar.hidden = true;
    const root = rootOf(form);
    const mark = root?.querySelector('.cm-form-home');
    if (mark) { mark.replaceWith(form); }
    form.classList.remove('cm-form-inline');
  };

  const quote = (root, id) => {
    const article = root.querySelector(`#c${id}`);
    const form = root.querySelector('[data-cm-form]');
    if (!article || !form) return;
    const text = (article.querySelector('.cm-text')?.innerText || '').trim().split('\n').filter((l) => l.trim()).slice(0, 6);
    const ta = form.elements.content;
    const block = `>>${id}\n${text.map((l) => `>${l.replace(/^>+/, '')}`).join('\n')}\n`;
    const at = ta.selectionStart ?? ta.value.length;
    const before = ta.value.slice(0, at);
    ta.value = before + (before && !before.endsWith('\n') ? '\n' : '') + block + ta.value.slice(at);
    ta.dispatchEvent(new Event('input', { bubbles: true }));
    ta.focus();
  };

  const highlight = (root, id, scroll) => {
    const a = (root || document).querySelector(`#c${id}`);
    if (!a) return false;
    a.closest('details:not([open])')?.setAttribute('open', '');
    a.classList.remove('cm-flash');
    void a.offsetWidth;
    a.classList.add('cm-flash');
    if (scroll) a.scrollIntoView({ block: 'center', behavior: 'smooth' });
    return true;
  };

  // ── The post form ────────────────────────────────────────────────────────────────────────────
  const staged = new WeakMap(); // form → [{ file, spoiler, url }]
  const setupForm = (form) => {
    if (!form || form.dataset.cmReady) return;
    form.dataset.cmReady = '1';
    const ta = form.elements.content;
    const counter = form.querySelector('.cm-counter');
    const count = () => {
      if (!counter) return;
      // quoted lines don't count, as on the server
      const n = ta.value.split('\n').filter((l) => !l.startsWith('>')).join('\n').length;
      counter.textContent = `${n} / ${counter.dataset.max}`;
      counter.classList.toggle('cm-over', n > +counter.dataset.max);
    };
    ta.addEventListener('input', count);
    count();
    ta.addEventListener('keydown', (e) => {
      if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) { e.preventDefault(); form.requestSubmit(); }
      if (e.key === 'Escape' && form.dataset.cmReplyAt) cancelReply(form);
    });
    window.MentionAutocomplete?.attach?.(ta);
    // emoji picker (emoji-picker.js, when the page loads it)
    const btn = form.querySelector('.cm-emoji-btn');
    const box = form.querySelector('.cm-emoji-box');
    if (btn && box) {
      // attached now, or on the first click if emoji-picker.js came later (a frontend's page swap)
      let picker = null;
      const attach = () => (picker ||= window.f0ckEmojiPicker?.attach ? window.f0ckEmojiPicker.attach({ textarea: ta, trigger: btn, box }) : null);
      if (!attach()) {
        const late = () => { if (attach()) { btn.removeEventListener('click', late); picker.toggle?.(); } };
        btn.addEventListener('click', late);
      }
    }
    // attachments
    const input = form.querySelector('.cm-file-input');
    if (input) {
      staged.set(form, []);
      input.addEventListener('change', () => {
        const list = staged.get(form);
        const max = +(form.dataset.maxFiles || 5);
        for (const f of input.files) {
          if (list.length >= max) { say(`At most ${max} files.`, false); break; }
          list.push({ file: f, spoiler: false, url: URL.createObjectURL(f) });
        }
        input.value = '';
        drawFiles(form);
      });
    }
  };
  const drawFiles = (form) => {
    const box = form.querySelector('.cm-files');
    const list = staged.get(form) || [];
    if (!box) return;
    box.hidden = list.length === 0;
    box.replaceChildren(...list.map((s, i) => {
      const el = document.createElement('div');
      el.className = `cm-file${s.spoiler ? ' cm-file-spoiler' : ''}`;
      const kind = s.file.type.split('/')[0];
      const prev = kind === 'image' ? Object.assign(document.createElement('img'), { src: s.url, alt: '' })
        : kind === 'video' ? Object.assign(document.createElement('video'), { src: s.url, muted: true })
          : Object.assign(document.createElement('span'), { textContent: s.file.name });
      const spoil = Object.assign(document.createElement('button'), { type: 'button', className: 'cm-file-spoil', textContent: s.spoiler ? 'spoiler ✓' : 'spoiler' });
      spoil.addEventListener('click', () => { s.spoiler = !s.spoiler; drawFiles(form); });
      const rm = Object.assign(document.createElement('button'), { type: 'button', className: 'cm-file-remove', textContent: '×', title: 'Remove' });
      rm.addEventListener('click', () => { URL.revokeObjectURL(s.url); list.splice(i, 1); drawFiles(form); });
      el.append(prev, spoil, rm);
      return el;
    }));
  };
  const uploadFiles = async (form, token) => {
    const list = staged.get(form) || [];
    if (!list.length) return { ids: [], spoilers: [] };
    const fd = new FormData();
    list.forEach((s) => fd.append('files', s.file, s.file.name));
    const r = await fetch('/api/v2/comments/upload', { method: 'POST', credentials: 'same-origin', headers: { 'X-CSRF-Token': token }, body: fd });
    let d = {};
    try { d = await r.json(); } catch (_) { /* not JSON */ }
    if (!r.ok || !d.success) throw new Error(d.msg || d.message || `Upload failed (${r.status})`);
    const ids = []; const spoilers = [];
    (d.files || []).forEach((f, i) => {
      ids.push(f.id);
      if (list[i]?.spoiler) spoilers.push(`[spoiler]/media/${f.dest}${f.converted_gif ? '#gif' : ''}[/spoiler]`);
    });
    return { ids, spoilers };
  };
  const videoTime = () => {
    const v = document.querySelector('.v0ck video, #my-video, video[data-cm-player]');
    return v && v.currentTime > 0 ? v.currentTime : null;
  };

  const postComment = async (form) => {
    const root = rootOf(form);
    const ta = form.elements.content;
    const submit = form.querySelector('.cm-submit');
    const hasPoll = !!form.querySelector('[name="poll_question"]')?.value.trim();
    if (!ta.value.trim() && !hasPoll && !(staged.get(form) || []).length) { ta.focus(); return; }
    if (submit) submit.disabled = true;
    form.classList.add('cm-sending');
    try {
      if (window.f0ckCaptchaGate) {
        try { await window.f0ckCaptchaGate('comment'); } catch (_) { return; }
      }
      const token = csrf(root);
      const body = formObject(form);
      delete body.back;
      const files = await uploadFiles(form, token);
      if (files.spoilers.length) body.content = [body.content, ...files.spoilers].filter(Boolean).join('\n');
      if (files.ids.length) body.file_ids = files.ids.join(',');
      const vt = videoTime();
      if (vt != null) body.video_time = vt;
      const res = await send('/api/comments', body, token);
      if (!res.ok) {
        if (res.data?.captcha_required && window.f0ckCaptchaGate) {
          try { await window.f0ckCaptchaGate(res.data.captcha_required); return postComment(form); } catch (_) { return; }
        }
        say(failMsg(res), false);
        return;
      }
      const c = res.data.comment || {};
      (staged.get(form) || []).forEach((s) => URL.revokeObjectURL(s.url));
      staged.set(form, []);
      drawFiles(form);
      form.reset();
      form.querySelector('details[open]')?.removeAttribute('open');
      cancelReply(form);
      ta.dispatchEvent(new Event('input'));
      window.dispatchEvent(new CustomEvent('f0ck:commentPosted', { detail: c }));
      fe().commentPosted?.(c);
      if (c.content && window.danmakuInstance?.fire) window.danmakuInstance.fire(c.content, c.display_name || c.username, c.username_color);
      await refresh(root, c.id);
    } catch (e) {
      say(e.message || 'Failed', false);
    } finally {
      if (submit) submit.disabled = false;
      form.classList.remove('cm-sending');
    }
  };

  const action = async (form) => {
    const root = rootOf(form);
    // a plain yes / no (ModAction.confirm takes a callback, not a promise, and needs f0ckm's dialog,
    // which the alternative frontends don't have)
    if (form.dataset.cmConfirm && !window.confirm(form.dataset.cmConfirm)) return;
    const btn = form.querySelector('[type="submit"]');
    if (btn) btn.disabled = true;
    try {
      const res = await send(form.getAttribute('action'), formObject(form), csrf(root));
      // a Cap token works once (the report menu's captcha)
      if (form.querySelector('cap-widget')) window.f0ckCapReset?.(form);
      if (!res.ok) { say(failMsg(res), false); return; }
      form.closest('.cm-pop')?.removeAttribute('open');
      if (form.dataset.cmDone === 'report') say(res.data.msg || 'Thanks, the moderators will look at it.', true);
      form.closest('.cm-comment')?.classList.remove('cm-editing');
      await refresh(root);
    } finally {
      if (btn) btn.disabled = false;
    }
  };

  // the small menus (report, delete with a reason): one open at a time, closed by a click elsewhere or Escape
  const closePops = (except) => document.querySelectorAll('[data-cm] .cm-pop[open]').forEach((d) => { if (d !== except) d.removeAttribute('open'); });
  document.addEventListener('click', (e) => { if (!e.target.closest?.('.cm-pop')) closePops(); else closePops(e.target.closest('.cm-pop')); });
  document.addEventListener('keydown', (e) => { if (e.key === 'Escape') closePops(); });

  // the report menu's captcha (reports need a Cap token when the captcha is on): loaded when it opens
  const loadScript = (src) => new Promise((ok, fail) => {
    const sc = document.createElement('script');
    sc.src = src;
    sc.onload = ok;
    sc.onerror = fail;
    document.head.append(sc);
  });
  document.addEventListener('toggle', async (e) => {
    const d = e.target;
    if (!d.matches?.('[data-cm] .cm-report[open]')) return;
    const form = d.querySelector('form');
    const tpl = form?.querySelector('template.cap-on-demand');
    if (!tpl) return;
    try {
      if (!window.f0ckCapShow) await loadScript(tpl.dataset.configSrc);
      if (!window.customElements.get('cap-widget')) await loadScript(tpl.dataset.widgetSrc);
      window.f0ckCapShow(form);
    } catch (_) { /* no captcha: the server says so */ }
  }, true);

  // ── Clicks and submits (delegated, so swapped-in parts work too) ──────────────────────────────
  document.addEventListener('submit', (e) => {
    const form = e.target;
    if (!rootOf(form) || !(form.matches('[data-cm-form]') || form.matches('[data-cm-action]'))) return;
    e.preventDefault();
    if (form.matches('[data-cm-form]')) postComment(form); else action(form);
  });

  document.addEventListener('click', (e) => {
    const t = e.target.closest('a, button');
    if (!t) return;
    const root = rootOf(t);
    if (t.matches('[data-cm-reply]') && root) {
      if (reply(root, t.dataset.cmReply)) e.preventDefault();
    } else if (t.matches('[data-cm-reply-cancel]')) {
      e.preventDefault();
      cancelReply(t.closest('form'));
    } else if (t.matches('[data-cm-quote]') && root) {
      e.preventDefault();
      quote(root, t.dataset.cmQuote);
    } else if (t.matches('[data-cm-edit]') && root) {
      e.preventDefault();
      const a = root.querySelector(`#c${t.dataset.cmEdit}`);
      a?.classList.add('cm-editing');
      a?.querySelector('.cm-edit textarea')?.focus();
    } else if (t.matches('.cm-edit-cancel') && root) {
      e.preventDefault();
      t.closest('.cm-comment')?.classList.remove('cm-editing');
    } else if (t.matches('.cm-poll-btn') && root) {
      // the poll fields from the tool row (poll_in_tools): their <details> opened / closed
      const d = t.closest('form')?.querySelector('.poll-builder-nojs');
      if (!d) return;
      d.open = !d.open;
      if (d.open) d.querySelector('[name="poll_question"]')?.focus();
    } else if (t.matches('[data-cm-sort]') && root) {
      e.preventDefault();
      root.dataset.sort = t.dataset.cmSort;
      refresh(root);
    } else if (t.matches('a.comment-context-link[data-id], a.cm-id')) {
      const id = t.dataset.id || t.getAttribute('href').slice(2);
      if (highlight(root || document, id, true)) { e.preventDefault(); history.replaceState(null, '', `#c${id}`); }
    } else if (t.matches('a.comment-timestamp[data-time]')) {
      e.preventDefault();
      seek(+t.dataset.time);
    }
  });

  const seek = (secs) => {
    if (typeof fe().seek === 'function') return fe().seek(secs);
    const v = document.querySelector('.v0ck video, #my-video, video[data-cm-player]')
      || [...document.querySelectorAll('video, audio')].find((m) => !m.closest('[data-cm]'));
    if (!v) return;
    v.currentTime = secs;
    v.play?.().catch(() => {});
    v.scrollIntoView?.({ block: 'nearest', behavior: 'smooth' });
  };

  // ── Hover previews of >>id ───────────────────────────────────────────────────────────────────
  let pop = null; let popTimer = 0;
  const hidePop = () => { clearTimeout(popTimer); pop?.remove(); pop = null; };
  document.addEventListener('mouseover', (e) => {
    const link = e.target.closest?.('a.comment-context-link[data-id]');
    if (!link || link.closest('.cm-preview')) return;
    clearTimeout(popTimer);
    popTimer = setTimeout(() => {
      const src = document.querySelector(`[data-cm] #c${link.dataset.id}`);
      if (!src) return;
      hidePop();
      pop = document.createElement('div');
      pop.className = 'cm-preview';
      const clone = src.cloneNode(true);
      clone.removeAttribute('id');
      clone.querySelectorAll('.cm-actions, .cm-edit, form, details, .cm-more-toggle, .cm-more').forEach((n) => n.remove());
      clone.querySelector('.cm-long')?.classList.remove('cm-long');
      pop.append(clone);
      // next to the link; CSS places it (.cm-preview-above / -below, from where the link sits)
      const r = link.getBoundingClientRect();
      pop.classList.add(r.top > window.innerHeight / 2 ? 'cm-preview-above' : 'cm-preview-below');
      pop.classList.toggle('cm-preview-right', r.left > window.innerWidth / 2);
      link.after(pop);
    }, 150);
  });
  document.addEventListener('mouseout', (e) => {
    if (e.target.closest?.('a.comment-context-link[data-id]')) hidePop();
  });
  window.addEventListener('scroll', hidePop, { passive: true });

  // ── Emojis, times ────────────────────────────────────────────────────────────────────────────
  const emojify = async (root) => {
    const texts = [...root.querySelectorAll('.cm-text')].filter((t) => /:[a-z0-9_-]+:/.test(t.textContent));
    if (!texts.length || !window.f0ckLoadEmojis) return;
    const map = await window.f0ckLoadEmojis();
    const quoteEmojis = window.f0ckSession?.quote_emojis === true;
    texts.forEach((t) => {
      const walk = document.createTreeWalker(t, NodeFilter.SHOW_TEXT, {
        acceptNode: (n) => (n.parentElement.closest('code, pre, a') || (!quoteEmojis && n.parentElement.closest('.greentext'))
          ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT),
      });
      const nodes = [];
      while (walk.nextNode()) if (/:[a-z0-9_-]+:/.test(walk.currentNode.nodeValue)) nodes.push(walk.currentNode);
      nodes.forEach((n) => {
        const parts = n.nodeValue.split(/(:[a-z0-9_-]+:)/);
        if (!parts.some((p) => map[p.slice(1, -1)] && /^:.+:$/.test(p))) return;
        const frag = document.createDocumentFragment();
        parts.forEach((p) => {
          const url = /^:.+:$/.test(p) && map[p.slice(1, -1)];
          if (!url) { frag.append(p); return; }
          const isVideo = /\.(webm|mp4)$/i.test(url);
          const el = document.createElement(isVideo ? 'video' : 'img');
          Object.assign(el, isVideo ? { src: url, muted: true, loop: true, autoplay: true, playsInline: true } : { src: url, alt: p, loading: 'lazy' });
          el.className = 'f0ck-emoji';
          el.title = p;
          frag.append(el);
        });
        n.replaceWith(frag);
      });
    });
  };
  window.addEventListener('f0ck:emojis_updated', () => roots().forEach((r) => refresh(r)));

  const tickTimes = () => {
    if (!window.f0ckTimeAgo) return;
    document.querySelectorAll('[data-cm] .cm-time[data-iso]').forEach((t) => {
      const d = new Date(t.dataset.iso);
      if (!Number.isNaN(+d)) t.textContent = window.f0ckTimeAgo(d);
    });
  };
  setInterval(tickTimes, 60000);

  // ── Danmaku (comments flying over the video; danmaku.js) ──────────────────────────────────────
  const danmaku = async (root) => {
    if (typeof window.Danmaku === 'undefined' || root.dataset.cmDanmaku) return;
    const player = document.querySelector('.v0ck') || document.getElementById('ruffle-container') || document.querySelector('[data-cm-danmaku-player]');
    if (!player) return;
    root.dataset.cmDanmaku = '1';
    let media = player.querySelector('video, audio');
    if (!media && typeof window.SyntheticClock !== 'undefined') media = new window.SyntheticClock();
    if (!media) return;
    if (window.danmakuInstance && window.danmakuInstance.player !== player) { window.danmakuInstance.destroy(); window.danmakuInstance = null; }
    window.danmakuInstance ||= new window.Danmaku(player, media);
    try {
      const d = await (await fetch(`/api/comments/${root.dataset.itemId}`, { credentials: 'same-origin' })).json();
      const load = () => window.danmakuInstance?.load(d.comments || []);
      if (!media.duration || Number.isFinite(media.duration)) load(); else media.addEventListener('loadedmetadata', load, { once: true });
    } catch (_) { /* no danmaku */ }
  };

  // ── Set up and live updates ──────────────────────────────────────────────────────────────────
  const decorate = (root) => {
    emojify(root);
    tickTimes();
    setupForm(root.querySelector('[data-cm-form]'));
  };
  const init = (scope = document) => {
    (scope.matches?.('[data-cm]') ? [scope] : [...scope.querySelectorAll('[data-cm]')]).forEach((root) => {
      if (root.dataset.cmInit) return;
      root.dataset.cmInit = '1';
      const saved = localStorage.getItem('cm-sort');
      stamp(root);
      decorate(root);
      danmaku(root);
      const m = location.hash.match(/^#c(\d+)$/);
      if (m) setTimeout(() => highlight(root, m[1], true), 50);
      if (saved && saved !== root.dataset.sort && root.querySelector('[data-cm-sort]')) { root.dataset.sort = saved; refresh(root); }
    });
  };
  document.addEventListener('click', (e) => {
    const s = e.target.closest?.('[data-cm-sort]');
    if (s) localStorage.setItem('cm-sort', s.dataset.cmSort);
  }, true);

  const timers = new WeakMap();
  const live = (d) => {
    if (!d || d.type === 'poll' || d.type === 'poll_deleted') return; // f0ck-core.js (f0ckPoll)
    roots().filter((r) => String(r.dataset.itemId) === String(d.item_id)).forEach((root) => {
      if (d.type === 'comment' && d.username && window.danmakuInstance?.fire && d.username !== window.f0ckSession?.user) {
        window.danmakuInstance.fire(d.body || d.content || '', d.display_name || d.username, d.username_color);
      }
      clearTimeout(timers.get(root));
      timers.set(root, setTimeout(() => refresh(root), 250));
    });
  };
  // live events come in through f0ck-frontend.js (the alternative frontends; f0ckm has its comments.js), which calls
  // f0ckComments.live(data) and, after a dropped socket, f0ckComments.refresh()

  window.f0ckComments = { init, refresh: (root) => (root ? refresh(root) : roots().forEach((r) => refresh(r))), live, reply, highlight };
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', () => init()); else init();
  // pages swapped in without a reload: the frontends call init() from their page set-up (or send f0ck:contentLoaded)
  document.addEventListener('f0ck:contentLoaded', () => init());
})();
