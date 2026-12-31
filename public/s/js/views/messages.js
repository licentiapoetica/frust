/**
 * views/messages.js: the messages page (views/snippets/messages/page.html), in every frontend.
 *
 * The page is rendered by the server; this decrypts it, keeps it live and builds the same markup for
 * what comes later. Keys and encryption: window.DMSystem (messages.js). Looks: classes and `hidden`
 * only, /s/css/dm.css.
 *
 * It runs again on every visit (pages change in place), so everything hangs on the page's own root,
 * and what has to listen on window / document goes when that root has left the page (`on`, `every`).
 *
 * Files travel in the message text as [attachment:ID:base64(name):mime:size]; a reply starts with
 * the quoted lines "> @name: text".
 */
(() => {
  'use strict';

  const MAX_FILE = 50 * 1024 * 1024;
  const MEDIA = /^(image|video|audio)\//;
  const GROUP_MS = 5 * 60 * 1000;
  const LATER_MS = 3 * 24 * 3600 * 1000;
  const FILE_RX = /\[attachment:(\d+):([A-Za-z0-9+/=]+):([^:\]]+):(\d+)\]/g;
  const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

  // kept over visits: unsent text per member, decrypted previews, the list's scroll position
  const kept = (window.__f0ckDm ||= { drafts: new Map(), previews: new Map(), items: new Map(), listTop: 0 });

  // ── Text of a message ───────────────────────────────────────────────────────────────────────
  const files = (text) => [...String(text || '').matchAll(FILE_RX)].map((m) => {
    let name = m[2];
    try { name = new TextDecoder().decode(Uint8Array.from(atob(m[2]), (c) => c.charCodeAt(0))); } catch { /* as it is */ }
    return { raw: m[0], id: Number(m[1]), name, mime: m[3], size: Number(m[4]) };
  });
  const withoutFiles = (text) => String(text || '').replace(FILE_RX, '').trim();
  const fileTag = (id, file) => {
    let bytes = '';
    for (const b of new TextEncoder().encode(file.name)) bytes += String.fromCharCode(b);
    return `[attachment:${id}:${btoa(bytes)}:${file.type || 'application/octet-stream'}:${file.size}]`;
  };
  // one line for the list and the reply bar: no quotes, no markup, nothing a spoiler hides
  const oneLine = (text, fileWord) => {
    const names = files(text).map((f) => `${fileWord}: ${f.name}`);
    const plain = withoutFiles(text)
      .replace(/\[(spoiler|blur)\][\s\S]*?\[\/\1\]/gi, '▒▒▒')
      .split('\n').filter((l) => !/^\s*>(?!>\d)/.test(l)).join(' ')
      .replace(/\s+/g, ' ').trim();
    return [plain, ...names].filter(Boolean).join(' · ').slice(0, 160);
  };

  const markup = (text) => {
    const plaintext = withoutFiles(text);
    if (!plaintext) return '';
    if (typeof marked === 'undefined' || plaintext.length > 50000) return esc(plaintext).replace(/\n/g, '<br>');
    try {
        // 1. Pre-normalize: If the line is JUST a YouTube URL, wrap it in a markdown link
        let normalized = plaintext.split('\n').map(line => {
            const trimmed = line.trim();
            const ytMatch = trimmed.match(/^https?:\/\/(?:www\.)?(?:youtube\.com\/watch\?(?:[^\s<"]*&)?v=|youtu\.be\/)([a-zA-Z0-9_\-]{11})[^\s<"]*$/);
            if (ytMatch) return `[${trimmed}](${trimmed})`;
            return line;
        }).join('\n');

        // 2. Initial escaping using native method. Restore > for markdown markers.
        let escaped = esc(normalized).replace(/&gt;/g, ">");

        // 3. Mentions
        const mentionRegex = /(?<!\[)@([a-zA-Z0-9_\-\.]+)(?!\])|\[@([^\]]+)\]\(\/user\/([^)]+)\)|\[@([^\]]+)\]/g;
        const renderer = new marked.Renderer();

        // 4. Link renderer
        renderer.link = function (href, title, text) {
            if (typeof href === 'object' && href !== null) {
                title = href.title; text = (href.text ?? text) || ''; href = href.href;
            }
            if (!href) return text || '';
            const titleAttr = title ? ` title="${title}"` : '';
            const isExternal = href.startsWith('http://') || href.startsWith('https://') || href.startsWith('//');
            let isSameSite = false;

            // Marked greedy autolink fix for spoiler brackets appended to URLs
            let extraSuffix = '';
            const lowerHref = href.toLowerCase();
            if (lowerHref.endsWith('%5b/spoiler%5d')) {
                href = href.substring(0, href.length - 14);
                text = text.replace(/\[\/spoiler\]/ig, '');
                extraSuffix = '[/spoiler]';
            } else if (lowerHref.endsWith('[/spoiler]')) {
                href = href.substring(0, href.length - 10);
                text = text.replace(/\[\/spoiler\]/ig, '');
                extraSuffix = '[/spoiler]';
            }

            // Links to this site become /path (f0ck-core.js)
            const site = window.f0ckSiteLink(href, text);
            href = site.href;
            isSameSite = site.internal;
            const displayText = site.text;

            const isMention = href.startsWith('/user/') && text.startsWith('@');
            if (isExternal && !isSameSite) {
                return `<a href="${href}"${titleAttr} target="_blank" rel="noopener noreferrer">${displayText}<i class="fa-solid fa-arrow-up-right-from-square external-link-icon"></i></a>${extraSuffix}`;
            }
            return `<a href="${href}"${titleAttr}${isMention ? ' class="mention"' : ''}>${displayText}</a>${extraSuffix}`;
        };

        // 5. Blockquote
        renderer.blockquote = function (quote) {
            let text = (typeof quote === 'string') ? quote : (quote.text || '');
            text = text.replace(/<p>|<\/p>/g, '');
            return text.split('\n').map(line => {
                if (!line.trim()) return '';
                return `<span class="greentext">&gt;${line}</span>`;
            }).join('\n');
        };

        // 6. Line-by-line rendering to avoid paragraph collapsing and recursion
        const renderedLines = escaped.split('\n').map(line => {
            const trimmed = line.trimStart();
            if (trimmed.startsWith('>') && !trimmed.match(/^>>\d+/)) {
                const quoteContent = line.substring(line.indexOf('>') + 1);
                return `<span class="greentext">&gt;${quoteContent}</span>`;
            }

            // Per-line limit
            if (line.length > 10000) return line;
            if (!line.trim()) return '&nbsp;';

            const mentionStore = [];
            let processedLine = line.replace(mentionRegex, (match, g1, g2, g3, g4) => {
                const user = g1 || g2 || g4;
                const html = `<a href="/user/${encodeURIComponent(user)}" class="mention">@${user}</a>`;
                const idx = mentionStore.length;
                mentionStore.push(html);
                return `\x02MNT${idx}\x03`;
            });

            const escapedSiteHost = window.location.host.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
            const rawVideoRegex = new RegExp(`(?<![\\(\\[])((?:(?:https?:\\/\\/|\\/\\/)?${escapedSiteHost}|(?=\\/[a-zA-Z0-9_\\-]))(?:\\/[^\\s\\[\\]\\(\\)]+\\.(?:mp4|webm|ogv|mov)(?:\\?[^\\s\\[\\]\\(\\)]+)?))`, 'gi');
            processedLine = processedLine.replace(rawVideoRegex, (match, url) => {
                let fullUrl = url;
                if (!url.startsWith('http') && !url.startsWith('//') && !url.startsWith('/')) fullUrl = '//' + url;
                return `[video](${fullUrl})`;
            });

            const escapedAsterisks = processedLine.replace(/\*/g, '\\*');
            let rendered = marked.parseInline ? marked.parseInline(escapedAsterisks, { renderer: renderer }) : marked.parse(escapedAsterisks, { renderer: renderer }).replace(/<p>|<\/p>/g, '');

            // Restore Mentions
            rendered = rendered.replace(/\x02MNT(\d+)\x03/g, (_, i) => mentionStore[+i]);

            return rendered;
        });

        let html = renderedLines.join('\n');

        // Handle spoilers [spoiler]text[/spoiler] (supports nesting)
        let lastHtml;
        let iterations = 0;
        const spoilerRegex = /\[spoiler\]((?:(?!\[spoiler\])[\s\S])*?)\[\/spoiler\]/gi;
        do {
            lastHtml = html;
            html = html.replace(spoilerRegex, (match, content) => {
                return `<span class="spoiler">${content}</span>`;
            });
            iterations++;
        } while (html !== lastHtml && iterations < 10);

        // Handle blur [blur]text[/blur] (supports nesting)
        const blurRegex = /\[blur\]((?:(?!\[blur\])[\s\S])*?)\[\/blur\]/gi;
        iterations = 0;
        do {
            lastHtml = html;
            html = html.replace(blurRegex, (match, content) => {
                return `<span class="blur-text">${content}</span>`;
            });
            iterations++;
        } while (html !== lastHtml && iterations < 10);

        // 7. YouTube embed logic
        const ytEmbedRegex = /(?:<p>)?\s*<a\s+[^>]*href="https?:\/\/(?:www\.)?(?:youtube\.com\/watch\?(?:[^"]*&(?:amp;)?)?v=|youtu\.be\/)([a-zA-Z0-9_\-]{11})[^"]*"[^>]*>([\s\S]*?)<\/a>\s*(?:<\/p>)?/gi;
        html = html.replace(ytEmbedRegex, (match, videoId) => {
            return `<span class="yt-embed-wrap"><iframe src="https://www.youtube.com/embed/${videoId}" frameborder="0" allow="accelerometer; autoplay; clipboard-write; encrypted-media; gyroscope; picture-in-picture" allowfullscreen referrerpolicy="strict-origin-when-cross-origin"></iframe></span>`;
        });

        // 7.5 Vocaroo embed logic
        const vocarooEmbedRegex = /(?:<p>)?\s*<a\s+[^>]*href="https?:\/\/(?:www\.)?(?:voca\.ro|vocaroo\.com)\/([a-zA-Z0-9_-]+)[^"]*"[^>]*>([\s\S]*?)<\/a>\s*(?:<\/p>)?/gi;
        html = html.replace(vocarooEmbedRegex, (match, vocarooId) => {
            if (['upload', 'contact', 'privacy', 'tos', 'about'].includes(vocarooId.toLowerCase())) return match;
            return `<span class="vocaroo-embed-wrap"><iframe src="https://vocaroo.com/embed/${vocarooId}?autoplay=0" width="300" height="60" frameborder="0" allow="autoplay"></iframe></span>`;
        });

        // 8. Same-site video embed logic
        const escapedSiteHost = window.location.host.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
        const mediaDomainOrRelative = `(?:(?:https?:\\/\\/|\\/\\/)?${escapedSiteHost}|(?=\\/[a-zA-Z0-9_\\-]))`;
        const videoEmbedRegex = new RegExp(`(?:<p>)?\\s*<a\\s+[^>]*href="(${mediaDomainOrRelative}(?:\\/[^\\s\\[\\]\\(\\)]+\\.(?:mp4|webm|ogv|mov)))"[^>]*>([\\s\\S]*?)<\\/a>\\s*(?:<\\/p>)?`, 'gi');
        html = html.replace(videoEmbedRegex, (match, url) => {
            return `<span class="video-embed-wrap"><video src="${url}" controls loop muted playsinline preload="metadata"></video></span>`;
        });

        return window.Sanitizer?.clean ? Sanitizer.clean(html) : html;
    } catch (e) {
      console.error('[DM] render:', e);
      return esc(plaintext).replace(/\n/g, '<br>');
    }
  };
  // Text (not markup) with the custom emojis in it as pictures
  const withEmojis = (text, emojis) => {
    const t = document.createElement('template');
    t.innerHTML = window.f0ckEmojify(esc(text), emojis);
    t.content.querySelectorAll('img.f0ck-emoji').forEach((img) => {
      img.classList.add('emoji'); // in a line of text, and not a picture to open (f0ckm.css, f0ckm.js)
      if (!/\.webm(?:$|\?)/i.test(img.getAttribute('src'))) return;
      const v = document.createElement('video');
      Object.assign(v, { src: img.getAttribute('src'), className: 'f0ck-emoji emoji', autoplay: true, loop: true, muted: true, playsInline: true, title: img.title });
      img.replaceWith(v);
    });
    return t.content;
  };
  // (braille art is set aside around the renderer, where braille-art.js is loaded)
  const render = (text, emojis) => {
    const html = window.f0ckBrailleArt ? window.f0ckBrailleArt(text, markup) : markup(text);
    const box = document.createElement('div');
    box.innerHTML = html;
    if (emojis && window.f0ckEmojify) {
      const walk = document.createTreeWalker(box, NodeFilter.SHOW_TEXT);
      const nodes = [];
      while (walk.nextNode()) if (/:[a-z0-9_-]+:/.test(walk.currentNode.data)) nodes.push(walk.currentNode);
      for (const n of nodes) n.replaceWith(withEmojis(n.data, emojis));
    }
    return box.childNodes;
  };

  const el = (tag, cls, text) => {
    const n = document.createElement(tag);
    if (cls) n.className = cls;
    if (text != null) n.textContent = text;
    return n;
  };
  const icon = (name) => el('i', `fa-solid fa-${name}`);
  const button = (cls, text, click) => {
    const b = el('button', cls, text);
    b.type = 'button';
    if (click) b.addEventListener('click', click);
    return b;
  };
  const iconButton = (name, title, click, cls = 'dm-icon-btn') => {
    const b = button(cls, null, click);
    b.title = title;
    b.setAttribute('aria-label', title);
    b.append(icon(name));
    return b;
  };
  const bytes = (n) => (n < 1024 ? `${n} B` : n < 1048576 ? `${(n / 1024).toFixed(1)} KB` : `${(n / 1048576).toFixed(1)} MB`);
  const flash = (msg, type = 'error') => (window.showFlash || window.f0ckFrontend?.flash || console.warn)(msg, type);

  // ── The page ────────────────────────────────────────────────────────────────────────────────
  const start = (app) => {
    const dm = window.DMSystem;
    const T = JSON.parse(document.getElementById('messages-data').textContent);
    const say = (key, vars = {}) => T[key].replace(/\{(\w+)\}/g, (m, k) => vars[k] ?? m);
    const me = Number(app.dataset.me);
    const lang = (() => { const l = window.f0ckI18n?.lang; try { return l && Intl.DateTimeFormat.supportedLocalesOf(l).length ? l : undefined; } catch { return undefined; } })();
    const $ = (sel) => app.querySelector(sel);

    const gone = [];
    const left = () => {
      if (app.isConnected) return false;
      gone.splice(0).forEach((f) => f());
      return true;
    };
    const on = (target, type, fn, opts) => {
      const h = (e) => { if (!left()) fn(e); };
      target.addEventListener(type, h, opts);
      gone.push(() => target.removeEventListener(type, h, opts));
    };
    const every = (ms, fn) => {
      const t = setInterval(() => { if (!left()) fn(); }, ms);
      gone.push(() => clearInterval(t));
    };

    const thread = $('#dm-thread');
    const other = thread ? { id: Number(thread.dataset.otherId), name: thread.dataset.otherName } : null;
    let emojis = null;

    // ── Dialogs (inside the page's root: the frontends' own styles don't reach them there) ──
    const dialog = (heading, text) => {
      app.querySelector('dialog.dm-dialog')?.remove();
      const d = el('dialog', 'dm-dialog');
      const close = () => { if (d.open) d.close(); d.remove(); };
      d.append(iconButton('xmark', T.cancel, close, 'dm-icon-btn dm-dialog-x'), el('h2', '', heading), el('p', 'dm-dialog-text', text));
      d.addEventListener('cancel', (e) => { e.preventDefault(); close(); });
      d.addEventListener('mousedown', (e) => { if (e.target === d) close(); });
      // the page's keyboard shortcuts stay out of it
      ['keydown', 'keyup', 'keypress'].forEach((t) => d.addEventListener(t, (e) => e.stopPropagation()));
      app.append(d);
      const problem = el('p', 'dm-dialog-problem');
      problem.setAttribute('role', 'alert');
      return { d, close, problem, show: () => d.showModal() };
    };
    const busy = async (btn, problem, job) => {
      btn.disabled = true;
      problem.textContent = '';
      try { await job(); } catch (e) {
        console.warn('[DM]', e);
        problem.textContent = T.failed;
      } finally { btn.disabled = false; }
    };

    // `then`: where to go afterwards (the key dialog)
    const wordsDialog = async (then = null) => {
      let words;
      try { words = await dm.makeWords(); } catch { flash(T.failed); return; }
      const { d, close, problem, show } = dialog(T.words_title, dm.ways?.words ? `${T.words_text} ${T.words_replace}` : T.words_text);
      const list = el('ol', 'dm-words');
      words.forEach((w) => list.append(el('li', '', w)));
      const copy = button('dm-btn', T.words_copy, () => navigator.clipboard?.writeText(words.join(' ')).then(() => { copy.textContent = T.copied; }).catch(() => {}));
      const done = button('dm-btn dm-btn-main', T.words_ack, () => busy(done, problem, async () => {
        await dm.saveWords(words);
        close();
        showBar();
        then?.();
      }));
      const row = el('div', 'dm-dialog-buttons');
      row.append(copy, done);
      d.append(list, problem, row);
      show();
    };

    const unlockDialog = () => {
      const { d, close, problem, show } = dialog(T.restore_title, T.restore_text);
      const form = el('form', 'dm-unlock');
      const field = el('textarea', 'dm-input dm-unlock-words');
      field.rows = 3;
      field.setAttribute('aria-label', T.restore_text);
      Object.entries({ autocomplete: 'off', autocapitalize: 'none', autocorrect: 'off', spellcheck: 'false' }).forEach(([k, v]) => field.setAttribute(k, v));
      const go = el('button', 'dm-btn dm-btn-main', T.restore_btn);
      go.type = 'submit';
      const over = button('dm-btn dm-btn-danger', T.start_over, () => { close(); startOver(); });
      const row = el('div', 'dm-dialog-buttons');
      row.append(over, go);
      form.append(field, problem, row);
      field.addEventListener('keydown', (e) => { if (e.key === 'Enter') { e.preventDefault(); form.requestSubmit(); } });
      form.addEventListener('submit', (e) => {
        e.preventDefault();
        // numbers from a copied list ("1. word") are left out
        const words = field.value.toLowerCase().split(/[\s,;.]+/).filter((w) => w && !/^\d+$/.test(w));
        if (words.length !== dm.WORDS) { problem.textContent = T.restore_all; return; }
        busy(go, problem, async () => {
          if (!await dm.recover(words)) { problem.textContent = T.restore_wrong; return; }
          close();
          await unlocked();
        });
      });
      d.append(form);
      show();
      field.focus();
    };

    // One of the account's passkeys, in place of the words
    const withPasskey = async (btn, job, then) => {
      btn.disabled = true;
      try {
        await job();
        await then();
      } catch (e) {
        if (!e.cancelled) console.warn('[DM] passkey:', e);
        // (one that can't isn't offered again: is there another?)
        flash(e.cancelled ? T.passkey_none : e.unable ? (dm.passkey.canSave ? T.passkey_other : T.passkey_unable) : e.message || T.failed);
        if (e.unable) showBar();
      } finally { btn.disabled = false; }
    };
    const passkeyUnlock = (cls = 'dm-btn dm-btn-main') => {
      const b = button(cls, T.passkey_unlock, () => withPasskey(b, dm.passkey.unlock, unlocked));
      return b;
    };
    const passkeySave = () => {
      const b = button('dm-btn dm-btn-main', T.passkey_save, () => withPasskey(b, () => dm.passkey.save(), async () => {
        flash(T.passkey_saved, 'success');
        await showBar();
      }));
      return b;
    };
    const lockedText = () => {
      if (!dm.ways?.passkeys.length) return T.locked;
      if (dm.passkey.canUnlock) return dm.ways.words ? T.locked_both : T.locked_passkey;
      return dm.ways.words ? T.locked : T.locked_not_here;
    };

    const startOver = async () => {
      const ok = await window.f0ckAsk(T.start_over_ask, { yes: T.start_over, no: T.cancel, run: () => dm.startOver().catch(() => { throw new Error(T.failed); }) });
      if (!ok) return;
      await unlocked();
      wordsDialog();
    };

    const keysDialog = async () => {
      if (dm.status === 'locked' && !dm.ways?.words) { bar.querySelector('button')?.focus(); return; }
      if (dm.status === 'locked' || dm.status === 'elsewhere') { unlockDialog(); return; }
      if (dm.status !== 'ready') { flash(dm.crypto ? T.failed : T.no_crypto); return; }
      await dm.readWays().catch(() => {}); // passkeys may have come and gone in the settings
      if (!dm.ways) { flash(T.failed); return; }
      const { d, close, problem, show } = dialog(T.keys_title, T.keys_text);
      const list = el('ul', 'dm-ways');
      const way = (sign, name, state, on, btn) => {
        const li = el('li', on ? 'is-on' : '');
        const body = el('div', 'dm-way-body');
        body.append(el('b', '', name), el('span', '', state));
        li.append(icon(sign), body);
        if (btn) li.append(btn);
        return li;
      };
      const draw = () => {
        const { words } = dm.ways;
        const rows = [
          way('display', T.keys_here, T.keys_here_on, true),
          way('list-ol', T.keys_words, words ? T.keys_on : T.keys_off, words, button('dm-btn', words ? T.words_new : T.words_get, () => wordsDialog(keysDialog))),
        ];
        dm.passkey.list.forEach((c) => {
          const name = c.name || 'Passkey';
          const full = c.provider && c.provider !== 'Undisclosed' && !name.toLowerCase().includes(c.provider.toLowerCase()) ? `${name} (${c.provider})` : name;
          let btn = null;
          if (c.state !== 'on' && dm.passkey.canAsk) {
            btn = button('dm-btn', c.state === 'unable' ? T.retry : T.keys_set_up, async () => {
              btn.disabled = true;
              problem.textContent = '';
              try { await dm.passkey.save(c.id); } catch (e) {
                if (!e.cancelled) console.warn('[DM] passkey:', e);
                problem.textContent = e.unable ? say('keys_tried', { name: full }) : e.cancelled ? T.passkey_none : T.failed;
              }
              if (left() || !d.isConnected) return;
              draw();
              showBar();
            });
          }
          rows.push(way('fingerprint', full, { on: T.keys_on, off: T.keys_off, unable: T.keys_unable }[c.state], c.state === 'on', btn));
        });
        list.replaceChildren(...rows);
      };
      draw();
      const foot = el('div', 'dm-ways-foot');
      const settings = el('a', '', T.keys_settings);
      settings.href = '/settings#passkeys';
      foot.append(settings, button('dm-link', T.start_over, () => { close(); startOver(); }));
      d.append(list, problem, foot);
      show();
    };
    $('.dm-keys-btn')?.addEventListener('click', keysDialog);
    // nothing to manage where messages aren't encrypted
    if (dm.plain && dm.status !== 'locked') $('.dm-keys-btn').hidden = true;

    // ── The bar above the thread: what's wrong with the key, or the reminder to save the words ──
    const bar = $('#dm-bar');
    const laterKey = `f0ck_dm_later:${me}`;
    const showBar = async () => {
      let text = '';
      let warn = true;
      let buttons = [];
      if (dm.status === 'locked') {
        const { words } = dm.ways || { words: true };
        text = lockedText();
        if (!words) buttons.push(button('dm-btn', T.start_over, startOver));
        else buttons.push(button(dm.passkey.canUnlock ? 'dm-btn' : 'dm-btn dm-btn-main', T.locked_btn, unlockDialog));
        if (dm.passkey.canUnlock) buttons.push(passkeyUnlock());
      } else if (dm.status === 'elsewhere' && !dm.plain) {
        text = T.elsewhere;
        buttons = [button('dm-btn', T.start_over, startOver), button('dm-btn dm-btn-main', T.locked_btn, unlockDialog)];
      } else if (dm.status !== 'ready' && !dm.plain) {
        text = dm.crypto ? T.failed : T.no_crypto;
      } else if (dm.status === 'ready' && !dm.plain) {
        let until = 0;
        try { until = Number(localStorage.getItem(laterKey)) || 0; } catch { /* ignore */ }
        if (Date.now() > until && convos.length && !await dm.hasBackup()) {
          warn = false;
          const { canSave } = dm.passkey;
          text = canSave ? T.backup_both : T.backup;
          buttons = [button('dm-btn', T.later, () => {
            try { localStorage.setItem(laterKey, String(Date.now() + LATER_MS)); } catch { /* ignore */ }
            bar.hidden = true;
          }), button(canSave ? 'dm-btn' : 'dm-btn dm-btn-main', T.words_get, () => wordsDialog())];
          if (canSave) buttons.push(passkeySave());
        }
      }
      const row = el('div', 'dm-bar-buttons');
      row.append(...buttons);
      bar.replaceChildren(el('p', '', text), row);
      bar.classList.toggle('is-warning', warn);
      bar.hidden = !text;
      app.classList.toggle('has-bar', !!text);
    };
    // the key is there now: everything again
    const unlocked = async () => {
      kept.previews.clear();
      await Promise.all([loadList(), thread && loadThread()]);
      await showBar();
      setComposer();
    };

    // ── The conversations ───────────────────────────────────────────────────────────────────
    const list = $('#dm-inbox-list');
    const find = $('.dm-find-input');
    let convos = [];
    let members = []; // of the search, without a conversation yet

    const avatar = (who) => {
      const img = el('img', 'dm-avatar');
      img.src = who.avatar_file ? `/a/${who.avatar_file}` : (who.avatar_thumb || '/a/default.png');
      img.alt = '';
      img.dataset.on = 'error:img-fallback';
      img.dataset.fallback = '/a/default.png';
      return img;
    };
    // ── From one conversation to another: only the right side changes ────────────────────────
    // A copy of the app with the other right side starts over; this one is off the page then, so its
    // listeners and timers go (left()).
    const here = location.pathname;
    const swap = (main, find_) => {
      const next = app.cloneNode(true);
      // the pictures themselves, not copies: those would load again
      const pics = app.querySelectorAll('.dm-side .dm-avatar');
      next.querySelectorAll('.dm-side .dm-avatar').forEach((copy, i) => copy.replaceWith(pics[i]));
      delete next.dataset.running;
      next.classList.toggle('dm-has-thread', !main.querySelector('.dm-nothing') || !!main.querySelector('.dm-back-btn'));
      main.querySelector('#dm-bar').replaceWith(next.querySelector('#dm-bar')); // stays until it is known again
      next.querySelector('.dm-main').replaceWith(main);
      next.querySelector('.dm-find-input').value = find_;
      app.replaceWith(next);
      left();
      kept.checked = true;
      window.initMessagesPage();
    };
    const showList = (find_ = '') => {
      const main = el('section', 'dm-main');
      const nothing = el('div', 'dm-nothing');
      const place = el('div');
      place.id = 'dm-bar';
      nothing.append(icon('envelope'), el('p', '', T.pick));
      main.append(place, nothing);
      swap(main, find_);
    };
    let going = 0;
    const go = async (path, push = true) => {
      const run = ++going;
      if (/^\/messages\/?$/.test(path)) {
        if (push) history.pushState({}, '', path);
        showList();
        return;
      }
      // the row lights up right away
      list.querySelectorAll('.dm-convo').forEach((c) => c.classList.toggle('is-open', new URL(c.querySelector('a').href).pathname === path));
      let main = null;
      try {
        const res = await fetch(path, { credentials: 'same-origin', headers: { Accept: 'text/html' } });
        main = new DOMParser().parseFromString(await res.text(), 'text/html').querySelector('#dm-app .dm-main');
      } catch { /* below */ }
      if (run !== going || left()) return;
      if (!main) { location.href = path; return; } // signed out, say
      document.adoptNode(main);
      // with its picture, unless that takes too long
      const pic = main.querySelector('.dm-head .dm-avatar');
      if (pic) await Promise.race([pic.decode().catch(() => {}), new Promise((ok) => setTimeout(ok, 400))]);
      if (run !== going || left()) return;
      if (push) history.pushState({}, '', path);
      swap(main, '');
    };
    app.addEventListener('click', (e) => {
      const a = e.target.closest('a.dm-convo-link, a.dm-back-btn');
      if (!a || e.button || e.ctrlKey || e.metaKey || e.shiftKey || e.altKey) return;
      e.preventDefault();
      e.stopPropagation();
      const path = new URL(a.href).pathname;
      if (path !== here) go(path);
      else if (going) { going++; drawList(); } // back to the one that is still open
    });
    // Back and forward between them
    on(window, 'popstate', () => {
      const path = location.pathname;
      if (path === here || !/^\/messages(\/|$)/.test(path)) return;
      go(path, false);
    });
    // the open one was closed
    const leave = () => {
      kept.drafts.delete(other.id);
      history.replaceState({}, '', '/messages');
      showList(find.value);
    };
    const row = (c) => {
      const unread = Number(c.unread_count) || 0;
      const box = el('div', `dm-convo${unread ? ' is-unread' : ''}${other?.id === c.user_id ? ' is-open' : ''}`);
      box.dataset.userId = c.user_id ?? '';
      const link = el('a', 'dm-convo-link');
      link.href = `/messages/${encodeURIComponent(c.username.toLowerCase())}`;
      const pic = el('span', `dm-avatar-wrap${c.online ? ' is-online' : ''}`);
      // drawn again: the row keeps its picture, a new one would flash
      const img = avatar(c);
      const old = c.user_id ? list.querySelector(`.dm-convo[data-user-id="${c.user_id}"] .dm-avatar`) : null;
      pic.append(old?.getAttribute('src') === img.getAttribute('src') ? old : img);
      const body = el('span', 'dm-convo-body');
      const top = el('span', 'dm-convo-top');
      const name = el('span', 'dm-convo-name', c.display_name || c.username);
      if (c.username_color) { name.classList.add('dm-colored'); name.style.setProperty('--dm-user-color', c.username_color); }
      top.append(name);
      const bottom = el('span', 'dm-convo-bottom');
      body.append(top);
      if (c.last_id) {
        // no <time>: a click on one copies the page's address (f0ckm.js)
        const time = el('span', 'dm-convo-time timeago', window.f0ckTimeAgo(c.last_message_at));
        time.dataset.iso = c.last_message_at;
        top.append(time);
        const p = c.preview;
        const text = p == null ? T.locked_preview : `${c.last_sender_id === me ? `${T.you}: ` : ''}${p}`;
        const preview = el('span', `dm-convo-preview${p == null ? ' is-locked' : ''}`);
        preview.append(emojis && window.f0ckEmojify ? withEmojis(text, emojis) : text);
        bottom.append(preview);
        if (unread) bottom.append(el('span', 'dm-convo-badge', unread > 99 ? '99+' : unread));
        body.append(bottom);
      }
      link.append(pic, body);
      box.append(link);
      if (c.last_id) {
        const close = el('div', 'dm-convo-close');
        close.append(iconButton('xmark', T.close, async () => {
          if (!await window.f0ckAsk(say('close_ask', { name: c.display_name || c.username }), { yes: T.close, no: T.cancel })) return;
          const r = await dm.api('POST', `/api/dm/conversation/${c.user_id}/delete`).catch(() => ({}));
          if (!r.success) { flash(r.msg || T.failed); return; }
          convos = convos.filter((x) => x !== c);
          drawList();
          if (other?.id === c.user_id && !left()) leave();
        }));
        box.append(close);
      }
      return box;
    };
    const drawList = () => {
      const q = find.value.trim().toLowerCase().replace(/^@/, '');
      const hit = convos.filter((c) => !q || `${c.username} ${c.display_name || ''}`.toLowerCase().includes(q));
      const extra = q ? members.filter((m) => !convos.some((c) => c.username === m.username)) : [];
      const top = list.scrollTop;
      list.replaceChildren(...hit.map(row));
      if (extra.length) list.append(...(T.new_with ? [el('p', 'dm-list-head', T.new_with)] : []), ...extra.map(row));
      if (!hit.length && !extra.length) list.append(el('p', 'dm-hint', q ? T.none_match : T.none));
      list.scrollTop = top;
    };
    const readPreviews = () => Promise.all(convos.map(async (c) => {
      const key = `${c.last_id}:${c.last_edited_at || ''}`;
      if (!kept.previews.has(key)) {
        const text = await dm.decrypt(c.user_id, { ciphertext: c.last_ciphertext, iv: c.last_iv });
        if (text != null) kept.previews.set(key, oneLine(text, T.file) || '…');
      }
      c.preview = kept.previews.get(key) ?? null;
    }));
    let listRun = 0;
    const loadList = async () => {
      const run = ++listRun;
      const r = await dm.api('GET', '/api/dm/conversations').catch(() => ({}));
      if (!r.success || run !== listRun || left()) return;
      convos = r.conversations;
      if (other && !document.hidden) convos.forEach((c) => { if (c.user_id === other.id) c.unread_count = 0; });
      await readPreviews();
      if (!emojis && convos.some((c) => /:[a-z0-9_-]+:/.test(c.preview || ''))) emojis = await window.f0ckLoadEmojis?.();
      if (run === listRun && !left()) drawList();
    };
    let listTimer = 0;
    const listSoon = () => { clearTimeout(listTimer); listTimer = setTimeout(loadList, 150); };

    // the field filters the conversations and finds people to write to (all members with the permission
    // find_members, else those of closed conversations)
    let findTimer = 0;
    find.addEventListener('input', () => {
      clearTimeout(findTimer);
      const q = find.value.trim().replace(/^@/, '');
      members = [];
      drawList();
      if (!q) return;
      findTimer = setTimeout(async () => {
        const r = await dm.api('GET', `/api/dm/people?q=${encodeURIComponent(q)}`).catch(() => ({}));
        if (find.value.trim().replace(/^@/, '') !== q) return;
        members = r.people || [];
        drawList();
      }, 200);
    });
    find.addEventListener('keydown', (e) => { if (e.key === 'Escape') { find.value = ''; members = []; drawList(); } });
    find.form.addEventListener('submit', (e) => {
      e.preventDefault();
      list.querySelector('.dm-convo-link')?.click();
    });
    list.scrollTop = kept.listTop;
    list.addEventListener('scroll', () => { kept.listTop = list.scrollTop; }, { passive: true });

    // ── The open conversation ───────────────────────────────────────────────────────────────
    const input = $('#dm-input');
    const form = $('#dm-send-form');
    const newest = $('#dm-newest');
    const messages = new Map(); // id -> message (with .text: decrypted, null when unreadable)
    const column = el('div', 'dm-messages');
    let olderBtn = null;
    let hasMore = false;
    let stick = true; // at the bottom, and staying there
    let lastTop = 0;
    let unseen = 0;
    let firstNew = 0; // where the "New" line goes
    let setComposer = () => {};
    let loadThread = null;
    let reply = null;
    const sending = []; // messages on their way, in order

    const toBottom = () => { thread.scrollTop = thread.scrollHeight; lastTop = thread.scrollTop; };

    // Files: pictures, videos and sounds show in place, once they come into view
    const SHOWN = /^(?:image\/(?:png|jpe?g|gif|webp|avif|bmp)|video\/[\w.+-]+|audio\/[\w.+-]+)$/i;
    const fetchFile = async (f) => {
      const res = await fetch(`/api/dm/attachment/${f.id}`, { credentials: 'same-origin' });
      if (!res.ok) throw new Error(String(res.status));
      const data = await dm.openFile(other.id, res.headers.get('X-DM-IV') || '', await res.arrayBuffer());
      if (!data) throw new Error('unreadable');
      // the type is the sender's word: anything a browser could run stays a plain download
      return URL.createObjectURL(new Blob([data], { type: SHOWN.test(f.mime) ? f.mime : 'application/octet-stream' }));
    };
    const saveAs = (url, name) => { const a = el('a'); a.href = url; a.download = name; a.click(); };
    const viewer = (url, name) => {
      if (window.openImageModal) { window.openImageModal(url); return; } // the site's own, where there is one
      const d = el('dialog', 'dm-viewer');
      const img = el('img');
      img.src = url;
      img.alt = name;
      const close = () => { d.close(); d.remove(); };
      d.append(img);
      d.addEventListener('click', close);
      d.addEventListener('cancel', (e) => { e.preventDefault(); close(); });
      d.addEventListener('keydown', (e) => e.stopPropagation());
      app.append(d);
      d.showModal();
    };
    const near = thread && new IntersectionObserver((entries) => entries.forEach((e) => {
      if (!e.isIntersecting) return;
      near.unobserve(e.target);
      e.target._show?.();
    }), { root: thread, rootMargin: '300px' });
    if (near) gone.push(() => near.disconnect());

    const fileBox = (f) => {
      const box = el('div', 'dm-file');
      const card = button('dm-file-card');
      const label = el('span', 'dm-file-name', f.name);
      const kind = MEDIA.exec(f.mime)?.[1];
      card.append(icon({ image: 'image', video: 'film', audio: 'music' }[kind] || 'file'), label, el('span', 'dm-file-size', bytes(f.size)));
      box.append(card);
      if (!f.id) { card.disabled = true; return box; } // still on its way
      const broken = () => { card.disabled = true; box.classList.add('is-gone'); label.textContent = `${f.name}: ${T.gone}`; };
      if (!SHOWN.test(f.mime)) {
        card.title = T.download;
        card.addEventListener('click', () => fetchFile(f).then((url) => { saveAs(url, f.name); setTimeout(() => URL.revokeObjectURL(url), 60000); }).catch(broken));
        return box;
      }
      box.classList.add('is-loading');
      card.disabled = true;
      box._show = async () => {
        let url;
        try { url = await fetchFile(f); } catch { box.classList.remove('is-loading'); broken(); return; }
        if (left() || !box.isConnected) { URL.revokeObjectURL(url); return; }
        gone.push(() => URL.revokeObjectURL(url));
        const media = el(kind === 'image' ? 'img' : kind, 'dm-file-media');
        media.src = url;
        if (kind === 'image') { media.alt = f.name; media.addEventListener('click', (e) => { e.stopPropagation(); viewer(url, f.name); }); } else { media.controls = true; media.preload = 'metadata'; }
        media.addEventListener('error', () => { media.remove(); card.hidden = false; card.disabled = false; }, { once: true });
        card.addEventListener('click', () => saveAs(url, f.name));
        card.hidden = true;
        box.classList.remove('is-loading');
        box.classList.add('is-media');
        box.append(media, iconButton('download', `${T.download}: ${f.name}`, () => saveAs(url, f.name), 'dm-icon-btn dm-file-save'));
      };
      return box;
    };

    // Links to posts of this site get a card
    const postCards = (text) => {
      const site = location.origin.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
      const rx = new RegExp(`(?<![\\w/])(?:${site})?/(\\d+)(?=[\\s,!?"')\\]<]|$)`, 'g');
      return [...new Set([...text.matchAll(rx)].map((m) => m[1]))].slice(0, 5).map((id) => {
        const box = el('a', 'dm-post is-loading');
        box.href = `/${id}`;
        const pic = el('span', 'dm-post-pic');
        const info = el('span', 'dm-post-info');
        info.append(el('b', '', `#${id}`));
        box.append(pic, info);
        box._show = async () => {
          if (!kept.items.has(id)) {
            const r = await dm.api('GET', `/api/v2/item/${id}`).catch(() => ({}));
            const meta = r.success && r.rows ? await dm.api('GET', `/api/v2/scroller/meta?ids=${id}`).catch(() => ({})) : {};
            kept.items.set(id, r.success && r.rows ? { item: r.rows, comments: meta[id]?.comment_count || 0 } : null);
          }
          const had = kept.items.get(id);
          if (!had) { box.remove(); return; }
          const img = el('img');
          img.src = window.f0ckThumb(had.item);
          img.alt = '';
          img.dataset.on = 'error:hide';
          pic.append(img);
          const kind = { video: 'film', audio: 'music', image: 'image' }[String(had.item.mime).split('/')[0]];
          if (kind) pic.append(icon(kind));
          const by = el('span', '', ` ${had.item.username || ''}`);
          by.prepend(icon('user'));
          const n = el('span', '', ` ${had.comments}`);
          n.prepend(icon('comment'));
          info.append(by, n);
          box.classList.remove('is-loading');
        };
        return box;
      });
    };

    const clock = (iso) => new Date(iso).toLocaleTimeString(lang, { hour: '2-digit', minute: '2-digit' });
    const dayOf = (iso) => { const d = new Date(iso); return `${d.getFullYear()}-${d.getMonth()}-${d.getDate()}`; };
    const dayName = (iso) => {
      const now = new Date();
      if (dayOf(iso) === dayOf(now)) return T.today;
      now.setDate(now.getDate() - 1);
      if (dayOf(iso) === dayOf(now)) return T.yesterday;
      const d = new Date(iso);
      return d.toLocaleDateString(lang, { weekday: 'long', day: 'numeric', month: 'long', ...(d.getFullYear() === new Date().getFullYear() ? {} : { year: 'numeric' }) });
    };

    const fill = (m) => {
      const node = m.node;
      const bubble = el('div', 'dm-bubble comment-content');
      if (m.text == null) bubble.append(el('span', 'dm-unreadable', dm.status === 'ready' || dm.plain ? T.unreadable : T.locked_preview));
      else {
        bubble.append(...render(m.text, emojis));
        const boxes = [...(m.uploads || []).map((f) => fileBox({ name: f.name, mime: '', size: f.size })), ...files(m.text).map(fileBox), ...postCards(m.text)];
        bubble.append(...boxes);
        boxes.forEach((b) => { if (b._show) near.observe(b); });
        if (bubble.querySelector('iframe')) node.classList.add('has-embed');
      }
      const meta = el('div', 'dm-meta');
      const tools = el('div', 'dm-tools');
      if (m.state) {
        meta.append(el('span', m.state === 'failed' ? 'dm-failed' : '', m.state === 'failed' ? `${T.not_sent}${m.why ? `: ${m.why}` : ''}` : m.state));
        if (m.state === 'failed') meta.append(button('dm-link', T.retry, () => { m.state = T.sending; fill(m); pump(); }), button('dm-link', T.discard, () => drop(m)));
      } else {
        const time = el('time', '', clock(m.created_at));
        time.title = window.f0ckFormatDateFull(m.created_at);
        meta.append(time);
        if (m.edited_at) meta.append(el('span', '', T.edited));
        if (m.sender_id === me) meta.append(el('span', 'dm-read', T.read));
        if (m.text != null) {
          tools.append(iconButton('reply', T.reply, () => setReply(m)));
          if (withoutFiles(m.text)) tools.append(iconButton('copy', T.copy, () => navigator.clipboard?.writeText(withoutFiles(m.text)).then(() => flash(T.copied, 'success')).catch(() => {})));
        }
        if (m.sender_id === me) {
          if (m.text != null) tools.append(iconButton('pen', T.edit, () => edit(m)));
          tools.append(iconButton('trash', T.delete, () => remove(m)));
        }
      }
      node.replaceChildren(bubble, meta, tools);
    };
    const build = (m) => {
      m.node = el('article', `dm-msg ${m.sender_id === me ? 'is-mine' : 'is-theirs'}`);
      m.node.dataset.id = m.id ?? '';
      m.node.tabIndex = -1;
      // touch screens have no hover: a tap shows the message's buttons
      m.node.addEventListener('click', (e) => {
        if (e.target.closest('a, button, video, audio, img, textarea, iframe, .spoiler, .blur-text')) return;
        column.querySelectorAll('.is-picked').forEach((n) => { if (n !== m.node) n.classList.remove('is-picked'); });
        m.node.classList.toggle('is-picked');
      });
      fill(m);
    };
    // Everything between the messages: days, the "New" line, which belong together, the last one read
    const arrange = () => {
      column.querySelectorAll('.dm-day, .dm-new-line, .dm-hint').forEach((n) => n.remove());
      const all = [...messages.values(), ...sending];
      let before = null;
      let lastRead = null;
      all.forEach((m, i) => {
        const next = all[i + 1];
        const joined = (a, b) => a && b && a.sender_id === b.sender_id && dayOf(a.created_at) === dayOf(b.created_at) && new Date(b.created_at) - new Date(a.created_at) < GROUP_MS && !(firstNew && b.id === firstNew);
        if (!before || dayOf(before.created_at) !== dayOf(m.created_at)) m.node.before(el('div', 'dm-day', dayName(m.created_at)));
        if (firstNew && m.id === firstNew) m.node.before(el('div', 'dm-new-line', T.new_line));
        m.node.classList.toggle('is-first', !joined(before, m));
        m.node.classList.toggle('is-last', !joined(m, next) || !!m.state);
        m.node.classList.remove('is-read');
        if (m.sender_id === me && m.is_read) lastRead = m;
        before = m;
      });
      lastRead?.node.classList.add('is-read');
      if (!all.length) column.append(el('p', 'dm-hint', T.start));
      if (olderBtn) olderBtn.hidden = !hasMore;
    };
    const decryptAll = (rows) => Promise.all(rows.map(async (m) => ({ ...m, id: Number(m.id), text: await dm.decrypt(other.id, m) })));
    const insert = (rows) => {
      const fresh = rows.filter((m) => !messages.has(m.id));
      fresh.forEach((m) => { build(m); messages.set(m.id, m); });
      if (!fresh.length) return fresh;
      const sorted = [...messages].sort((a, b) => a[0] - b[0]);
      messages.clear();
      sorted.forEach(([id, m]) => messages.set(id, m));
      let at = null;
      for (const [, m] of sorted.reverse()) {
        if (!m.node.isConnected || !column.contains(m.node)) column.insertBefore(m.node, at || sending[0]?.node || null);
        at = m.node;
      }
      arrange();
      return fresh;
    };

    // Shown means read: not in a tab nobody looks at, nor while the messages are locked
    const markRead = async () => {
      if (document.hidden || !(dm.plain || dm.status === 'ready')) return;
      const unread = [...messages.values()].filter((m) => m.sender_id !== me && !m.is_read);
      if (!unread.length) return;
      unread.forEach((m) => { m.is_read = true; });
      await dm.api('POST', `/api/dm/read/${other.id}`).catch(() => {});
      dm.refreshDmBadge();
      const c = convos.find((x) => x.user_id === other.id);
      if (c?.unread_count > 0) { c.unread_count = 0; drawList(); }
    };
    // Newer messages than the last ones fetched. `synced` isn't simply the newest one here: one's own
    // go in when they are sent, and the other side may have written just before.
    let synced = 0;
    let fetching = false;
    let waiting = null; // ids that were announced meanwhile (0: whatever there is)
    const catchUp = async (id = 0) => {
      if (id && messages.has(id)) return;
      if (fetching || sending[0]?.busy) { (waiting ||= new Set()).add(id); return; }
      fetching = true;
      try {
        const r = await dm.api('GET', `/api/dm/thread/${other.id}${synced ? `?after=${synced}` : ''}`).catch(() => ({}));
        if (!r.success || left()) return;
        const rows = await decryptAll(r.messages);
        rows.forEach((m) => { synced = Math.max(synced, m.id); });
        const fresh = insert(rows);
        const theirs = fresh.filter((m) => m.sender_id !== me);
        if (theirs.length && !stick) { unseen += theirs.length; showNewest(); }
        if (theirs.length && document.hidden && !firstNew) { firstNew = theirs[0].id; arrange(); }
        markRead();
      } finally { fetching = false; }
      resume();
    };
    const resume = () => {
      const ids = waiting;
      waiting = null;
      if (ids && [...ids].some((id) => !id || !messages.has(id))) catchUp();
    };
    const showNewest = () => {
      newest.hidden = stick;
      newest.classList.toggle('has-new', unseen > 0);
      newest.firstElementChild.textContent = unseen || '';
    };
    const loadOlder = async () => {
      if (!hasMore || olderBtn.disabled) return;
      olderBtn.disabled = true;
      const r = await dm.api('GET', `/api/dm/thread/${other.id}?before=${Math.min(...messages.keys())}`).catch(() => ({}));
      if (r.success && !left()) {
        const rows = await decryptAll(r.messages);
        // what is on screen stays where it is
        const anchor = messages.values().next().value.node;
        const y = anchor.getBoundingClientRect().top;
        hasMore = r.hasMore;
        insert(rows);
        thread.scrollTop += anchor.getBoundingClientRect().top - y;
      }
      olderBtn.disabled = false;
    };

    // ── Reply, edit, delete ──
    const nameOf = (id) => (id === me ? window.f0ckSession?.user || T.you : other.name);
    const setReply = (m) => {
      reply = m;
      const box = $('#dm-reply');
      box.hidden = !m;
      if (!m) { box.replaceChildren(); return; }
      const text = el('span', 'dm-reply-text');
      text.append(el('b', '', nameOf(m.sender_id)), ` ${oneLine(m.text, T.file)}`);
      box.replaceChildren(icon('reply'), text, iconButton('xmark', T.cancel, () => setReply(null)));
      input.focus();
    };
    const quote = (m) => `> @${nameOf(m.sender_id)}: ${oneLine(m.text, T.file).slice(0, 120)}\n\n`;
    const edit = (m) => {
      const bubble = m.node.querySelector('.dm-bubble');
      if (bubble.querySelector('textarea')) return;
      const field = el('textarea', 'dm-input');
      field.value = withoutFiles(m.text);
      field.maxLength = 4000;
      const done = () => { m.node.classList.remove('is-editing'); fill(m); arrange(); };
      const save = async () => {
        const text = [field.value.trim(), ...files(m.text).map((f) => f.raw)].filter(Boolean).join('\n');
        if (!text || text === m.text) { done(); return; }
        ok.disabled = true;
        try {
          const r = await dm.api('PATCH', `/api/dm/message/${m.id}`, await dm.encrypt(other.id, text));
          if (!r.success) throw new Error(r.msg);
          Object.assign(m, { text, edited_at: r.edited_at });
          done();
          listSoon();
        } catch (e) { flash(e.message || T.failed); ok.disabled = false; }
      };
      const ok = button('dm-btn dm-btn-main', T.save, save);
      const buttons = el('div', 'dm-edit-buttons');
      buttons.append(button('dm-btn', T.cancel, done), ok);
      field.addEventListener('keydown', (e) => {
        if (e.key === 'Escape') { e.stopPropagation(); done(); input.focus(); }
        if (e.key === 'Enter' && !e.shiftKey && !coarse) { e.preventDefault(); save(); }
      });
      m.node.classList.add('is-editing');
      bubble.replaceChildren(field, buttons);
      field.focus();
      field.setSelectionRange(field.value.length, field.value.length);
      field.scrollIntoView({ block: 'nearest' });
    };
    const forget = (id) => {
      const m = messages.get(id);
      if (!m) return;
      m.node.remove();
      messages.delete(id);
      if (reply === m) setReply(null);
      if (firstNew === id) firstNew = 0;
      arrange();
    };
    const remove = async (m) => {
      const ok = await window.f0ckAsk(T.delete_ask, {
        yes: T.delete,
        no: T.cancel,
        run: async () => {
          const ids = files(m.text).map((f) => f.id).join(',');
          const r = await dm.api('DELETE', `/api/dm/message/${m.id}`, ids ? { attachment_ids: ids } : null).catch(() => ({}));
          if (!r.success) throw new Error(r.msg || T.failed);
        },
      });
      if (ok) { forget(m.id); listSoon(); }
    };

    // ── Sending: a message shows at once and goes out in order; one that failed can be tried again ──
    const coarse = window.matchMedia('(pointer: coarse)').matches;
    let tray = []; // files to go with the next message
    const drop = (m) => {
      sending.splice(sending.indexOf(m), 1);
      m.node.remove();
      arrange();
    };
    const state = (m, text) => { m.state = text; const s = m.node.querySelector('.dm-meta span'); if (s) s.textContent = text; };
    const deliver = async (m) => {
      await dm.ready(); // written faster than the key was loaded
      while (m.uploads.length) {
        const file = m.uploads[0];
        state(m, dm.plain ? T.uploading : T.encrypting);
        const { iv, data } = await dm.sealFile(other.id, await file.arrayBuffer());
        state(m, T.uploading);
        const fd = new FormData();
        fd.append('iv', iv);
        fd.append('original_name', dm.plain ? file.name : 'attachment');
        fd.append('mime_hint', dm.plain ? file.type || 'application/octet-stream' : 'application/octet-stream');
        fd.append('size_bytes', String(file.size));
        fd.append('file', new Blob([data], { type: 'application/octet-stream' }), 'enc');
        const up = await dm.api('POST', `/api/dm/attachment/upload/${other.id}`, fd);
        if (!up.success) throw new Error(up.msg || T.failed);
        m.tags.push(fileTag(up.id, file));
        m.uploads.shift();
      }
      state(m, T.sending);
      const text = [m.body, ...m.tags].filter(Boolean).join('\n');
      const r = await dm.api('POST', `/api/dm/send/${other.id}`, await dm.encrypt(other.id, text));
      if (!r.success) throw new Error(r.msg || T.failed);
      return { id: Number(r.id), sender_id: me, recipient_id: other.id, text, created_at: r.created_at, is_read: false };
    };
    const pump = async () => {
      const m = sending[0];
      if (!m || m.busy || m.state === 'failed') return;
      m.busy = true;
      try {
        const sent = await deliver(m);
        drop(m);
        insert([sent]);
        listSoon();
      } catch (e) {
        m.state = 'failed';
        m.why = e.nokey ? say('no_key', { name: other.name }) : e instanceof TypeError ? '' : e.message;
        fill(m);
        arrange();
      } finally { m.busy = false; }
      if (left()) return;
      if (!fetching) resume();
      pump();
    };
    const send = () => {
      const body = input.value.trim();
      if ((!body && !tray.length) || input.disabled) return;
      const m = { id: null, sender_id: me, created_at: new Date().toISOString(), body: `${reply ? quote(reply) : ''}${body}`.trim(), uploads: tray, tags: [], state: T.sending };
      m.text = m.body;
      tray = [];
      drawTray();
      setReply(null);
      input.value = '';
      kept.drafts.delete(other.id);
      grow();
      input._f0ckEmojiPicker?.close();
      firstNew = 0;
      build(m);
      column.append(m.node);
      sending.push(m);
      arrange();
      stick = true;
      toBottom();
      pump();
    };

    const drawTray = () => {
      const box = $('#dm-tray');
      box.replaceChildren(...tray.map((f) => {
        const chip = el('span', 'dm-chip');
        if (/^image\//.test(f.type)) {
          const img = el('img');
          img.src = URL.createObjectURL(f);
          img.alt = '';
          img.addEventListener('load', () => URL.revokeObjectURL(img.src), { once: true });
          chip.append(img);
        } else chip.append(icon(f.type.startsWith('video/') ? 'film' : 'music'));
        chip.append(el('span', 'dm-chip-name', f.name), el('span', 'dm-file-size', bytes(f.size)), iconButton('xmark', T.remove, () => { tray = tray.filter((x) => x !== f); drawTray(); }));
        return chip;
      }));
      box.hidden = !tray.length;
    };
    const attach = (picked) => {
      for (const f of picked) {
        if (!MEDIA.test(f.type)) flash(T.wrong_type);
        else if (f.size > MAX_FILE) flash(say('too_big', { name: f.name }));
        else if (tray.length < 10) tray.push(f);
      }
      drawTray();
      input.focus();
    };
    const grow = () => {
      input.rows = 2;
      while (input.scrollHeight > input.clientHeight + 2 && input.rows < 8) input.rows += 1;
    };

    const setupThread = () => {
      olderBtn = button('dm-older', T.older, loadOlder);
      olderBtn.hidden = true;
      thread.addEventListener('scroll', () => {
        // (something that grew below, a picture that loaded, isn't scrolling away: only going up is)
        stick = thread.scrollHeight - thread.scrollTop - thread.clientHeight < 60 || (stick && thread.scrollTop >= lastTop);
        lastTop = thread.scrollTop;
        if (stick) unseen = 0;
        showNewest();
        if (thread.scrollTop < 200) loadOlder();
      }, { passive: true });
      newest.addEventListener('click', () => { stick = true; toBottom(); });
      // pictures loading, the field growing, the phone's keyboard: at the bottom it stays at the bottom
      const ro = new ResizeObserver(() => { if (stick) toBottom(); });
      ro.observe(column);
      ro.observe(thread);
      gone.push(() => ro.disconnect());

      loadThread = async () => {
        const r = await dm.api('GET', `/api/dm/thread/${other.id}`).catch(() => ({}));
        if (left()) return;
        if (!r.success) {
          thread.replaceChildren(el('p', 'dm-hint', r.msg || T.failed), button('dm-btn dm-retry', T.retry, loadThread));
          return;
        }
        const rows = await decryptAll(r.messages);
        synced = rows.at(-1)?.id || 0;
        messages.clear();
        column.replaceChildren(...sending.map((m) => m.node));
        hasMore = r.hasMore;
        firstNew = rows.find((m) => m.sender_id !== me && !m.is_read)?.id || 0;
        thread.replaceChildren(olderBtn, column);
        if (rows.length) insert(rows); else arrange();
        stick = true;
        toBottom();
        markRead();
      };

      setComposer = async () => {
        if (!form) return;
        let why = '';
        if (!dm.plain) {
          if (dm.status !== 'ready') why = dm.status === 'locked' ? lockedText() : dm.status === 'elsewhere' ? T.elsewhere : dm.crypto ? T.failed : T.no_crypto;
          else if (!(await dm.peer(other.id, 10000).catch(() => [1])).length) why = say('no_key', { name: other.name });
        }
        form.querySelectorAll('textarea, button').forEach((n) => { n.disabled = !!why; });
        form.classList.toggle('is-off', !!why);
        input.placeholder = why || T.placeholder;
        if (why) grow();
      };

      form.addEventListener('submit', (e) => { e.preventDefault(); send(); });
      input.addEventListener('input', () => {
        grow();
        if (input.value) kept.drafts.set(other.id, input.value); else kept.drafts.delete(other.id);
      });
      // before the keys below: Enter in one of their lists chooses, it doesn't send
      window.f0ckEmojiPicker?.attach({ textarea: input, trigger: $('#dm-emoji'), box: $('#dm-emoji-box'), onChange: () => input.dispatchEvent(new Event('input')) });
      window.MentionAutocomplete?.attach(input);
      input.addEventListener('keydown', (e) => {
        if (e.defaultPrevented || e.isComposing) return;
        // Enter sends; on a phone it is a new line (there is a button to send)
        if (e.key === 'Enter' && !e.shiftKey && (!coarse || e.ctrlKey)) { e.preventDefault(); send(); } else if (e.key === 'ArrowUp' && !input.value) {
          const own = [...messages.values()].reverse().find((m) => m.sender_id === me && m.text != null);
          if (own) { e.preventDefault(); edit(own); }
        } else if (e.key === 'Escape' && reply) setReply(null);
      });

      const pick = $('#dm-files');
      if (pick) {
        $('#dm-attach').addEventListener('click', () => pick.click());
        pick.addEventListener('change', () => { attach([...pick.files]); pick.value = ''; });
        input.addEventListener('paste', (e) => {
          const got = [...(e.clipboardData?.files || [])];
          if (got.length) { e.preventDefault(); e.stopPropagation(); attach(got); }
        });
        // files dropped on the conversation (elsewhere on the page they are an upload to the site)
        const pane = $('.dm-main');
        pane.dataset.drop = T.drop;
        const isFiles = (e) => [...(e.dataTransfer?.types || [])].includes('Files');
        let depth = 0;
        const over = (n) => { depth = Math.max(0, n); pane.classList.toggle('is-drop', depth > 0); };
        ['dragenter', 'dragover', 'dragleave', 'drop'].forEach((type) => pane.addEventListener(type, (e) => {
          if (!isFiles(e) || input.disabled) return;
          e.preventDefault();
          e.stopPropagation();
          if (type === 'dragenter') over(depth + 1);
          if (type === 'dragleave') over(depth - 1);
          if (type === 'drop') { over(0); attach([...e.dataTransfer.files]); }
        }));
      }

      // unsent text comes back; ?share= (the scroller's share menu) starts a message with a link
      const share = new URLSearchParams(location.search).get('share');
      input.value = kept.drafts.get(other.id) || share || '';
      grow();
      if (!coarse) input.focus({ preventScroll: true });

      // Ctrl + . : to the field
      on(document, 'keydown', (e) => { if (e.key === '.' && e.ctrlKey && !e.altKey && !e.metaKey && document.activeElement !== input) { e.preventDefault(); input.focus(); } });

      // ── Are they there? ──
      const seen = $('#dm-presence');
      const showSeen = (online, at) => {
        seen.classList.toggle('is-online', online);
        $('.dm-head .dm-avatar-wrap').classList.toggle('is-online', online);
        seen.textContent = online ? T.online : at ? say('last_seen', { t: window.f0ckTimeAgo(at * 1000) }) : '';
      };
      const askSeen = async () => {
        const r = await dm.api('GET', `/api/dm/presence/${other.id}`).catch(() => ({}));
        if (r.success) showSeen(r.online, r.last_seen);
      };
      // what the page came with, in this page's words; asked again from time to time
      if (Number(seen.dataset.seen)) showSeen(seen.classList.contains('is-online'), Number(seen.dataset.seen));
      askSeen();
      every(30000, () => { if (!document.hidden) askSeen(); });
      on(document, 'f0ck:global_chat_presence', (e) => ((e.detail?.users || []).some((u) => Number(u.id) === other.id) ? showSeen(true) : askSeen()));

      on(window, 'dm:incoming', (e) => { if (Number(e.detail?.sender_id) === other.id) catchUp(Number(e.detail.id)); });
      on(window, 'dm:update', async (e) => {
        const d = e.detail || {};
        if (Number(d.with) !== other.id) return;
        const m = messages.get(Number(d.id));
        if (d.kind === 'sent' || d.kind === 'new') catchUp(Number(d.id));
        else if (d.kind === 'delete') forget(Number(d.id));
        else if (d.kind === 'read') {
          const mineRead = Number(d.by) === other.id;
          messages.forEach((x) => { if ((x.sender_id === me) === mineRead) x.is_read = true; });
          arrange();
        } else if (d.kind === 'edit' && m && Number(d.by) !== me) {
          const r = await dm.api('GET', `/api/dm/thread/${other.id}?only=${m.id}`).catch(() => ({}));
          if (!r.success || !r.messages[0] || !messages.has(m.id)) return;
          const [now] = await decryptAll(r.messages);
          Object.assign(m, { text: now.text, edited_at: now.edited_at });
          fill(m);
          arrange();
        }
      });
      const back = () => { if (!document.hidden) { catchUp(); if (form.classList.contains('is-off')) setComposer(); } };
      on(document, 'visibilitychange', back);
      on(window, 'focus', back);
      const emojisAgain = async () => {
        emojis = await window.f0ckLoadEmojis?.();
        messages.forEach((m) => { if (/:[a-z0-9_-]+:/.test(m.text || '') && !m.node.classList.contains('is-editing')) fill(m); });
      };
      on(window, 'f0ck:emojis_updated', emojisAgain);
      return Promise.resolve(window.f0ckLoadEmojis?.()).then((map) => { emojis = map; });
    };

    on(window, 'dm:incoming', listSoon);
    on(window, 'dm:update', listSoon);
    // the live connection was gone for a while (F0ckLive has no way to take a handler back)
    let first = !window.F0ckLive?.isOpen?.();
    window.F0ckLive?.onOpen?.(() => { if (first) { first = false; return; } if (left()) return; listSoon(); if (thread) catchUp(); });

    (async () => {
      const emojisReady = thread ? setupThread() : null;
      const check = !kept.checked; // just did, on the way from another conversation
      kept.checked = false;
      await dm.ready({ check });
      if (left()) return;
      await Promise.all([loadList(), emojisReady?.then(() => loadThread())]);
      if (left()) return;
      showBar();
      if (thread) setComposer();
    })();
  };

  // The frontends' own handling of back and forward asks this and leaves such a step to the page
  window.f0ckPageMoves = (path) => !!document.getElementById('dm-app')?.dataset.running && /^\/messages(\/|$)/.test(path);

  // Called here, by messages.js once it is loaded (the first page) and after pages change in place
  window.initMessagesPage = () => {
    const app = document.getElementById('dm-app');
    if (!app || !window.DMSystem || !window.f0ckSession || app.dataset.running) return;
    app.dataset.running = '1';
    start(app);
  };
  window.initMessagesPage();
})();
