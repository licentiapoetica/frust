// chan frontend: the extras on top of pages that work without JavaScript.
//  - live actions: the plain forms marked .ch-ajax (favs, follow, rating, tags, report, delete,
//    lists) are sent with fetch instead; the parts of the page they change (data-ch-refresh →
//    [data-ch-live] regions) are swapped in from a fresh render of the page, so nothing reloads and
//    the markup stays the server's.
//  - the item's comments are the shared part (snippets/comments.html): /s/js/comments-shared.js,
//    loaded after this file, posts, replies, edits and keeps them live; it uses flash() from here
//  - the f0ckFrontend hooks for the shared live events (views/frontends/README.md)
//  - menus (<details>, the comments' report / delete menus too): one open at a time, closed by an
//    outside click or Escape
//  - keys: "/" focuses the search box; on an item ← → for previous / next, r for random
//  - custom emojis :name: as pictures in a user's comments (comments_user.html)
//  - videos: f0ckm's player (v0ck); Flash items: starts the Ruffle player
//  - moderators: the × on a tag removes it
//  - comment polls: voting and live redraws are f0ck-core.js' (f0ckPoll)
(() => {
  'use strict';
  let page = {};
  try { page = JSON.parse(document.getElementById('ch-data')?.textContent || '{}') || {}; } catch { page = {}; }
  const csrf = () => document.querySelector('meta[name="csrf-token"]')?.content || '';

  // ── messages ──
  const flashBox = () => document.getElementById('ch-flash');
  const flash = (message, type, link) => {
    const box = flashBox();
    if (!box) return;
    const el = document.createElement('div');
    el.className = `ch-toast ch-toast-${type || 'info'}`;
    window.f0ckFlashText(el, message, link);
    box.appendChild(el);
    setTimeout(() => el.remove(), 5000);
  };
  // the message of a form post without JavaScript (snippets/flash.html) goes too
  flashBox()?.querySelectorAll('.ch-toast').forEach(el => setTimeout(() => el.remove(), 6000));

  const shown = new Set();
  const once = (key, message, type) => {
    if (shown.has(key)) return;
    shown.add(key);
    flash(message, type);
  };

  // ── custom emojis :name: → pictures in a user's comments (comments_user.html; the item's comments
  //    do their own: comments-shared.js). The server sends them as text. Only text nodes are
  //    touched, so links and attributes stay as they are (f0ckLoadEmojis: f0ck-core.js) ──
  const EMOJI = /:([a-z0-9_-]+):/g;
  const HAS_EMOJI = /:[a-z0-9_-]+:/; // .test() on the /g one would keep its lastIndex
  const emojify = async (root) => {
    if (!root || !window.f0ckLoadEmojis) return;
    const bodies = root.matches?.('.ch-comment-body') ? [root] : [...root.querySelectorAll('.ch-comment-body')];
    if (!bodies.length) return;
    const map = await window.f0ckLoadEmojis();
    if (!map || !Object.keys(map).length) return;
    bodies.forEach(body => {
      const walker = document.createTreeWalker(body, NodeFilter.SHOW_TEXT);
      const nodes = [];
      while (walker.nextNode()) if (HAS_EMOJI.test(walker.currentNode.nodeValue)) nodes.push(walker.currentNode);
      nodes.forEach(node => {
        const text = node.nodeValue;
        const frag = document.createDocumentFragment();
        let last = 0;
        text.replace(EMOJI, (m, name, at) => {
          if (!map[name]) return m;
          frag.append(text.slice(last, at));
          const img = document.createElement('img');
          img.className = 'f0ck-emoji';
          img.src = map[name];
          img.alt = img.title = m;
          img.loading = 'lazy';
          frag.append(img);
          last = at + m.length;
          return m;
        });
        if (!last) return;
        frag.append(text.slice(last));
        node.replaceWith(frag);
      });
    });
  };
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', () => emojify(document.body));
  else emojify(document.body);
  window.addEventListener('f0ck:emojis_updated', () => emojify(document.body));

  // ── live regions: swap [data-ch-live="name"] in from a fresh render of this page ──
  const pageUrl = () => {
    const u = new URL(location.href);
    u.searchParams.delete('reply');
    // ?meta=1 reads the file's metadata (the tag suggestions): not for every refresh
    u.searchParams.delete('meta');
    u.hash = '';
    return u.toString();
  };
  let queue = Promise.resolve();
  const refresh = (names) => {
    const list = [...new Set(names)].filter(n => document.querySelector(`[data-ch-live="${n}"]`));
    if (!list.length) return queue;
    queue = queue.then(async () => {
      const res = await fetch(pageUrl(), { credentials: 'same-origin', cache: 'no-store', headers: { Accept: 'text/html' } });
      if (!res.ok) return;
      const doc = new DOMParser().parseFromString(await res.text(), 'text/html');
      list.forEach(n => {
        const cur = document.querySelector(`[data-ch-live="${n}"]`);
        const next = doc.querySelector(`[data-ch-live="${n}"]`);
        if (cur && next) {
          const el = document.importNode(next, true);
          cur.replaceWith(el);
          emojify(el);
          window.f0ckComments?.init(el);
        }
      });
    }).catch(err => console.error('[chan] refresh', err));
    return queue;
  };

  // ── forms sent with fetch: the same endpoints and fields, as JSON (they answer JSON then) ──
  const formBody = (form) => {
    const body = {};
    for (const [k, v] of new FormData(form)) {
      if (k === 'back' || v instanceof File) continue;
      if (k.endsWith('[]')) (body[k.slice(0, -2)] ||= []).push(v);
      else body[k] = v;
    }
    return body;
  };
  // body: an object (sent as JSON) or FormData (a file upload, sent as multipart)
  const send = async (url, body, method = 'POST') => {
    const multipart = body instanceof FormData;
    const res = await fetch(url, {
      method,
      credentials: 'same-origin',
      headers: multipart
        ? { Accept: 'application/json', 'X-CSRF-Token': csrf() }
        : { 'Content-Type': 'application/json', Accept: 'application/json', 'X-CSRF-Token': csrf() },
      body: multipart ? body : JSON.stringify({ ...body, csrf_token: body.csrf_token || csrf() }),
    });
    let data = {};
    try { data = await res.json(); } catch { data = { success: false, msg: `HTTP ${res.status}` }; }
    if (data.success === false || (!res.ok && data.success !== true)) throw new Error(data.msg || data.message || data.error || `HTTP ${res.status}`);
    return data;
  };

  document.addEventListener('submit', async e => {
    const form = e.target;
    if (!(form instanceof HTMLFormElement) || !form.classList.contains('ch-ajax')) return;
    e.preventDefault();
    if (form.dataset.chConfirm && !await window.f0ckAsk(form.dataset.chConfirm)) return;
    let body = formBody(form);
    // a file upload (a list's picture): the form as it is, without the no-JS return address
    if (form.enctype === 'multipart/form-data') {
      body = new FormData(form);
      body.delete('back');
    }
    const buttons = [...form.querySelectorAll('button[type="submit"]'), ...(form.id ? document.querySelectorAll(`button[form="${form.id}"]`) : [])];
    buttons.forEach(b => { b.disabled = true; });
    try {
      // getAttribute: an input named "action" (the fav form) shadows form.action
      await send(form.getAttribute('action'), body);
      if ('chGo' in form.dataset) {
        location.href = form.elements.back?.value || '/';
        return;
      }
      if (form.elements.tagname) {
        form.elements.tagname.value = '';
      }
      if ('chClose' in form.dataset) {
        form.reset();
        if (location.hash) location.hash = '_';
      }
      if ('chClear' in form.dataset) form.reset();
      // a tag suggestion that is a tag now: checked, no second click
      if ('chAdded' in form.dataset) form.classList.add('is-added');
      if (form.dataset.chOk) flash(form.dataset.chOk, 'success');
      await refresh((form.dataset.chRefresh || '').split(/\s+/).filter(Boolean));
      // a list's new picture has the same address: load it again
      if (form.dataset.chBust) {
        const v = Date.now();
        document.querySelectorAll('img[data-ch-hall-img]').forEach(img => {
          if (img.dataset.chHallImg !== form.dataset.chBust) return;
          const u = new URL(img.src, location.href);
          u.searchParams.set('v', v);
          img.src = u.href;
        });
      }
    } catch (err) {
      flash(err.message || 'Something went wrong', 'error');
      if ('chClose' in form.dataset) window.f0ckCapReset?.();
    } finally {
      buttons.forEach(b => { if (b.isConnected && !form.classList.contains('is-added')) b.disabled = false; });
    }
  });

  // a picked file is uploaded at once (without JavaScript the form's Upload button sends it)
  document.addEventListener('change', e => {
    const input = e.target;
    if (input instanceof HTMLInputElement && input.type === 'file' && 'chAutosubmit' in input.dataset && input.files?.length) {
      input.form?.requestSubmit();
    }
  });

  // Tag suggestions (Edit dialog → #meta): the server reads the file's metadata for the page's
  // ?meta=1 render (without JavaScript the link loads it); here its dialog is opened at once and
  // filled from that render. Its contents are swapped, not the dialog, so it stays :target.
  document.addEventListener('click', async e => {
    const a = e.target.closest?.('a[data-ch-meta]');
    if (!a || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    const box = document.querySelector('[data-ch-live="meta"]');
    if (!box) return;
    e.preventDefault();
    location.hash = 'meta';
    box.classList.add('ch-meta-busy');
    try {
      const u = new URL(a.href, location.href);
      u.hash = '';
      // X-Purpose: prefetch: not a view of the upload (routes/index.rs)
      const res = await fetch(u.href, { credentials: 'same-origin', cache: 'no-store', headers: { Accept: 'text/html', 'X-Purpose': 'prefetch' } });
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      const next = new DOMParser().parseFromString(await res.text(), 'text/html').querySelector('[data-ch-live="meta"]');
      const cur = document.querySelector('[data-ch-live="meta"]');
      if (next && cur) {
        cur.replaceChildren(...[...next.childNodes].map(n => document.importNode(n, true)));
      }
    } catch (err) {
      flash(`Couldn't read the metadata: ${err.message}`, 'error');
    } finally {
      document.querySelector('[data-ch-live="meta"]')?.classList.remove('ch-meta-busy');
    }
  }, true);

  window.f0ckFrontend = {
    itemId: page.itemId || null,
    // f0ck-core.js passes a type ('success', 'error', 'info'), comments-shared.js ok = true / false
    flash: (message, type, link) => flash(message, type === true ? 'success' : type === false ? 'error' : type, link),
    // plain text; `[label](#bad-apple)` becomes the link that starts Bad Apple!! (f0ck-core.js)
    motd(text) {
      document.querySelectorAll('.ch-motd').forEach(el => {
        const t = el.querySelector('.ch-motd-text');
        t.textContent = text || '';
        window.f0ckMotdLinks?.(t);
        el.hidden = !String(text || '').trim();
      });
    },
    notify() {
      flash('You have a new notification', 'info');
    },
    newItem() {
      // only on the first page of a listing, where it would show up
      if (!document.querySelector('.ch-grid') || document.querySelector('.ch-pages [rel="prev"]')) return;
      once('new', 'There are new uploads. Reload to see them.', 'info');
    },
    dmBadge() {
      const badge = document.getElementById('dm-badge');
      if (!badge) return;
      badge.textContent = String((parseInt(badge.textContent, 10) || 0) + 1);
      badge.classList.add('ch-on');
    },
    // the comments refresh themselves (comments-shared.js wraps this hook)
    reconnected() {
      if (page.itemId) refresh(['actions', 'panel']);
    },
  };
  document.querySelectorAll('.ch-motd-text').forEach(el => window.f0ckMotdLinks?.(el));

  // ── menus (also the comments' report / delete menus, which come and go with the list) ──
  const menus = () => [...document.querySelectorAll('details.ch-menu, details.cm-pop')];
  // toggle doesn't bubble: caught on the way down
  document.addEventListener('toggle', e => {
    const d = e.target;
    if (d instanceof HTMLDetailsElement && d.open && d.matches('.ch-menu, .cm-pop')) menus().forEach(o => { if (o !== d) o.open = false; });
  }, true);
  document.addEventListener('click', e => {
    menus().forEach(d => { if (d.open && !d.contains(e.target)) d.open = false; });
  });

  // ── keys ──
  const typing = t => t && (t.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName));
  document.addEventListener('keydown', e => {
    if (e.key === 'Escape') {
      menus().forEach(d => { d.open = false; });
      if (location.hash === '#meta') location.hash = 'edit';
      // a confirmation goes back to the dialog it came from (a list's delete → its Edit dialog)
      else if (/^#hall-.+-delete$/.test(location.hash)) location.hash = location.hash.slice(0, -'-delete'.length);
      else if (document.querySelector('.ch-modal:target')) location.hash = '_';
      return;
    }
    if (typing(e.target) || e.ctrlKey || e.metaKey || e.altKey) return;
    if (page.itemId && e.key === 'ArrowLeft' && page.prev) {
      document.querySelector('a[data-step="prev"]')?.click();
    } else if (page.itemId && e.key === 'ArrowRight' && page.next) {
      document.querySelector('a[data-step="next"]')?.click();
    }
  });

  // ── videos play in f0ckm's player (v0ck.js, loaded on a video's page): its controls replace the
  //    native ones (kept in the page for visitors without JavaScript), it keeps the volume and
  //    starts the video unless autoplay is off. Autonext (its settings menu, as on f0ckm): at the
  //    end go to the next upload instead of looping (v0ck turns `loop` off while it is on) ──
  const video = document.querySelector('.ch-player > video#my-video');
  if (video && window.v0ck) {
    const autonext = () => { try { return localStorage.getItem('autoplay') === 'true'; } catch { return false; } };
    if (!window.toggleAutoplay) {
      window.toggleAutoplay = () => {
        try { localStorage.setItem('autoplay', autonext() ? 'false' : 'true'); } catch { /* storage blocked */ }
        document.querySelectorAll('#toggleautoplay').forEach(el => el.classList.toggle('active', autonext()));
      };
    }
    new window.v0ck(video);
    video.addEventListener('ended', () => {
      if (autonext()) location.href = page.next || '/random';
    });
  }

  // ── Flash: the SWF plays in f0ckm's sandboxed Ruffle frame (<f0ck-flash>, /s/js/flash-embed.js,
  //    loaded by the item page); this only starts it in #ruffle-container ──
  const ruffle = document.getElementById('ruffle-container');
  if (ruffle && ruffle.dataset.swf && window.customElements?.get('f0ck-flash')) {
    const player = document.createElement('f0ck-flash');
    ruffle.appendChild(player);
    player.addEventListener('loadedmetadata', () => {
      let vol = 0.5;
      try { vol = +(localStorage.getItem('volume') ?? 0.5); } catch { /* storage blocked */ }
      player.volume = Number.isFinite(vol) ? vol : 0.5;
    });
    player.load({ url: ruffle.dataset.swf, autoplay: true, background: true }).catch(() => {
      flash('Flash playback failed', 'error');
    });
  }

  // ── /tags: "More tags" appends the next page from /api/tags (cards as snippets/tag-cards.html) ──
  document.addEventListener('click', async e => {
    const btn = e.target.closest('[data-tags-more]');
    const grid = document.getElementById('ch-tag-grid');
    if (!btn || !grid) return;
    const page = (parseInt(btn.dataset.page, 10) || 1) + 1;
    btn.disabled = true;
    try {
      const res = await (await fetch(`/api/tags?page=${page}`, { credentials: 'same-origin', headers: { Accept: 'application/json' } })).json();
      const mode = grid.dataset.mode || '0';
      (res.tags || []).forEach(tt => {
        const a = document.createElement('a');
        a.className = 'ch-card';
        a.href = `/tag/${tt.safe_tag}`;
        const img = document.createElement('span');
        img.className = 'ch-card-img';
        img.innerHTML = `<img src="/tag_image/${tt.encoded_tag}?m=${encodeURIComponent(mode)}" alt="" loading="lazy">`;
        const src = document.createElement('span');
        src.className = 'ch-card-src';
        src.textContent = `${tt.total_items || 0} uploads`;
        const title = document.createElement('span');
        title.className = 'ch-card-title';
        title.textContent = `#${tt.tag}`;
        a.append(img, src, title);
        grid.appendChild(a);
      });
      btn.dataset.page = String(page);
      if (!res.hasMore) btn.closest('.ch-more-wrap')?.remove();
    } catch {
      flash('Could not load more tags', 'error');
    } finally {
      btn.disabled = false;
    }
  });

  // ── moderators: remove a tag (DELETE has no form; the panel is refreshed in place) ──
  document.addEventListener('click', async e => {
    const btn = e.target.closest('#tags .ch-tag-del');
    if (!btn) return;
    const tag = btn.closest('[data-tag]')?.dataset.tag;
    const id = document.getElementById('tags')?.dataset.itemId;
    if (!tag || !id || !await window.f0ckAsk(`Remove the tag "${tag}"?`, { yes: 'Remove' })) return;
    btn.disabled = true;
    try {
      await send(`/api/v2/tags/${id}/${encodeURIComponent(tag)}`, {}, 'DELETE');
      await refresh(['panel']);
    } catch (err) {
      btn.disabled = false;
      flash(err.message || 'could not remove the tag', 'error');
    }
  });

  // the posting form's link to the board's rules opens them
  document.addEventListener('click', e => {
    if (e.target.closest?.('a[href="#ch-boardrules"]')) document.getElementById('ch-boardrules').open = true;
  });

  // ── "Style:": the colours change in place, the cookie remembers them (snippets/style-select.html) ──
  document.addEventListener('change', e => {
    const pick = e.target.closest?.('select[data-ch-style]');
    if (!pick) return;
    const o = pick.selectedOptions[0];
    const html = document.documentElement;
    // ("Each board's own": which one that is on this page)
    const name = o.dataset.style || o.value;
    html.dataset.style = name;
    html.classList.toggle('ch-styled', 'own' in o.dataset);
    html.classList.toggle('ch-red', name === 'yotsuba' || ('red' in html.dataset && name !== 'yotsubab'));
    const meta = document.querySelector('meta[name="theme-color"]');
    if (meta) {
      meta.dataset.light = o.dataset.bg;
      meta.dataset.dark = o.dataset.scheme === 'auto' ? '#1d1f21' : o.dataset.bg;
    }
    window.f0ckScheme?.show(o.dataset.scheme);
    fetch(`/scheme/chan?style=${encodeURIComponent(o.value)}`, { credentials: 'same-origin', headers: { Accept: 'application/json' } }).catch(() => {});
  });
})();
