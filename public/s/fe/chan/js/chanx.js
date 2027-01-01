// chan frontend: what an imageboard reader expects on top of pages that work without JavaScript, built in
// instead of a user script: quick reply, live threads with unread marks, thread
// watcher, quote previews / inlining / threading, filters, hiding, image expansion / hover / gallery,
// index modes, keybinds and their settings. Loaded by snippets/footer.html after chan.js.
//
// The markup of posts is the server's alone (snippets/posts.html): new ones come from
// /api/v2/boards/<board>/thread/<no>?after=<no>. Everything the visitor sets or hides stays in this browser
// (localStorage, keys chx.*). Looks: board.css; only positions are set from here (--chx-x / --chx-y).
(() => {
  'use strict';
  let D = {};
  try { D = JSON.parse(document.getElementById('chx-data')?.textContent || '{}') || {}; } catch { D = {}; }
  const root = document.documentElement;
  const $ = (s, r = document) => r.querySelector(s);
  const $$ = (s, r = document) => [...r.querySelectorAll(s)];
  const el = (tag, props = {}, ...kids) => {
    const e = document.createElement(tag);
    for (const [k, v] of Object.entries(props)) {
      if (k === 'class') e.className = v;
      else if (k === 'data') Object.assign(e.dataset, v);
      else if (k.startsWith('on')) e.addEventListener(k.slice(2), v);
      else if (k in e && typeof v !== 'string') e[k] = v;
      else e.setAttribute(k, v);
    }
    e.append(...kids.filter(x => x !== null && x !== undefined));
    return e;
  };
  const btn = (text, onclick, props = {}) => el('button', { type: 'button', class: 'chx-btn', ...props, onclick }, text);
  const icon = (name, title, onclick) => btn(el('i', { class: `fa-solid fa-${name}`, 'aria-hidden': 'true' }), onclick, { title, 'aria-label': title });
  // a board with several banners: a click shows the next one
  const banner = $('#ch-banner');
  const banners = D.board?.banners || [];
  if (banner && banners.length > 1) {
    banner.classList.add('chx-next-banner');
    banner.addEventListener('click', () => {
      banner.src = banners[(banners.indexOf(banner.getAttribute('src')) + 1) % banners.length];
    });
  }
  const flash = (msg, type) => window.f0ckFrontend?.flash?.(msg, type);
  const csrf = () => $('meta[name="csrf-token"]')?.content || '';

  // ── storage ──
  const store = {
    get(key, fallback) {
      try { return JSON.parse(localStorage.getItem(`chx.${key}`)) ?? fallback; } catch { return fallback; }
    },
    set(key, value) {
      try { localStorage.setItem(`chx.${key}`, JSON.stringify(value)); } catch { /* storage blocked or full */ }
    },
    // a map of post (keyOf) → value; what was kept before boards had numbers of their own means nothing now
    map(key) {
      return Object.fromEntries(Object.entries(this.get(key, {})).filter(([k]) => k.includes('/')));
    },
    // the last `max` kept (a map keeps the order things were put in)
    trim(map, max) {
      const keys = Object.keys(map);
      keys.slice(0, Math.max(0, keys.length - max)).forEach(k => delete map[k]);
      return map;
    },
  };

  // ── settings: [key, default, label, note, parent] ──
  const OPTIONS = {
    'Threads': [
      ['updater', true, 'Thread updater', 'Get new posts in open threads.'],
      ['autoUpdate', true, 'Auto update', 'By itself, not only when clicked.', 'updater'],
      ['autoScroll', false, 'Auto scroll', 'Go to new posts when at the bottom of the thread.', 'updater'],
      ['beep', false, 'Beep', 'A sound for new posts in a tab in the background.', 'updater'],
      ['beepQuotesOnly', false, 'Beep only for replies to you', '', 'beep'],
      ['stats', true, 'Page number and bump limit warnings', 'In the title of the numbers above and below a thread.'],
      ['unreadCount', true, 'Unread count', 'In the title of the tab.'],
      ['unreadLine', true, 'Unread line', 'Above the first post you have not seen.'],
      ['unreadFavicon', true, 'Unread icon', 'Another tab icon for new posts and replies to you.'],
      ['scrollToUnread', true, 'Go to the last read post', 'When a thread is opened again.'],
      ['notify', false, 'Desktop notifications', 'For replies to you (the browser asks once).'],
      ['replyPruning', false, 'Reply pruning', 'Show only the last replies of long threads.'],
      ['threading', false, 'Quote threading', 'Replies under the post they answer.'],
    ],
    'Watcher': [
      ['watcher', true, 'Thread watcher', 'Follow threads and see what is new in them. Logged in, you get a notification for every reply.'],
      ['autoWatch', true, 'Watch my threads', 'Threads you start.', 'watcher'],
      ['autoWatchReply', true, 'Watch threads I reply to', '', 'watcher'],
      ['watchStar', false, 'Watch buttons', 'A star on each thread, not only in the first post\'s menu.', 'watcher'],
      ['watchPrune', false, 'Forget dead threads', 'Archived and deleted ones leave the list.', 'watcher'],
      ['watchQuotes', true, 'Mark replies to you', '', 'watcher'],
    ],
    'Index and catalog': [
      ['threadHiding', true, 'Hide threads', 'From a post\'s menu; Shift+click in the catalog.'],
      ['threadHideButton', false, 'Hide buttons', 'A button on each thread too.', 'threadHiding'],
      ['threadExpansion', true, 'Expand threads', 'Show all replies on the board page.'],
      ['catalogHover', true, 'Catalog preview', 'The whole post when pointing at a thread.'],
      ['openNewTab', false, 'Open threads in a new tab', ''],
    ],
    'Quotes': [
      ['backlinks', true, 'Backlinks', 'Links to the replies of a post.'],
      ['quoteInline', true, 'Inline quotes', 'A click on >>123 shows the post in place.'],
      ['quotePreview', true, 'Quote preview', 'Point at >>123 to see the post.'],
      ['quoteHighlight', true, 'Highlight the quoted post', 'While it is previewed.', 'quotePreview'],
      ['markYou', true, 'Mark quotes of you', '(You)'],
      ['markOp', true, 'Mark quotes of the first post', '(OP)'],
      ['hlOwn', false, 'Highlight own posts', ''],
      ['hlQuoting', true, 'Highlight posts quoting you', ''],
    ],
    'Posting': [
      ['qr', true, 'Quick reply', 'A small window for posting instead of the form.'],
      ['qrPersistent', false, 'Always open', '', 'qr'],
      ['qrOpenAfter', true, 'Open my new thread', '', 'qr'],
      ['rememberName', true, 'Remember name', ''],
      ['rememberOptions', false, 'Remember options', ''],
      ['randomName', false, 'Randomise file names', 'The time instead of the real name.'],
      ['cooldown', true, 'Cooldown', 'Count down until the next post is allowed.', 'qr'],
      ['leaveWarning', true, 'Warn before leaving with an unsent post', ''],
    ],
    'Images and videos': [
      ['expand', true, 'Expand in place', 'A click on a thumbnail.'],
      ['fitWidth', true, 'Fit width', '', 'expand'],
      ['fitHeight', false, 'Fit height', '', 'expand'],
      ['expandSpoilers', true, 'Expand all: also spoilers', '', 'expand'],
      ['expandVideos', false, 'Expand all: also videos', '', 'expand'],
      ['hover', false, 'Hover', 'The whole picture when pointing at a thumbnail.'],
      ['gallery', true, 'Gallery', 'All files of the page, one after the other.'],
      ['revealSpoilerThumbs', false, 'Show spoiler thumbnails', ''],
      ['revealSpoilers', false, 'Show spoiler text', ''],
      ['replaceGif', false, 'Animated GIF thumbnails', 'Loads the whole files.'],
      ['replaceImage', false, 'Whole pictures as thumbnails', 'Loads the whole files.'],
      ['prefetch', false, 'Load files ahead', 'In open threads.'],
      ['videoAutoplay', true, 'Play videos when expanded', ''],
      ['videoSound', true, 'With sound', '', 'videoAutoplay'],
      ['videoLoop', true, 'Repeat videos', ''],
      ['wheelVolume', false, 'Volume with the mouse wheel', 'Over an expanded video. In the gallery and over a hovered video it always does.'],
      ['sauceLinks', false, 'Sauce links', 'Next to a file, not only in the post\'s menu (Settings → Sauce).'],
      ['downloadLink', false, 'Download link', 'Next to a file, not only in the post\'s menu.'],
    ],
    'Posts': [
      ['postHideButton', false, 'Hide buttons', 'On each reply, not only in its menu.'],
      ['stubs', true, 'Stubs', 'A line where something hidden was.'],
      ['recursive', true, 'Hide replies too', 'Of a hidden or filtered post.'],
      ['anonymize', false, 'Anonymise', 'Everyone is Anonymous.'],
      ['menu', true, 'Post menu', 'The arrow next to a number.'],
      ['localTime', true, 'My time zone', 'Else the site\'s.'],
      ['relativeTime', false, 'Relative dates', '3 minutes ago'],
      ['colorIds', true, 'Coloured poster IDs', ''],
      ['countIds', true, 'Count posts by ID', 'Click an ID to mark its posts.'],
      ['embed', true, 'Embed videos', 'A button next to video links.'],
    ],
    'Bar at the top': [
      ['barBottom', false, 'At the bottom', ''],
      ['barHide', false, 'Hide while scrolling down', ''],
      ['keybinds', true, 'Keybinds', ''],
    ],
  };
  const TEXTS = {
    boardNav: '',
    dateFormat: '',
    sauce: '# https://saucenao.com/search.php?url=%URL;saucenao\n# https://iqdb.org/?url=%URL;iqdb',
    css: '',
    interval: '30',
    keepReplies: '30',
    volume: '0.5',
  };
  const KEYS = [
    ['settings', 'Alt+o', 'Settings'],
    ['close', 'Escape', 'Close what is open'],
    ['qr', 'q', 'Quick reply'],
    ['qrQuote', 'Shift+q', 'Quick reply quoting the marked post'],
    ['submit', 'Ctrl+Enter', 'Send the post'],
    ['sage', 'Alt+s', 'Sage on / off'],
    ['spoilerTag', 'Ctrl+s', 'Spoiler tags in the text'],
    ['watch', 'w', 'Watch the thread'],
    ['watcherToggle', 't', 'Thread watcher'],
    ['update', 'r', 'Update'],
    ['threading', 'Shift+t', 'Quote threading'],
    ['expand', 'Shift+e', 'Expand the marked post\'s file'],
    ['expandAll', 'e', 'Expand all files'],
    ['gallery', 'g', 'Gallery'],
    ['fappe', 'f', 'Only posts with files'],
    ['werk', 'Shift+w', 'Hide all files'],
    ['front', '1', 'First page of the board'],
    ['nextPage', 'Ctrl+ArrowRight', 'Next page'],
    ['prevPage', 'Ctrl+ArrowLeft', 'Previous page'],
    ['modePaged', 'Alt+1', 'Index: pages'],
    ['modeInfinite', 'Alt+2', 'Index: endless'],
    ['modeAll', 'Alt+3', 'Index: all pages'],
    ['catalog', 'Shift+c', 'Catalog'],
    ['search', 'Ctrl+Alt+s', 'Search the board'],
    ['sort', 'Alt+x', 'Next sort order'],
    ['nextThread', 'Ctrl+ArrowDown', 'Next thread'],
    ['prevThread', 'Ctrl+ArrowUp', 'Previous thread'],
    ['expandThread', 'Ctrl+e', 'Expand the thread'],
    ['open', 'o', 'Open the thread'],
    ['openTab', 'Shift+o', 'Open the thread in a new tab'],
    ['nextReply', 'j', 'Mark the next reply'],
    ['prevReply', 'k', 'Mark the previous reply'],
    ['deselect', 'Shift+d', 'Unmark'],
    ['hide', 'x', 'Hide the thread'],
    ['filterHash', '5', 'Filter the marked file (hash)'],
    ['prevQuoting', 'Alt+ArrowUp', 'Previous post quoting you'],
    ['nextQuoting', 'Alt+ArrowDown', 'Next post quoting you'],
  ];
  const FILTERS = [
    ['general', 'General', 'any of the fields below'], ['postID', 'Post number'], ['name', 'Name'], ['uniqueID', 'Poster ID'], ['tripcode', 'Tripcode'],
    ['capcode', 'Capcode'], ['subject', 'Subject'], ['comment', 'Comment'], ['filename', 'File name'], ['dimensions', 'Dimensions'],
    ['filesize', 'File size'], ['MD5', 'File hash'],
  ];
  const saved = store.get('conf', {});
  const conf = {};
  Object.values(OPTIONS).flat().forEach(([k, d]) => { conf[k] = saved[k] ?? d; });
  Object.entries(TEXTS).forEach(([k, d]) => { conf[k] = saved[k] ?? d; });
  // Google and Yandex used to be there by default and were saved along with any other setting
  conf.sauce = conf.sauce.split('\n').filter(l => !/^https:\/\/(www\.google\.com\/searchbyimage|yandex\.com\/images\/search)\?/.test(l.trim())).join('\n');
  conf.keys = { ...Object.fromEntries(KEYS.map(([k, d]) => [k, d])), ...(saved.keys || {}) };
  conf.filters = saved.filters || {};
  conf.indexMode = saved.indexMode || 'paged';
  const save = () => store.set('conf', conf);
  const parentOf = Object.fromEntries(Object.values(OPTIONS).flat().filter(o => o[4]).map(o => [o[0], o[4]]));
  const on = key => Boolean(conf[key]) && (!parentOf[key] || on(parentOf[key]));

  const inThread = D.view === 'thread' && D.thread;
  const inIndex = D.view === 'index';
  const inCatalog = D.view === 'catalog';
  const threadNo = inThread ? D.thread.no : 0;
  const base = D.board ? `/${D.board.slug}` : '';
  // every board has its own numbers: a post is `b/5` in all that is kept or asked for
  const keyOf = (no, board = D.board?.slug) => `${board}/${no}`;
  const threadKey = inThread ? keyOf(threadNo) : '';
  const pcOf = no => document.getElementById(`pc${no}`);
  const mainPosts = (r = document) => $$('.ch-thread .ch-pc', r).filter(pc => pc.id);

  // ── small things ──
  // banned: the page that says why and until when
  let leaving = false;
  const toBanned = () => { leaving = true; location.href = '/banned'; };
  const api = async (path, body) => {
    const res = await fetch(path, {
      method: body ? 'POST' : 'GET',
      credentials: 'same-origin',
      cache: 'no-store',
      headers: { Accept: 'application/json', ...(body ? { 'Content-Type': 'application/json', 'X-CSRF-Token': csrf() } : {}) },
      body: body ? JSON.stringify({ ...body, csrf_token: csrf() }) : undefined,
    });
    let data = null;
    try { data = await res.json(); } catch { data = null; }
    if (!res.ok || !data || data.success === false) {
      const err = new Error(data?.msg || data?.message || `HTTP ${res.status}`);
      err.status = res.status;
      err.data = data || {};
      if (data?.banned) toBanned();
      throw err;
    }
    return data;
  };
  // server-rendered posts as nodes (parsed inertly, never run)
  const nodes = html => [...new DOMParser().parseFromString(html, 'text/html').body.children].map(n => document.importNode(n, true));
  const place = (node, x, y) => { node.style.setProperty('--chx-x', `${Math.round(x)}px`); node.style.setProperty('--chx-y', `${Math.round(y)}px`); };
  const barHeight = () => (on('barBottom') ? 0 : ($('#ch-top')?.offsetHeight || 0));
  const inView = (node, all) => {
    const r = node.getBoundingClientRect();
    return all ? r.bottom <= innerHeight && r.top >= 0 : r.bottom > 0 && r.top < innerHeight;
  };
  const scrollToNode = node => scrollTo({ top: node.getBoundingClientRect().top + scrollY - barHeight() - 6 });
  const debounce = (fn, ms) => { let t = 0; return (...a) => { clearTimeout(t); t = setTimeout(() => fn(...a), ms); }; };
  const beep = () => {
    try {
      const ctx = beep.ctx ||= new AudioContext();
      const o = ctx.createOscillator();
      const g = ctx.createGain();
      g.gain.value = 0.08;
      o.frequency.value = 660;
      o.connect(g).connect(ctx.destination);
      o.start();
      o.stop(ctx.currentTime + 0.12);
    } catch { /* no sound before the first click */ }
  };

  // ── (You): the server marks the visitor's posts; the numbers are kept for quotes of posts that
  //    aren't on the page ──
  const you = new Set(store.get('you', []).filter(k => typeof k === 'string'));
  const learnYou = keys => {
    const before = you.size;
    keys.forEach(k => you.add(k));
    if (you.size !== before) store.set('you', [...you].slice(-3000));
  };

  // ── what a post is, for the filters and the menu ──
  const info = node => {
    const post = node.matches('.ch-post') ? node : $('.ch-post', node);
    if (!post) { // a card of the catalog
      const d = node.dataset;
      return {
        no: Number(d.no), key: keyOf(d.no), op: true, name: d.name || '', tripcode: d.trip || '', capcode: d.capcode || '', uniqueID: d.uid || '', subject: d.subject || '',
        comment: $('.ch-ct-teaser', node)?.textContent || '', files: d.hash || d.filename ? [{ name: d.filename || '', hash: d.hash || '', dims: d.dims || '', size: d.size || '' }] : [], you: 'you' in d, node,
      };
    }
    const d = post.dataset;
    const own = s => $$(s, post).filter(n => n.closest('.ch-post') === post);
    return {
      no: Number(d.no), key: keyOf(d.no, d.board), op: post.classList.contains('op'), name: d.name || '', tripcode: d.trip || '', capcode: d.capcode || '', uniqueID: d.uid || '',
      subject: $('.ch-subject', post)?.textContent || '', comment: own('.ch-msg')[0]?.textContent || '',
      quotes: (d.quotes || '').split(' ').filter(Boolean).map(Number), you: 'you' in d, node,
      files: own('.ch-file').map(f => ({ node: f, name: f.dataset.name, hash: f.dataset.hash, dims: `${f.dataset.w}x${f.dataset.h}`, size: (($('.ch-filetext', f)?.textContent || '').match(/\(([\d.,]+ ?\w+)/) || [])[1] || '', url: f.dataset.url, kind: f.dataset.kind })),
    };
  };

  // ── filters: one per line, `/pattern/flags;option;option:value` (settings → Filters) ──
  let rules = [];
  const compileFilters = () => {
    rules = [];
    const errors = [];
    for (const [type] of FILTERS) {
      for (const raw of (conf.filters[type] || '').split('\n')) {
        const line = raw.trim();
        if (!line || line.startsWith('#')) continue;
        const m = line.match(/^\/(.*)\/([a-z]*)(?:;(.*))?$/s);
        if (!m) { errors.push(`${type}: ${line}`); continue; }
        const opts = Object.fromEntries((m[3] || '').split(';').filter(Boolean).map(o => { const [k, ...v] = o.split(':'); return [k.trim(), v.join(':').trim() || 'yes']; }));
        if (opts.boards && D.board && !opts.boards.split(',').map(b => b.trim()).includes(D.board.slug)) continue;
        try {
          // a hash is compared as it is, everything else is a pattern
          const test = type === 'MD5' ? v => v === m[1] : (re => v => re.test(v))(new RegExp(m[1], m[2].replace(/[gy]/g, '')));
          rules.push({ type, test, line, op: opts.op || 'yes', hl: 'highlight' in opts, top: opts.top === 'yes' || ('highlight' in opts && opts.top !== 'no'), stub: opts.stub });
        } catch { errors.push(`${type}: ${line}`); }
      }
    }
    return errors;
  };
  const values = (p, type) => ({
    postID: [String(p.no)], name: [p.name], uniqueID: p.uniqueID ? [p.uniqueID] : [], tripcode: p.tripcode ? [p.tripcode] : [], capcode: p.capcode ? [p.capcode] : [],
    subject: p.op ? [p.subject] : [], comment: [p.comment], filename: p.files.map(f => f.name), dimensions: p.files.map(f => f.dims), filesize: p.files.map(f => f.size), MD5: p.files.map(f => f.hash),
    general: [p.name, p.subject, p.comment, p.tripcode, ...p.files.map(f => f.name)],
  })[type];
  const applyFilters = p => {
    const out = { hide: null, hl: false, top: false };
    if (p.you) return out;
    for (const r of rules) {
      if ((r.op === 'only' && !p.op) || (r.op === 'no' && p.op)) continue;
      if (!values(p, r.type).some(v => v !== undefined && r.test(v))) continue;
      if (r.hl) { out.hl = true; out.top ||= r.top; } else out.hide ||= r;
    }
    return out;
  };

  // ── hiding: hidden[keyOf(no)] = 1 (hidden), 0 (shown though a filter hides it); kids: with its replies ──
  const hidden = store.map('hidden');
  const hiddenThreads = store.map('hiddenThreads');
  const saveHidden = () => { store.set('hidden', store.trim(hidden, 4000)); store.set('hiddenThreads', store.trim(hiddenThreads, 2000)); };
  const stubFor = (label, show) => el('div', { class: 'chx-stub' }, btn(`[+] ${label}`, show));
  const showPost = pc => { pc.classList.remove('chx-hidden', 'chx-nostub'); $(':scope > .chx-stub', pc)?.remove(); };
  const hidePost = (pc, why) => {
    if (pc.classList.contains('chx-hidden')) return;
    pc.classList.add('chx-hidden');
    const p = info(pc);
    const stub = why?.stub ? why.stub !== 'no' : on('stubs');
    if (!stub) { pc.classList.add('chx-nostub'); return; }
    pc.append(stubFor(`${p.name}${p.tripcode ? ` ${p.tripcode}` : ''} No.${p.no}${why ? ' (filtered)' : ''}`, () => {
      if (why) hidden[p.key] = 0; else delete hidden[p.key];
      saveHidden();
      refreshHiding();
    }));
  };
  // every reply on the page again: filters, own choices, then the replies of hidden posts
  const refreshHiding = () => {
    const gone = new Set();
    mainPosts().forEach(pc => {
      if (pc.classList.contains('ch-pc-op')) return;
      const p = info(pc);
      const f = applyFilters(p);
      $('.ch-post', pc).classList.toggle('chx-filter-hl', f.hl);
      let why = f.hide;
      let hide = hidden[p.key] === undefined ? Boolean(why) : hidden[p.key] > 0;
      if (hidden[p.key] > 0) why = null;
      if (!hide && hidden[p.key] === undefined && on('recursive') && p.quotes.some(q => gone.has(q)) && !p.you) hide = true;
      if (hide && on('recursive') && hidden[p.key] !== 1) gone.add(p.no);
      showPost(pc);
      if (hide) hidePost(pc, why);
    });
    refreshThreads();
  };
  const refreshThreads = () => {
    $$('.ch-thread').forEach(t => {
      if (inThread) return;
      const no = Number(t.dataset.no);
      const op = $('.ch-pc-op', t);
      const f = op ? applyFilters(info(op)) : { hide: null };
      const hide = hiddenThreads[keyOf(no)] === undefined ? Boolean(f.hide) : hiddenThreads[keyOf(no)] > 0;
      t.classList.remove('chx-hidden', 'chx-nostub');
      $(':scope > .chx-stub', t)?.remove();
      if (!hide) return;
      t.classList.add('chx-hidden');
      if (on('stubs')) t.prepend(stubFor(`Thread No.${no} ${info(op).subject || info(op).comment.slice(0, 60)}`, () => toggleThread(no, false, Boolean(f.hide))));
      else t.classList.add('chx-nostub');
    });
    refreshCatalog();
  };
  const toggleThread = (no, hide = !(hiddenThreads[keyOf(no)] > 0), filtered = false) => {
    if (hide) hiddenThreads[keyOf(no)] = 1;
    else if (filtered) hiddenThreads[keyOf(no)] = 0;
    else delete hiddenThreads[keyOf(no)];
    saveHidden();
    refreshThreads();
  };

  // ── what every post gets, on the page and in previews ──
  const uidColor = uid => {
    let h = 0;
    for (const c of uid) h = (h * 31 + c.charCodeAt(0)) | 0;
    const [r, g, b] = [(h >> 16) & 255, (h >> 8) & 255, h & 255];
    return [`rgb(${r}, ${g}, ${b})`, r * 0.299 + g * 0.587 + b * 0.114 > 125 ? '#000' : '#fff'];
  };
  const DAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
  const two = n => String(n).padStart(2, '0');
  const formatDate = d => {
    const f = conf.dateFormat || '%m/%d/%y(%a)%H:%M:%S';
    const map = { '%m': two(d.getMonth() + 1), '%d': two(d.getDate()), '%y': two(d.getFullYear() % 100), '%Y': d.getFullYear(), '%a': DAYS[d.getDay()], '%H': two(d.getHours()), '%I': two(d.getHours() % 12 || 12), '%p': d.getHours() < 12 ? 'AM' : 'PM', '%M': two(d.getMinutes()), '%S': two(d.getSeconds()) };
    return f.replace(/%[a-zA-Z]/g, m => map[m] ?? m);
  };
  const relative = s => {
    const [n, unit] = s < 60 ? [s, 'second'] : s < 3600 ? [s / 60, 'minute'] : s < 86400 ? [s / 3600, 'hour'] : [s / 86400, 'day'];
    const v = Math.max(0, Math.floor(n));
    return `${v} ${unit}${v === 1 ? '' : 's'} ago`;
  };
  const setTime = post => {
    const t = $('.ch-time', post);
    if (!t) return;
    t.dataset.site ??= t.textContent;
    const at = Number(post.dataset.time) * 1000;
    const full = on('localTime') || conf.dateFormat ? formatDate(new Date(at)) : t.dataset.site;
    t.textContent = on('relativeTime') ? relative((Date.now() - at) / 1000) : full;
    t.title = on('relativeTime') ? full : relative((Date.now() - at) / 1000);
  };
  const markQuotes = post => {
    $$('.ch-quote, .ch-dead', post).forEach(a => {
      a.querySelectorAll('.chx-mark').forEach(m => m.remove());
      const { no, board } = a.dataset; // (none: a quote of a post that never was)
      if (!no) return;
      const key = keyOf(no, board || post.dataset.board);
      if (on('markYou') && you.has(key)) a.append(el('span', { class: 'chx-mark' }, ' (You)'));
      else if (on('markOp') && key === keyOf(post.dataset.thread, post.dataset.board)) a.append(el('span', { class: 'chx-mark' }, ' (OP)'));
    });
    post.classList.toggle('chx-quotesyou', !('you' in post.dataset) && $$('.ch-msg .ch-quote, .ch-msg .ch-dead[data-no]', post).some(a => a.closest('.ch-post') === post && you.has(keyOf(a.dataset.no, a.dataset.board))));
  };
  const VIDEO_LINK = /^https?:\/\/(?:www\.|m\.)?(?:youtube\.com\/(?:watch\?(?:.*&)?v=|shorts\/)|youtu\.be\/)([\w-]{11})/;
  // [name, address] of the picture searches in the settings
  const sauces = d => (d.kind !== 'image' ? [] : conf.sauce.split('\n').map(l => l.trim()).filter(l => l && !l.startsWith('#')).map(l => {
    const [tpl, text] = l.split(/;(?=[^;]*$)/);
    if (!/^https?:\/\//.test(tpl)) return null;
    return [text || new URL(tpl).hostname, tpl.replace(/%URL/g, encodeURIComponent(new URL(d.url, location.href).href)).replace(/%name/g, encodeURIComponent(d.name)).replace(/%hash/g, encodeURIComponent(d.hash))];
  }).filter(Boolean));
  const decorateFile = f => {
    const d = f.dataset;
    const img = $('.ch-thumb img', f);
    if ('spoiler' in d && on('revealSpoilerThumbs') && !img && /^(image|video)$/.test(d.kind)) {
      const id = f.closest('.ch-post');
      const stem = d.url.split('/').pop().replace(/\.[^.]+$/, '');
      // (a thread's own picture has a name only the server knows: there the file itself)
      const src = !(id?.classList.contains('op') && f === $('.ch-file', id)) ? `/t/cf_${stem}.webp` : d.kind === 'image' ? d.url : '';
      if (src) $('.ch-spoiler-thumb', f)?.replaceWith(el('img', { src, alt: '', loading: 'lazy', class: id?.classList.contains('op') ? 'chx-op-thumb' : '' }));
    } else if (img && d.kind === 'image' && (d.ext === 'gif' ? on('replaceGif') : on('replaceImage'))) img.src = d.url;
    if ($('.chx-filetools', f)) return;
    const tools = el('span', { class: 'chx-filetools' });
    if (on('downloadLink')) tools.append(el('a', { href: d.url, download: d.name || '', title: 'Download with the original name' }, 'download'));
    if (on('sauceLinks')) sauces(d).forEach(([text, href]) => tools.append(el('a', { href, target: '_blank', rel: 'noopener noreferrer' }, text)));
    if (tools.firstChild) $('.ch-filetext', f)?.append(' ', tools);
  };
  const decorate = post => {
    setTime(post);
    markQuotes(post);
    if (on('anonymize')) {
      $('.ch-name', post).textContent = 'Anonymous';
      $('.ch-trip', post)?.remove();
    }
    const uid = $('.ch-uid-v', post);
    if (uid && on('colorIds')) {
      const [bg, fg] = uidColor(uid.textContent);
      uid.style.setProperty('--uid-bg', bg);
      uid.style.setProperty('--uid-fg', fg);
    }
    $$('.ch-file', post).forEach(decorateFile);
    if (on('embed')) {
      $$('.ch-msg a[href]', post).forEach(a => {
        const m = a.href.match(VIDEO_LINK);
        if (!m || a.nextElementSibling?.classList.contains('chx-embedbtn')) return;
        a.after(' ', btn('(embed)', e => {
          const next = e.target.nextElementSibling;
          if (next?.classList.contains('chx-embed')) { next.remove(); return; }
          e.target.after(el('span', { class: 'chx-embed' }, el('iframe', { src: `https://www.youtube-nocookie.com/embed/${m[1]}`, allow: 'fullscreen; encrypted-media', allowfullscreen: '', title: 'Video' })));
        }, { class: 'chx-btn chx-embedbtn' }));
      });
    }
  };
  const initPost = pc => {
    const post = $('.ch-post', pc);
    if (!post || pc.dataset.chx) return;
    pc.dataset.chx = '1';
    if ('you' in post.dataset) learnYou([keyOf(post.dataset.no, post.dataset.board)]);
    pc.classList.toggle('chx-hasfile', Boolean($('.ch-file', post)));
    decorate(post);
    if (on('postHideButton') && post.classList.contains('reply')) {
      pc.prepend(btn('−', () => { hidden[keyOf(post.dataset.no)] = on('recursive') ? 2 : 1; saveHidden(); refreshHiding(); }, { class: 'chx-hidebtn', title: 'Hide this post' }));
    }
  };
  const addBacklinks = posts => {
    if (!on('backlinks')) return;
    posts.forEach(pc => {
      const p = info(pc);
      p.quotes?.forEach(q => {
        const box = $('.ch-backlinks', pcOf(q) || el('i'));
        if (!box || $(`[data-no="${p.no}"]`, box)) return;
        box.append(el('a', { href: `#p${p.no}`, class: 'ch-quote ch-backlink', data: { no: p.no } }, `>>${p.no}`), ' ');
      });
    });
  };
  const countIds = () => {
    if (!on('countIds')) return;
    const n = {};
    const uids = $$('.ch-thread .ch-uid-v');
    uids.forEach(u => { n[u.textContent] = (n[u.textContent] || 0) + 1; });
    uids.forEach(u => { u.title = `${n[u.textContent]} post${n[u.textContent] === 1 ? '' : 's'} by this ID`; });
  };
  const initPosts = (pcs, late) => {
    pcs.forEach(initPost);
    // now that all of the visitor's numbers are known
    if (you.size) pcs.forEach(pc => markQuotes($('.ch-post', pc)));
    if (late) addBacklinks(pcs);
    countIds();
    refreshHiding();
    window.f0ckLoadEmojis?.().then(map => pcs.forEach(pc => $$('.ch-msg', pc).forEach(m => emojify(m, map)))).catch(() => {});
    if (on('prefetch') && inThread) pcs.forEach(pc => info(pc).files.forEach(f => { if (f.kind === 'image') new Image().src = f.url; }));
  };
  const emojify = (body, map) => {
    if (!map || !Object.keys(map).length) return;
    const walker = document.createTreeWalker(body, NodeFilter.SHOW_TEXT);
    const list = [];
    while (walker.nextNode()) if (/:[a-z0-9_-]+:/.test(walker.currentNode.nodeValue) && !walker.currentNode.parentElement.closest('pre, code')) list.push(walker.currentNode);
    list.forEach(node => {
      const parts = node.nodeValue.split(/(:[a-z0-9_-]+:)/);
      if (!parts.some(p => map[p.slice(1, -1)])) return;
      node.replaceWith(...parts.filter(Boolean).map(p => (/^:.*:$/.test(p) && map[p.slice(1, -1)] ? el('img', { class: 'f0ck-emoji', src: map[p.slice(1, -1)], alt: p, title: p, loading: 'lazy' }) : p)));
    });
  };

  // ── quotes: preview and in place ──
  const fetched = new Map();
  // `a`: a link with the post's number and, from another board, that board
  const boardOf = a => a.dataset.board || a.closest('.ch-post')?.dataset.board || D.board?.slug;
  const here = a => (boardOf(a) === D.board?.slug ? pcOf(a.dataset.no) : null);
  const cloneOf = async a => {
    const { no } = a.dataset;
    let pc = here(a);
    if (!pc) {
      const key = keyOf(no, boardOf(a));
      if (!fetched.has(key)) fetched.set(key, api(`/api/v2/boards/${boardOf(a)}/post/${no}`).then(d => nodes(d.html)[0]).catch(() => null));
      pc = await fetched.get(key);
      if (!pc) return null;
    }
    const copy = pc.cloneNode(true);
    $$('.chx-inline, .chx-embed, .chx-full, .chx-stub, .chx-hidebtn', copy).forEach(n => n.remove());
    $$('.chx-inlined', copy).forEach(n => n.classList.remove('chx-inlined'));
    $$('.chx-expanded', copy).forEach(n => n.classList.remove('chx-expanded'));
    copy.classList.remove('chx-hidden', 'chx-nostub', 'chx-focus');
    [copy, ...$$('[id]', copy)].forEach(n => n.removeAttribute('id'));
    delete copy.dataset.chx;
    const post = $('.ch-post', copy);
    $$('.chx-filetools, .chx-embedbtn', copy).forEach(n => n.remove());
    decorate(post);
    return copy;
  };
  let preview = null;
  let previewFor = null;
  const closePreview = () => {
    preview?.remove();
    preview = previewFor = null;
    $$('.ch-post.ch-hl[data-chx-preview]').forEach(p => { p.classList.remove('ch-hl'); p.removeAttribute('data-chx-preview'); });
  };
  const openPreview = async (a, of = a) => {
    closePreview();
    previewFor = a;
    const copy = await cloneOf(of);
    if (previewFor !== a || !copy) return;
    const from = a.closest('.ch-post')?.dataset;
    $$('.ch-quote', copy).forEach(q => { if (from && q.dataset.no === from.no && boardOf(q) === from.board) q.classList.add('chx-from'); });
    preview = el('div', { class: 'chx-preview' }, copy);
    document.body.append(preview);
    const r = a.getBoundingClientRect();
    const w = preview.offsetWidth;
    const h = preview.offsetHeight;
    const x = r.right + 8 + w <= innerWidth ? r.right + 8 : Math.max(4, Math.min(r.left, innerWidth - w - 4));
    const y = Math.max(barHeight() + 2, Math.min(r.top - h / 3, innerHeight - h - 4));
    place(preview, x, x > r.right ? y : (r.bottom + h + 4 <= innerHeight ? r.bottom + 4 : Math.max(0, r.top - h - 4)));
    const original = here(of);
    if (original && on('quoteHighlight')) {
      const p = $('.ch-post', original);
      if (!p.classList.contains('ch-hl')) { p.classList.add('ch-hl'); p.dataset.chxPreview = '1'; }
    }
  };
  document.addEventListener('mouseover', e => {
    const a = e.target.closest?.('.ch-quote');
    if (a && a !== previewFor && on('quotePreview')) openPreview(a);
    else if (!a && previewFor) closePreview();
  });
  const inline = async a => {
    const key = keyOf(a.dataset.no, boardOf(a));
    const post = a.closest('.ch-post');
    const open = $$('.chx-inline', post).find(n => n.chxFrom === a);
    if (open) { open.remove(); a.classList.remove('chx-inlined'); return; }
    if (a.closest(`.chx-inline[data-key="${key}"]`)) return;
    const copy = await cloneOf(a);
    if (!copy) { flash('This post doesn\'t exist any more.', 'error'); return; }
    closePreview();
    const box = el('div', { class: 'chx-inline', data: { key } }, copy);
    box.chxFrom = a;
    a.classList.add('chx-inlined');
    if (a.classList.contains('ch-backlink')) a.closest('.ch-info').after(box);
    else a.after(box);
  };

  // ── files: expand, hover, gallery ──
  const volume = () => { const v = Number(store.get('volume', conf.volume)); return v >= 0 && v <= 1 ? v : 0.5; };
  const turn = (v, e) => {
    if (!e.deltaY) return;
    const up = e.deltaY < 0;
    if (up) v.muted = false;
    v.volume = Math.min(1, Math.max(0, Math.round(v.volume * 20 + (up ? 1 : -1)) / 20));
  };
  const player = (f, auto) => {
    const v = el(f.kind === 'audio' ? 'audio' : 'video', { src: f.url, controls: true, loop: on('videoLoop'), class: 'chx-full', preload: 'auto' });
    v.volume = volume();
    v.muted = auto && !on('videoSound');
    v.addEventListener('volumechange', () => store.set('volume', v.volume));
    v.addEventListener('wheel', e => { if (on('wheelVolume') && !e.ctrlKey) { e.preventDefault(); turn(v, e); } }, { passive: false });
    if (auto && on('videoAutoplay')) v.autoplay = true;
    return v;
  };
  const media = f => (f.kind === 'image' ? el('img', { src: f.url, alt: f.name || '', class: 'chx-full' }) : player(f, true));
  const fileData = node => ({ node, url: node.dataset.url, kind: node.dataset.kind, name: node.dataset.name });
  const expandable = node => /^(image|video|audio)$/.test(node.dataset.kind);
  const contract = node => {
    const full = $('.chx-full', node);
    if (!full) return;
    full.pause?.();
    full.remove();
    node.classList.remove('chx-expanded', 'chx-loading');
    $('.chx-contract', node)?.remove();
  };
  const expand = node => {
    if ($('.chx-full', node) || !expandable(node)) return;
    const f = fileData(node);
    const m = media(f);
    const thumb = $('.ch-thumb', node);
    const show = () => { node.classList.remove('chx-loading'); node.classList.add('chx-expanded'); };
    if (f.kind === 'image') {
      node.classList.add('chx-loading');
      // shown from the first bytes that say how big it is, as a browser does
      const t = setInterval(() => { if (m.naturalWidth || !m.isConnected) { clearInterval(t); if (m.isConnected) show(); } }, 40);
      m.addEventListener('error', () => { contract(node); flash('The file couldn\'t be loaded.', 'error'); });
      thumb.append(m);
    } else {
      show();
      thumb.append(m);
      $('.ch-filetext', node).append(' ', btn('[close]', () => contract(node), { class: 'chx-btn chx-contract' }));
    }
  };
  let allOpen = false;
  const expandAll = () => {
    allOpen = !allOpen;
    $$('.ch-thread .ch-file').forEach(n => {
      if (!allOpen) contract(n);
      else if (n.dataset.kind === 'image' ? !('spoiler' in n.dataset) || on('expandSpoilers') : n.dataset.kind === 'video' && on('expandVideos')) {
        if (!n.closest('.chx-hidden')) expand(n);
      }
    });
    $('#chx-expandall')?.classList.toggle('on', allOpen);
  };
  let hover = null;
  const closeHover = () => { hover?.pause?.(); hover?.remove(); hover = null; };
  document.addEventListener('mouseover', e => {
    const t = e.target.closest?.('.ch-thumb');
    if (!on('hover') || !t) return;
    const node = t.closest('.ch-file');
    if (node.classList.contains('chx-expanded') || node.dataset.kind === 'audio' || !expandable(node)) return;
    closeHover();
    hover = media(fileData(node));
    hover.classList.add('chx-hover');
    hover.removeAttribute('controls');
    const m = hover;
    const r = t.getBoundingClientRect();
    const right = innerWidth - r.right > r.left;
    m.style.setProperty('--chx-w', `${Math.round((right ? innerWidth - r.right : r.left) - 16)}px`);
    // beside the thumbnail, level with its middle, within the window; shown once its size is known
    const fit = () => {
      if (!(m.naturalWidth || m.videoWidth)) return;
      const y = Math.min((r.top + r.bottom - m.offsetHeight) / 2, innerHeight - m.offsetHeight - 4);
      place(m, right ? r.right + 10 : r.left - 10 - m.offsetWidth, Math.max(barHeight() + 4, y));
      m.classList.add('chx-sized');
    };
    m.addEventListener('loadedmetadata', fit);
    new ResizeObserver(fit).observe(m);
    document.body.append(m);
    t.addEventListener('mouseleave', closeHover, { once: true });
  });

  let gallery = null;
  const closeGallery = () => {
    if (!gallery) return;
    clearInterval(gallery.timer);
    $$('video, audio', gallery.box).forEach(v => v.pause());
    gallery.box.remove();
    gallery = null;
  };
  const openGallery = start => {
    closeGallery();
    const files = $$('.ch-thread .ch-file').filter(n => expandable(n) && !n.closest('.chx-hidden, .chx-inline')).map(fileData);
    if (!files.length) { flash('No files on this page.', 'info'); return; }
    const main = el('div', { class: 'chx-g-main' });
    const thumbs = el('div', { class: 'chx-g-thumbs' });
    const count = el('span');
    const name = el('a', { target: '_blank' });
    const slides = btn('Slideshow', () => g.slideshow());
    const g = {
      at: Math.max(0, files.findIndex(f => f.node === start)), turn: 0, timer: 0,
      show(i) {
        g.at = (i + files.length) % files.length;
        g.turn = 0;
        const f = files[g.at];
        $$('.chx-full', main).forEach(m => { m.pause?.(); m.remove(); });
        const m = media(f);
        m.addEventListener('click', e => { if (f.kind === 'image') { e.preventDefault(); g.show(g.at + 1); } });
        main.append(m);
        main.scrollTo(0, 0);
        name.textContent = f.name;
        name.href = f.url;
        count.textContent = `${g.at + 1} / ${files.length}`;
        $$('button', thumbs).forEach((b, n) => { b.classList.toggle('on', n === g.at); if (n === g.at) b.scrollIntoView({ block: 'nearest' }); });
        const next = files[(g.at + 1) % files.length];
        if (next.kind === 'image') new Image().src = next.url;
      },
      rotate(by) {
        g.turn = (g.turn + by + 360) % 360;
        const m = $('.chx-full', main);
        m.classList.remove('r90', 'r180', 'r270');
        if (g.turn) m.classList.add(`r${g.turn}`);
      },
      slideshow() {
        if (g.timer) { clearInterval(g.timer); g.timer = 0; } else {
          g.timer = setInterval(() => {
            const v = $('video, audio', main);
            if (v && !v.ended && !v.paused) return;
            g.show(g.at + 1);
          }, 4000);
        }
        slides.classList.toggle('on', Boolean(g.timer));
      },
      jump() { const n = files[g.at].node; closeGallery(); scrollToNode(n); },
      pause() { const v = $('video, audio', main); if (v) (v.paused ? v.play() : v.pause()); else g.slideshow(); },
    };
    const fit = btn('Fit', () => { g.box.classList.toggle('fit'); fit.classList.toggle('on', g.box.classList.contains('fit')); }, { class: 'chx-btn on' });
    main.append(el('div', { class: 'chx-g-bar' }, count, name, btn('‹', () => g.show(g.at - 1), { 'aria-label': 'Previous' }), btn('›', () => g.show(g.at + 1), { 'aria-label': 'Next' }), slides, fit, btn('Rotate', () => g.rotate(90)), btn('Go to post', () => g.jump()), btn('Close', closeGallery)));
    main.addEventListener('click', e => { if (e.target === main) closeGallery(); });
    files.forEach((f, i) => {
      const img = $('.ch-thumb img:not(.chx-full)', f.node);
      thumbs.append(el('button', { type: 'button', onclick: () => g.show(i) }, img ? el('img', { src: img.src, alt: f.name || '', loading: 'lazy' }) : (f.name || f.kind)));
    });
    g.box = el('div', { class: 'chx-gallery fit', role: 'dialog', 'aria-label': 'Gallery' }, main, thumbs);
    document.body.append(g.box);
    gallery = g;
    g.show(g.at);
  };

  // The wheel while a file is over the page: the volume of a playing one, wherever the pointer is, and
  // the page behind the gallery stays where it is. (Ctrl + wheel is the browser's zoom.)
  document.addEventListener('wheel', e => {
    if (e.ctrlKey) return;
    const loud = gallery ? $('.chx-g-main video, .chx-g-main audio', gallery.box) : hover?.matches('video') ? hover : null;
    if (gallery) {
      // the strip of thumbnails, and a picture larger than the window, scroll on their own
      const own = e.target.closest?.('.chx-g-thumbs') || (!loud && e.target.closest?.('.chx-g-main'));
      if (own && (own.scrollHeight > own.clientHeight || own.scrollWidth > own.clientWidth)) return;
    } else if (!loud) return;
    e.preventDefault();
    e.stopPropagation();
    if (loud) turn(loud, e);
  }, { capture: true, passive: false });

  // ── windows that can be moved (quick reply, watcher); their place is kept ──
  const makeWindow = (id, title, ...head) => {
    const bar = el('div', { class: 'chx-win-head' }, el('span', { class: 'chx-win-title' }, title), ...head);
    const body = el('div', { class: 'chx-win-body' });
    const win = el('div', { class: 'chx-win', id }, bar, body);
    const fit = (x, y) => {
      win.classList.add('chx-placed');
      place(win, Math.max(0, Math.min(x, innerWidth - win.offsetWidth)), Math.max(0, Math.min(y, innerHeight - bar.offsetHeight)));
    };
    bar.addEventListener('pointerdown', e => {
      if (e.button !== 0 || e.target.closest('button, input, select, a')) return;
      const r = win.getBoundingClientRect();
      const [dx, dy] = [e.clientX - r.left, e.clientY - r.top];
      bar.setPointerCapture(e.pointerId);
      const move = ev => fit(ev.clientX - dx, ev.clientY - dy);
      bar.addEventListener('pointermove', move);
      bar.addEventListener('pointerup', () => {
        bar.removeEventListener('pointermove', move);
        const now = win.getBoundingClientRect();
        store.set(`pos.${id}`, [now.left / innerWidth, now.top / innerHeight]);
      }, { once: true });
    });
    const restore = () => { const p = store.get(`pos.${id}`, null); if (p && win.isConnected) fit(p[0] * innerWidth, p[1] * innerHeight); };
    addEventListener('resize', debounce(restore, 100));
    return { win, body, restore, fit, title: $('.chx-win-title', bar) };
  };

  // ── quick reply ──
  const form = $('#ch-postform');
  const formBox = $('#ch-formbox');
  const canPost = Boolean(form);
  const sizeText = n => { const i = n > 0 ? Math.min(4, Math.floor(Math.log(n) / Math.log(1024))) : 0; return `${Math.round(n / 1024 ** i * 10) / 10} ${['B', 'kB', 'MB', 'GB', 'TB'][i]}`; };
  const maxText = form?.elements.file.dataset.maxText || '';
  // why a file can't be posted here, said as soon as it is picked
  const fileProblem = x => {
    const max = Number(form.elements.file.dataset.max);
    if (max && x.size > max) return `${x.name} is too large (${sizeText(x.size)}). The maximum is ${maxText}.`;
    if (x.type && D.board.mimes?.length && !D.board.mimes.includes(x.type)) return `${x.name}: this board doesn't take ${x.type}.`;
    return '';
  };
  // A guest's password to delete their posts with, kept in this browser and the same in every form
  const passwords = () => $$('#ch-postform [name="password"], #ch-del [name="password"], #chx-qr [name="password"]');
  // (as the default, so a form that is emptied after posting keeps it)
  const fillPasswords = value => passwords().forEach(x => { x.defaultValue = value; x.value = value; });
  document.addEventListener('change', e => {
    if (!passwords().includes(e.target)) return;
    store.set('password', e.target.value);
    fillPasswords(e.target.value);
  });
  fillPasswords(store.get('password', ''));
  let QR = null;
  const buildQR = () => {
    if (QR || !canPost) return QR;
    const isReply = Boolean(form.elements.thread);
    const close = btn('✕', () => closeQR(), { title: 'Close', 'aria-label': 'Close' });
    const w = makeWindow('chx-qr', isReply ? `Reply to No.${threadNo}` : 'New thread', close);
    const name = form.elements.name ? el('input', { type: 'text', name: 'name', placeholder: 'Name', maxlength: '150', 'aria-label': 'Name' }) : null;
    // An admin on a board that shows the account's name: it is in the field, another one is kept apart
    // from the name used on the other boards
    const ownName = form.elements.name?.defaultValue || '';
    const nameKey = ownName ? 'nameAccount' : 'name';
    if (name) name.value = ownName;
    // a board that shows the account's name: there to see, not to change
    const fixed = $('#ch-account-name', form)?.textContent;
    const shownName = fixed ? el('input', { type: 'text', value: fixed, disabled: '', title: 'Your posts here show the name of your account', 'aria-label': 'Name' }) : name;
    const options = el('input', { type: 'text', name: 'options', placeholder: 'Options', maxlength: '40', 'aria-label': 'Options' });
    const sub = isReply ? null : el('input', { type: 'text', name: 'sub', placeholder: 'Subject', maxlength: '100', 'aria-label': 'Subject' });
    const com = el('textarea', { name: 'com', placeholder: 'Comment', 'aria-label': 'Comment' });
    const password = form.elements.password ? el('input', { type: 'password', name: 'password', placeholder: 'Password, to delete the post later', maxlength: '100', autocomplete: 'off', title: form.elements.password.title, 'aria-label': 'Password to delete the post' }) : null;
    const count = el('span', { class: 'chx-qr-count' });
    const file = el('input', { type: 'file', class: 'chx-hide', accept: form.elements.file.getAttribute('accept') || '' });
    const fname = btn('', () => file.click(), { class: 'chx-fname', title: 'Pick a file' });
    const spoiler = el('input', { type: 'checkbox' });
    const cap = form.elements.capcode ? el('input', { type: 'checkbox' }) : null;
    if (cap) {
      cap.checked = store.get('capcode', false) === true;
      cap.addEventListener('change', () => store.set('capcode', cap.checked));
    }
    const clear = btn('✕', () => { picked = null; draw(); }, { title: 'Remove the file', 'aria-label': 'Remove the file' });
    const captcha = el('div', { class: 'chx-captcha' });
    const send = el('button', { type: 'submit', class: 'ch-btn' }, 'Submit');
    const warn = el('div', { class: 'chx-warn', role: 'status' });
    const pngs = !D.board.mimes?.length || D.board.mimes.includes('image/png');
    const draws = async () => { const x = await drawPad(picked); if (x) takeFile(x); };
    const more = el('div', { class: 'chx-qr-more', hidden: true }, el('label', { class: 'ch-inline-check' }, spoiler, ' Spoiler'));
    const capLine = cap ? el('label', { class: 'ch-inline-check chx-qr-cap' }, cap, ' Show ', $('strong', form.elements.capcode.parentElement).cloneNode(true)) : null;
    const plus = icon('square-plus', 'More: spoiler', () => { more.hidden = !more.hidden; plus.setAttribute('aria-expanded', String(!more.hidden)); });
    plus.setAttribute('aria-expanded', 'false');
    const f = el('form', {},
      el('div', { class: 'chx-qr-line' }, shownName, options), capLine, sub ? el('div', { class: 'chx-qr-line' }, sub) : null,
      password ? el('div', { class: 'chx-qr-line' }, password) : null,
      el('div', { class: 'chx-qr-text' }, com, count), captcha,
      el('div', { class: 'chx-qr-file' }, btn('Files', () => file.click(), { class: 'ch-btn' }),
        el('div', { class: 'chx-qr-picked' }, fname, clear, pngs ? icon('pen-to-square', 'Draw (on the picked picture, if there is one)', () => draws()) : null,
          plus), send), more, warn, file);
    w.body.append(f);
    if (password) password.value = password.defaultValue = form.elements.password.value;

    let picked = null; // the file
    let sending = null;
    let until = store.get(`cool.${isReply ? 'r' : 't'}`, 0);
    const draw = () => {
      fname.textContent = picked ? `${picked.name} (${sizeText(picked.size)})` : (maxText ? `Max ${maxText}` : 'No selected file');
      clear.hidden = !picked;
      count.textContent = com.value.length ? String(com.value.length) : '';
      label();
    };
    // one post, one file: another one takes its place
    const takeFile = x => {
      if (!x) return;
      const problem = fileProblem(x);
      if (problem) { say(problem); return; }
      picked = x;
      say('');
      draw();
    };
    const say = t => { warn.textContent = t || ''; };
    const left = () => Math.ceil((until - Date.now()) / 1000);
    let ticking = 0;
    const label = () => {
      const s = left();
      send.textContent = sending ? `${sending.progress || 0}%` : (on('cooldown') && s > 0 ? `Submit (${s})` : 'Submit');
      if (s > 0 && !ticking) ticking = setInterval(() => { label(); if (left() <= 0) { clearInterval(ticking); ticking = 0; if (QR.queued) submit(); } }, 500);
    };
    const cool = seconds => { until = Date.now() + seconds * 1000; store.set(`cool.${isReply ? 'r' : 't'}`, until); };
    const needCaptcha = async () => {
      // Always a new one: the widget draws itself again each time it is put into the page, so one
      // that is moved (or closed and opened with this window) shows everything twice
      const own = $('.ch-row-cap :is(cap-widget, cap-letters)', form);
      if (!own && !D.capWidget) return;
      if (!window.f0ckCapLoad) await new Promise((ok, no) => { document.head.append(el('script', { src: '/s/cap/cap-config.js', onload: ok, onerror: no })); });
      const widget = own ? own.cloneNode(false) : new DOMParser().parseFromString(D.capWidget, 'text/html').body.firstElementChild;
      captcha.replaceChildren(widget);
      window.f0ckCapLoad(widget).catch(() => say('The captcha didn\'t load.'));
    };
    const submit = async () => {
      if (sending) { sending.xhr?.abort(); return; }
      if (on('cooldown') && left() > 0) { QR.queued = !QR.queued; say(QR.queued ? 'Will be posted when the wait is over. Click again to stop.' : ''); label(); return; }
      QR.queued = false;
      const p = { com: com.value, sub: sub?.value || '', file: picked };
      if (!isReply && !p.file && !D.board.text_threads) { say('A new thread needs a file.'); return; }
      if (!p.com.trim() && !p.sub.trim() && !p.file) { say('Write something or pick a file.'); return; }
      const data = new FormData();
      data.set('csrf_token', csrf());
      data.set('board', form.elements.board.value);
      if (isReply) data.set('thread', form.elements.thread.value);
      if (name) data.set('name', name.value);
      data.set('options', options.value);
      if (sub) data.set('sub', p.sub);
      data.set('com', p.com);
      if (spoiler.checked) data.set('spoiler', '1');
      if (cap?.checked) data.set('capcode', '1');
      if (password) data.set('password', password.value);
      if (p.file) data.set('file', p.file, on('randomName') ? `${Date.now()}${Math.floor(Math.random() * 900 + 100)}${(p.file.name.match(/\.\w+$/) || [''])[0]}` : p.file.name);
      const token = $('input[name="cap-token"]', captcha)?.value;
      if (token) data.set('cap-token', token);
      say('');
      sending = { progress: 0 };
      label();
      const res = await new Promise(done => {
        const xhr = sending.xhr = new XMLHttpRequest();
        xhr.open('POST', '/api/v2/boards/post');
        xhr.setRequestHeader('Accept', 'application/json');
        xhr.setRequestHeader('X-CSRF-Token', csrf());
        xhr.upload.onprogress = e => { if (sending && e.lengthComputable) { sending.progress = Math.floor(e.loaded / e.total * 100); label(); } };
        xhr.onload = () => { try { done(JSON.parse(xhr.responseText)); } catch { done({ success: false, msg: `The server answered ${xhr.status}.` }); } };
        xhr.onerror = () => done({ success: false, msg: 'The connection failed. Nothing was posted.' });
        xhr.onabort = () => done({ success: false, msg: 'Stopped.' });
        xhr.send(data);
      });
      sending = null;
      if (!res.success) {
        if (res.banned) { say(res.msg); toBanned(); return; }
        if (res.wait) cool(res.wait);
        if (res.captcha_required) {
          if (res.captcha_required !== 'board' && window.f0ckCaptchaGate && window.f0ckSession?.logged_in !== false && $('#cap-gate-template')) {
            try { await window.f0ckCaptchaGate(res.captcha_required); submit(); return; } catch { /* closed */ }
          } else await needCaptcha();
        }
        label();
        say(res.msg || 'Posting failed.');
        return;
      }
      if (name && on('rememberName')) store.set(nameKey, name.value === ownName ? null : name.value);
      if (on('rememberOptions')) store.set('options', options.value); else options.value = '';
      captcha.replaceChildren();
      if (!D.staff) cool(isReply ? D.board.reply_cooldown : D.board.thread_cooldown);
      if (!res.pending) learnYou([keyOf(res.no, res.board)]);
      com.value = '';
      if (sub) sub.value = '';
      spoiler.checked = false;
      picked = null;
      draw();
      if (res.pending) { flash(res.msg, 'success'); closeQR(true); return; }
      if (isReply ? on('autoWatchReply') : on('autoWatch')) watch(isReply ? { ...D.thread, last_no: res.no } : { no: res.no, board: res.board, title: p.sub, teaser: p.com, url: res.url.split('#')[0], last_no: res.no });
      else if (!isReply && on('watcher')) tellAccount(keyOf(res.no, res.board), false); // (the server follows one's own threads)
      if (!isReply) {
        if (on('qrOpenAfter')) { location.href = res.url; return; }
        flash('Thread posted.', 'success');
      }
      if (inThread) update();
      if (!on('qrPersistent')) closeQR(true);
    };
    f.addEventListener('submit', e => { e.preventDefault(); submit(); });
    // pulling the field's corner makes the window grow to the right and down: it has to hang on its
    // left top corner for that, and to be on the screen again afterwards
    com.addEventListener('pointerdown', () => {
      const here = () => { const r = w.win.getBoundingClientRect(); w.fit(r.left, r.top); };
      here();
      addEventListener('pointerup', here, { once: true });
    });
    com.addEventListener('input', () => { count.textContent = com.value.length ? String(com.value.length) : ''; });
    file.addEventListener('change', () => { takeFile(file.files[0]); file.value = ''; });
    com.addEventListener('paste', e => {
      const pasted = e.clipboardData?.files[0];
      if (pasted) { e.preventDefault(); takeFile(pasted); }
    });
    if (name && on('rememberName')) name.value = store.get(nameKey, null) ?? ownName;
    if (on('rememberOptions')) options.value = store.get('options', '');
    if ($('.ch-row-cap :is(cap-widget, cap-letters)', form)) needCaptcha();
    addEventListener('beforeunload', e => { if (!leaving && on('leaveWarning') && QR.open && (com.value.trim() || picked)) e.preventDefault(); });
    const insert = text => {
      const [s, end] = [com.selectionStart, com.selectionEnd];
      com.setRangeText(text, s, end, 'end');
      com.dispatchEvent(new Event('input'));
    };
    QR = {
      ...w, com, options, renewCaptcha: () => { if (captcha.firstChild) needCaptcha(); }, submit, insert, takeFile, say, draw, open: false, queued: false,
      wrap(a, b) { const [s, e] = [com.selectionStart, com.selectionEnd]; com.setRangeText(a + com.value.slice(s, e) + b, s, e, 'end'); com.focus(); com.setSelectionRange(s + a.length, e + a.length); },
      sage() { options.value = /\bsage\b/.test(options.value) ? options.value.replace(/\s*\bsage\b/, '') : `${options.value} sage`.trim(); },
    };
    draw();
    return QR;
  };
  // a small drawing pad; gives a PNG, or nothing when it was closed. `on`: a picture to draw on
  const drawPad = async on => {
    if (dialog) return null;
    const under = on?.type.startsWith('image/') ? await createImageBitmap(on).catch(() => null) : null;
    const scale = under ? Math.min(1, 2000 / Math.max(under.width, under.height)) : 1;
    const c = el('canvas', { class: 'chx-pad', width: under ? Math.round(under.width * scale) : 640, height: under ? Math.round(under.height * scale) : 480, 'aria-label': 'Drawing' });
    const g = c.getContext('2d');
    const color = el('input', { type: 'color', value: '#000000', 'aria-label': 'Colour' });
    const size = el('input', { type: 'range', min: '1', max: '60', value: '4', 'aria-label': 'Brush size' });
    const strokes = [];
    const paint = () => {
      g.fillStyle = '#fff';
      g.fillRect(0, 0, c.width, c.height);
      if (under) g.drawImage(under, 0, 0, c.width, c.height);
      g.lineCap = g.lineJoin = 'round';
      for (const s of strokes) {
        g.strokeStyle = s.color;
        g.lineWidth = s.size;
        g.beginPath();
        g.moveTo(...s.at[0]);
        for (const p of s.at) g.lineTo(...p);
        g.stroke();
      }
    };
    const at = e => { const r = c.getBoundingClientRect(); return [(e.clientX - r.left) * c.width / r.width, (e.clientY - r.top) * c.height / r.height]; };
    let now = null;
    c.addEventListener('pointerdown', e => { if (e.button) return; c.setPointerCapture(e.pointerId); strokes.push(now = { color: color.value, size: Number(size.value), at: [at(e)] }); paint(); });
    c.addEventListener('pointermove', e => { if (now) { now.at.push(at(e)); paint(); } });
    for (const end of ['pointerup', 'pointercancel']) c.addEventListener(end, () => { now = null; });
    paint();
    return new Promise(done => {
      const close = x => { closeSettings(); done(x); };
      const cancel = async () => { if (!strokes.length || await window.f0ckAsk('Throw this drawing away?', { yes: 'Throw away' })) close(null); };
      const use = () => c.toBlob(b => close(b && new File([b], `${(under && on.name.replace(/\.\w+$/, '')) || 'drawing'}.png`, { type: 'image/png' })), 'image/png');
      dialog = el('div', { class: 'chx-overlay' }, el('div', { class: 'chx-dialog chx-draw', role: 'dialog', 'aria-modal': 'true', 'aria-label': 'Draw' },
        el('nav', {}, color, size, btn('Undo', () => { strokes.pop(); paint(); }), btn('Clear', () => { strokes.length = 0; paint(); }), btn('Use it', use), btn('✕', cancel, { class: 'chx-btn chx-close', title: 'Close', 'aria-label': 'Close' })),
        el('div', { class: 'chx-dialog-body' }, c)));
      dialog.chxFinish = cancel;
      document.body.append(dialog);
    });
  };
  const openQR = focus => {
    if (!canPost) { if (D.board) flash($('.ch-closed')?.textContent.trim() || 'You can\'t post here.', 'error'); return null; }
    if (!on('qr')) { formBox.open = true; form.elements.com.focus(); return null; }
    buildQR();
    if (!QR.open) { QR.renewCaptcha(); document.body.append(QR.win); QR.open = true; QR.restore(); }
    if (focus !== false) QR.com.focus();
    return QR;
  };
  const closeQR = async keep => {
    if (!QR?.open) return;
    if (!keep && QR.com.value.trim() && on('leaveWarning') && !await window.f0ckAsk('Throw this post away?', { yes: 'Throw away' })) return;
    if (!keep) QR.com.value = '';
    QR.win.remove();
    QR.open = false;
  };
  const quote = (no, thread) => {
    // the number of a thread on the board's page: over there
    if (!inThread) { location.href = `${base}/thread/${thread}?quote=${no}#q${no}`; return; }
    const sel = getSelection();
    const text = sel && !sel.isCollapsed && sel.anchorNode?.parentElement?.closest(`#pc${no} .ch-msg`) ? sel.toString().trim() : '';
    const add = `>>${no}\n${text ? `${text.split('\n').map(l => `>${l}`).join('\n')}\n` : ''}`;
    if (!on('qr')) {
      const t = form?.elements.com;
      if (!t) return;
      formBox.open = true;
      t.focus();
      t.setRangeText(add, t.selectionStart, t.selectionEnd, 'end');
      return;
    }
    const q = openQR();
    if (!q) return;
    const s = q.com.selectionStart;
    q.insert((s && q.com.value[s - 1] !== '\n' ? '\n' : '') + add);
  };

  // ── thread watcher ──
  let watched = store.map('watch');
  const saveWatch = () => { store.set('watch', watched); drawWatcher(); };
  let watcher = null;
  let watcherCount = null;
  const isWatched = no => Boolean(watched[keyOf(no)]);
  // Logged in, the account follows the watched threads: it gets a notification for every reply, and the list
  // is the same in every browser. `watchSync`: what each account was known to follow, which tells a thread
  // that was added here from one that was dropped elsewhere.
  const account = D.account || '';
  const synced = change => {
    const all = store.get('watchSync', {});
    const set = new Set(all[account] || []);
    change?.(set);
    all[account] = [...set];
    if (change) store.set('watchSync', all);
    return set;
  };
  const tellAccount = async (key, yes) => {
    if (!account) return;
    // until it is said: a new one here, or one to drop (syncWatch tries again)
    synced(s => (yes ? s.delete(key) : s.add(key)));
    const [board, no] = key.split('/');
    try {
      await api('/api/v2/boards/subscribe', { board, no, watch: yes ? '1' : '0' });
      synced(s => (yes ? s.add(key) : s.delete(key)));
    } catch { /* next time */ }
  };
  const syncWatch = async () => {
    if (!account) return;
    const d = await api('/api/v2/boards/watched');
    watched = store.map('watch');
    const known = synced();
    const read = store.map('read');
    const there = new Map(d.threads.map(t => [keyOf(t.no, t.board), t]));
    const drop = [];
    const add = [];
    there.forEach((t, key) => {
      if (watched[key]) return;
      if (known.has(key)) drop.push(key);
      else watched[key] = { board: t.board, title: t.title || t.teaser || `No.${t.no}`, url: t.url, last: read[key] || t.last_no, new: 0, quotes: 0, by: account };
    });
    Object.entries(watched).forEach(([key, t]) => {
      // (another account's on this browser aren't this one's)
      if (there.has(key) || t.gone || t.archived || (t.by && t.by !== account)) return;
      if (!known.has(key)) { t.by = account; add.push(key); } else if (key !== threadKey) delete watched[key];
    });
    synced(s => { s.clear(); there.forEach((_, key) => s.add(key)); });
    saveWatch();
    for (const key of drop) await tellAccount(key, false);
    for (const key of add.slice(0, 30)) await tellAccount(key, true);
  };
  const watch = t => {
    if (!on('watcher')) return;
    const key = keyOf(t.no, t.board);
    const old = watched[key];
    watched[key] = { board: t.board, title: t.title || t.teaser || `No.${t.no}`, url: t.url, last: Math.max(t.last_no || t.no, old?.last || 0), new: 0, quotes: 0, by: account || undefined };
    saveWatch();
    tellAccount(key, true);
  };
  const unwatch = key => { delete watched[key]; saveWatch(); tellAccount(key, false); };
  const toggleWatch = t => (isWatched(t.no) ? unwatch(keyOf(t.no)) : watch(t));
  const threadInfo = node => {
    const no = Number(node.dataset.no);
    if (inThread) return { ...D.thread, last_no: lastNo() };
    const p = info($('.ch-pc-op', node) || node);
    return { no, board: D.board.slug, title: p.subject || p.comment.trim().slice(0, 80), url: `${base}/thread/${no}`, last_no: Number(node.dataset.last) || no };
  };
  const drawWatcher = () => {
    const list = Object.entries(watched).sort((a, b) => a[1].board.localeCompare(b[1].board) || b[0].split('/')[1] - a[0].split('/')[1]);
    const unread = list.reduce((n, [, t]) => n + (t.new || 0), 0);
    const quotes = list.reduce((n, [, t]) => n + (t.quotes || 0), 0);
    if (watcherCount) {
      watcherCount.textContent = unread ? ` ${unread}` : '';
      watcherCount.closest('button').classList.toggle('on', on('watchQuotes') && quotes > 0);
    }
    $$('.chx-watchbtn').forEach(b => { const w = isWatched(b.dataset.no); b.classList.toggle('on', w); b.textContent = w ? '★' : '☆'; b.title = w ? 'Stop watching' : 'Watch this thread'; });
    if (!watcher) return;
    watcher.body.replaceChildren(...(list.length ? list.map(([key, t]) => el('div', { class: `chx-w-row${key === threadKey ? ' here' : ''}${t.gone || t.archived ? ' dead' : ''}${on('watchQuotes') && t.quotes ? ' you' : ''}` },
      btn('✕', () => unwatch(key), { 'aria-label': 'Stop watching' }),
      el('span', { class: 'chx-w-n' }, t.new ? `(${t.new})` : ''),
      el('a', { href: t.gone ? '#' : t.url, title: `${t.title}${t.gone ? ' (deleted)' : t.archived ? ' (archived)' : t.page ? ` (page ${t.page} of ${t.pages})` : ''}` }, `/${t.board}/ - ${t.title}`)))
      : [el('div', { class: 'chx-w-row' }, 'Nothing watched. The star of a thread puts it here.')]));
  };
  const refreshWatcher = async force => {
    const list = Object.entries(watched).filter(([key, t]) => !t.gone && !t.archived && key !== threadKey);
    // one tab asks, the others read the result from the storage
    if ((!list.length && !account) || (!force && Date.now() - store.get('watchAt', 0) < 55000)) return;
    store.set('watchAt', Date.now());
    try {
      for (let i = 0; i < list.length; i += 50) {
        const part = list.slice(i, i + 50);
        const d = await api(`/api/v2/boards/watch?t=${part.map(([key, t]) => `${key}:${t.last}`).join(',')}`);
        watched = store.map('watch');
        for (const [asked, r] of Object.entries(d.threads)) {
          if (!watched[asked]) continue;
          const no = r.key || asked;
          if (no !== asked) { // the thread was moved to another board
            watched[no] = { ...watched[asked], last: r.last };
            delete watched[asked];
          }
          if (on('notify') && r.quotes > (watched[no].quotes || 0)) notifyDesktop(`Reply to you on /${r.board}/`, watched[no].title, r.url);
          if ((r.gone || r.archived) && on('watchPrune')) delete watched[no];
          else Object.assign(watched[no], r.gone ? { gone: true } : { new: r.new, quotes: r.quotes, archived: r.archived, page: r.page, pages: r.pages, url: r.url, board: r.board });
        }
      }
      saveWatch();
      await syncWatch();
    } catch { /* next time */ }
  };
  const toggleWatcher = () => {
    if (!watcher) {
      watcher = makeWindow('chx-watcher', 'Watched threads', btn('↻', () => refreshWatcher(true), { title: 'Update', 'aria-label': 'Update' }),
        btn('clean', () => { Object.keys(watched).forEach(n => { if (watched[n].gone || watched[n].archived) delete watched[n]; }); saveWatch(); }, { title: 'Forget archived and deleted threads' }),
        btn('✕', () => toggleWatcher(), { 'aria-label': 'Close' }));
    }
    const show = !watcher.win.isConnected;
    if (show) { document.body.append(watcher.win); watcher.restore(); drawWatcher(); } else watcher.win.remove();
    store.set('watcherOpen', show);
  };
  const notifyDesktop = (title, body, url) => {
    if (!('Notification' in window) || Notification.permission !== 'granted') return;
    const n = new Notification(title, { body, icon: '/s/fe/chan/img/favicon-you.svg', tag: url });
    n.onclick = () => { window.focus(); if (url && !location.pathname.endsWith(url)) location.href = url; n.close(); };
  };
  const addWatchButtons = scope => {
    if (!on('watcher') || !on('watchStar')) return;
    $$('.ch-thread, .ch-ct', scope).forEach(t => {
      if ($('.chx-watchbtn', t)) return;
      const b = btn('☆', e => { e.preventDefault(); toggleWatch(threadInfo(t)); }, { class: 'chx-watchbtn', data: { no: t.dataset.no } });
      if (t.matches('.ch-ct')) t.append(b); else $('.ch-pc-op .ch-info', t)?.prepend(b);
    });
  };

  // ── an open thread: new posts, what is read, the numbers ──
  const lastNo = () => Math.max(threadNo, ...mainPosts().map(p => Number(p.id.slice(2))));
  const saveRead = () => {
    const read = store.map('read');
    delete read[threadKey]; // (put in again as the newest)
    read[threadKey] = seen;
    store.set('read', store.trim(read, 1000));
  };
  let seen = 0; // the last number read here
  let unread = [];
  let dead = false;
  const baseTitle = document.title;
  const favicon = $('link[rel="icon"]');
  const faviconSrc = favicon?.href;
  const drawUnread = () => {
    if (!inThread) return;
    const quotes = unread.some(pc => $('.ch-post', pc)?.classList.contains('chx-quotesyou'));
    document.title = `${on('unreadCount') && unread.length ? `(${unread.length}) ` : ''}${dead ? '[archived] ' : ''}${baseTitle}`;
    if (favicon && on('unreadFavicon')) favicon.href = dead ? '/s/fe/chan/img/favicon-dead.svg' : quotes ? '/s/fe/chan/img/favicon-you.svg' : unread.length ? '/s/fe/chan/img/favicon-new.svg' : faviconSrc;
  };
  const drawLine = () => {
    $('.chx-unread-line')?.remove();
    if (on('unreadLine') && unread.length && !root.classList.contains('chx-threading') && unread[0].previousElementSibling) unread[0].before(el('div', { class: 'chx-unread-line' }));
  };
  const markRead = () => {
    if (!inThread || document.hidden || !unread.length) return;
    const before = unread.length;
    // read: everything whose end has been on the screen
    while (unread.length && (unread[0].classList.contains('chx-hidden') || unread[0].getBoundingClientRect().bottom <= innerHeight)) seen = Math.max(seen, Number(unread.shift().id.slice(2)));
    if (unread.length === before) return;
    saveRead();
    const w = watched[threadKey];
    if (w) { w.last = seen; w.new = unread.length; w.quotes = 0; saveWatch(); }
    drawUnread();
  };
  const drawStats = t => {
    Object.assign(D.thread, t);
    const put = (c, v, warn) => $$(`.ch-st-${c}`).forEach(n => { n.textContent = v; n.classList.toggle('ch-limit', Boolean(warn)); });
    put('r', t.replies, t.bump_limit);
    put('f', t.files, t.image_limit);
    put('p', t.posters);
    const last = t.page && t.pages && t.page >= t.pages;
    if (t.page) put('pg', t.page, last);
    if (on('stats')) $$('.ch-stats').forEach(n => { n.title = `${t.replies} replies, ${t.files} files, ${t.posters} posters${t.page ? `, page ${t.page} of ${t.pages}` : ''}${t.bump_limit ? '; bump limit reached' : ''}${last ? '; about to be archived' : ''}`; });
  };
  const drawUpdater = () => {
    if (!on('updater') || dead) return;
    $$('.ch-updater').forEach(box => box.replaceChildren('[', btn('Update', update), '] [',
      el('label', {}, el('input', { type: 'checkbox', checked: on('autoUpdate'), onchange: e => { conf.autoUpdate = e.target.checked; save(); $$('.ch-updater input').forEach(i => { i.checked = e.target.checked; }); tick(); } }), 'Auto'), '] ', el('span', { class: 'chx-upd' })));
  };
  const updaterSays = text => $$('.chx-upd').forEach(n => { n.textContent = text; });
  let nextAt = 0;
  let quiet = 0;
  let updating = null;
  let stale = false;
  let again = false;
  const interval = () => {
    const s = Math.max(5, Number(conf.interval) || 30);
    // nothing new, or in the background: ask less often (live events still come at once)
    return Math.min(600, s * (1 + Math.min(quiet, 10) * 0.5) * (document.hidden ? 2 : 1));
  };
  // what a moderator wrote under a post since the page was opened (snippets/posts.html)
  const banNote = (pc, text) => {
    const old = $('.ch-bannote', $('.ch-post', pc));
    if ((old?.textContent || '') === text) return;
    old?.remove();
    // (behind the post's own text, not one quoted inline in it)
    if (text) $('.ch-post', pc).append(el('p', { class: 'ch-bannote' }, text));
  };
  const update = () => {
    if (!inThread) return refreshIndex();
    if (updating) { again = true; return updating; }
    updaterSays('…');
    updating = (async () => {
      try {
        const atBottom = innerHeight + scrollY >= document.body.scrollHeight - 60;
        const d = await api(`/api/v2/boards/${D.board.slug}/thread/${threadNo}?after=${lastNo()}`);
        const section = $('.ch-thread');
        const fresh = nodes(d.html).filter(n => n.id && !document.getElementById(n.id));
        if (fresh.length) {
          section.append(...fresh);
          initPosts(fresh, true);
          if (root.classList.contains('chx-threading')) threadQuotes(fresh);
          const news = fresh.filter(pc => !('you' in $('.ch-post', pc).dataset));
          fresh.forEach(pc => { if (!unread.length && !news.includes(pc)) seen = Math.max(seen, Number(pc.id.slice(2))); });
          const hadLine = unread.length > 0;
          unread.push(...news.filter(pc => !pc.classList.contains('chx-hidden')));
          if (!hadLine) drawLine();
          const mine = news.filter(pc => $('.ch-post', pc).classList.contains('chx-quotesyou'));
          if (document.hidden && news.length && on('beep') && (!on('beepQuotesOnly') || mine.length)) beep();
          if (document.hidden && on('notify')) mine.forEach(pc => notifyDesktop('Reply to you', info(pc).comment.slice(0, 120), `${D.thread.url}#p${pc.id.slice(2)}`));
          if (on('autoScroll') && atBottom) scrollTo(0, document.body.scrollHeight);
          prune();
          quiet = 0;
        } else quiet++;
        const live = new Set(d.live);
        mainPosts().forEach(pc => {
          const no = Number(pc.id.slice(2));
          if (live.has(no) || no === threadNo || pc.dataset.gone) return;
          pc.dataset.gone = '1';
          $('.ch-nameblock', pc)?.append(el('strong', { class: 'ch-limit' }, ' [Deleted]'));
        });
        mainPosts().forEach(pc => banNote(pc, d.notes?.[pc.id.slice(2)] || ''));
        const wasDead = dead;
        dead = d.thread.archived;
        drawStats(d.thread);
        if (dead && !wasDead) { closeQR(true); $$('.ch-updater').forEach(b => b.replaceChildren()); $('.ch-filereply')?.remove(); $('.ch-bottomreply')?.replaceChildren(); }
        markRead();
        drawUnread();
      } catch (err) {
        if (err.data?.gone) {
          dead = true;
          updaterSays('Thread deleted');
          drawUnread();
        } else {
          quiet++;
          // the site was updated since this page was opened
          if (err.status === 404 || err.status === 409) stale = true;
        }
      } finally {
        updating = null;
        nextAt = Date.now() + interval() * 1000;
        if (again) { again = false; update(); }
      }
    })();
    return updating;
  };
  const tick = () => {
    if (!inThread || dead || updating) return;
    if (stale) { updaterSays('The site was updated. Please reload the page.'); return; }
    if (!on('autoUpdate')) { updaterSays(''); return; }
    const s = Math.ceil((nextAt - Date.now()) / 1000);
    if (s <= 0) update(); else updaterSays(String(s));
  };

  // ── replies under the post they answer ──
  const threadQuotes = pcs => {
    pcs.forEach(pc => {
      if (pc.classList.contains('ch-pc-op')) return;
      const no = Number(pc.id.slice(2));
      const to = info(pc).quotes.filter(q => q !== threadNo && q < no && pcOf(q)?.closest('.ch-thread'));
      if (!to.length) return;
      const parent = pcOf(Math.max(...to));
      let box = parent.nextElementSibling;
      if (!box?.classList.contains('chx-threaded')) { box = el('div', { class: 'chx-threaded' }); parent.after(box); }
      box.append(pc);
    });
  };
  const setThreading = yes => {
    if (!inThread) return;
    const section = $('.ch-thread');
    const pcs = mainPosts().sort((a, b) => a.id.slice(2) - b.id.slice(2));
    section.append(...pcs);
    $$('.chx-threaded', section).forEach(b => b.remove());
    root.classList.toggle('chx-threading', yes);
    if (yes) threadQuotes(pcs);
    drawLine();
  };

  // ── only the last replies of a long thread ──
  let pruned = true;
  const prune = () => {
    if (!inThread || !on('replyPruning')) return;
    const keep = Math.max(1, Number(conf.keepReplies) || 30);
    const list = mainPosts().filter(pc => pc.classList.contains('ch-pc-reply'));
    const cut = Math.max(0, list.length - keep);
    // never what is still unread
    list.forEach((pc, i) => pc.classList.toggle('chx-hide', pruned && i < cut && !unread.includes(pc)));
    let note = $('#chx-prune');
    if (!note) { note = el('p', { class: 'ch-omitted', id: 'chx-prune' }); $('.ch-pc-op')?.after(note); }
    note.hidden = !cut;
    note.replaceChildren(btn(pruned ? `[+] ${cut} older replies` : '[−] Only the last replies', () => { pruned = !pruned; prune(); }));
  };

  // ── the board's page: more threads, expanding, refreshing ──
  let loadedPage = D.page || 1;
  let lastPage = D.pages || 1;
  let loading = false;
  const readPage = async url => {
    const res = await fetch(url, { credentials: 'same-origin', cache: 'no-store', headers: { Accept: 'text/html' } });
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    return new DOMParser().parseFromString(await res.text(), 'text/html');
  };
  const sortParam = () => (D.order && D.order !== 'bump' ? `?sort=${D.order}` : '');
  const initThreads = scope => {
    initPosts(mainPosts(scope));
    addWatchButtons(scope);
    $$('.ch-thread', scope).forEach(t => {
      if (inThread || t.dataset.chx) return;
      t.dataset.chx = '1';
      if (on('threadHiding') && on('threadHideButton')) t.prepend(btn('−', () => toggleThread(Number(t.dataset.no)), { class: 'chx-hidebtn', title: 'Hide this thread' }));
      const omitted = $('.ch-omitted', t);
      if (omitted && on('threadExpansion')) omitted.prepend(btn('[+]', () => expandThread(t), { title: 'Show all replies' }), ' ');
      if (on('openNewTab')) $$('.ch-replylink a, .ch-omitted a', t).forEach(a => { a.target = '_blank'; });
    });
    if (on('openNewTab')) $$('.ch-ct-img', scope).forEach(a => { a.target = '_blank'; });
    drawWatcher();
  };
  const expandThread = async t => {
    const box = $('.ch-replies', t);
    if (t.chxShort) { box.replaceChildren(...t.chxShort); t.chxShort = null; $('.ch-omitted-n', t).hidden = false; return; }
    try {
      const d = await api(`/api/v2/boards/${D.board.slug}/thread/${t.dataset.no}?after=${t.dataset.no}`);
      t.chxShort = [...box.childNodes];
      const all = nodes(d.html);
      box.replaceChildren(...all);
      $('.ch-omitted-n', t).hidden = true;
      initPosts(all, true);
    } catch (err) { flash(err.message, 'error'); }
  };
  const loadNext = async () => {
    if (loading || loadedPage >= lastPage) return false;
    loading = true;
    try {
      const doc = await readPage(`${base}/${loadedPage + 1}${sortParam()}`);
      const box = $('#ch-threads');
      const add = [...$('#ch-threads', doc).children].map(n => document.importNode(n, true));
      // a thread that moved while reading isn't shown twice
      const dup = new Set(add.filter(n => n.id && document.getElementById(n.id)));
      const fresh = add.filter((n, i) => !dup.has(n) && !dup.has(add[i - 1]) && !n.classList.contains('ch-none'));
      box.append(...fresh);
      loadedPage++;
      initThreads(box);
      return true;
    } catch (err) { flash(`Loading page ${loadedPage + 1} failed.`, 'error'); return false; } finally { loading = false; }
  };
  const applyMode = async () => {
    if (!inIndex) return;
    root.classList.toggle('chx-endless', conf.indexMode !== 'paged');
    if (conf.indexMode === 'all') while (await loadNext()) { /* the next one */ }
  };
  const setMode = m => {
    conf.indexMode = m;
    save();
    if (m === 'catalog') { location.href = `${base}/catalog${sortParam()}`; return; }
    if (!inIndex) { location.href = base; return; }
    if (m === 'paged') refreshIndex(); else applyMode();
    drawControls();
  };
  const refreshIndex = async () => {
    if (!D.board || inThread) return;
    try {
      const doc = await readPage(location.pathname + location.search);
      const [cur, next] = [$('#ch-threads'), $('#ch-threads', doc)];
      if (!cur || !next) return;
      cur.replaceWith(document.importNode(next, true));
      const [pl, pn] = [$('#ch-pagelist'), $('#ch-pagelist', doc)];
      if (pl && pn) pl.replaceWith(document.importNode(pn, true));
      loadedPage = D.page || 1;
      $('#chx-newnote')?.remove();
      initThreads($('#ch-threads'));
      applyMode();
    } catch { flash('The page couldn\'t be refreshed.', 'error'); }
  };
  const go = async url => {
    history.pushState({ chx: 1 }, '', url);
    const u = new URL(url, location.href);
    D.order = u.searchParams.get('sort') || 'bump';
    D.page = Number(u.pathname.split('/')[2]) || 1;
    await refreshIndex();
  };

  // ── catalog: hidden and pinned threads, filters, search as one types ──
  const pinned = store.map('pinned');
  let showHidden = false;
  const refreshCatalog = () => {
    if (!inCatalog) return;
    const q = ($('#ch-orderform input[name="q"]')?.value || '').trim().toLowerCase();
    let gone = 0;
    const box = $('#ch-threads');
    const cards = $$('.ch-ct', box);
    const top = [];
    cards.forEach(c => {
      const no = Number(c.dataset.no);
      const p = info(c);
      const f = applyFilters(p);
      const hide = hiddenThreads[keyOf(no)] === undefined ? Boolean(f.hide) : hiddenThreads[keyOf(no)] > 0;
      const found = !q || `${p.subject} ${p.comment} ${p.name} ${p.files[0]?.name || ''}`.toLowerCase().includes(q);
      if (hide) gone++;
      c.classList.toggle('chx-hidden', !found || (hide !== showHidden));
      c.classList.toggle('chx-filter-hl', f.hl);
      c.classList.toggle('chx-pinned', Boolean(pinned[keyOf(no)]));
      if (pinned[keyOf(no)] || f.top) top.push(c);
    });
    if (top.length && !box.chxTop) { box.chxTop = true; box.prepend(...top); }
    const note = $('#chx-hiddennote');
    if (note) {
      note.replaceChildren(gone || showHidden ? btn(showHidden ? '[Back]' : `[${gone} hidden]`, () => { showHidden = !showHidden; refreshCatalog(); }) : '');
    }
  };

  // ── menus: the arrow of a post, right click in the catalog ──
  let menu = null;
  const closeMenu = () => { menu?.remove(); menu = null; };
  const openMenu = (x, y, items) => {
    closeMenu();
    menu = el('div', { class: 'chx-menu', role: 'menu' }, ...items.filter(Boolean).map(([label, act]) => (typeof act === 'string'
      ? el('a', { href: act, role: 'menuitem' }, label)
      : el('button', { type: 'button', role: 'menuitem', onclick: () => { closeMenu(); act(); } }, label))));
    document.body.append(menu);
    place(menu, Math.min(x, scrollX + innerWidth - menu.offsetWidth - 4), Math.min(y, scrollY + innerHeight - menu.offsetHeight - 4));
    menu.firstElementChild?.focus({ preventScroll: true });
  };
  const escapeRe = s => s.replace(/[.*+?^${}()|[\]\\/]/g, '\\$&');
  const addFilter = (type, value) => {
    const line = type === 'MD5' ? `/${value}/` : `/^${escapeRe(value)}$/`;
    conf.filters[type] = `${conf.filters[type] ? `${conf.filters[type].trimEnd()}\n` : ''}${line}`;
    save();
    compileFilters();
    refreshHiding();
    flash('Filter added (Settings → Filters).', 'success');
  };
  const copy = async text => { try { await navigator.clipboard.writeText(text); flash('Copied.', 'success'); } catch { flash('Copying isn\'t allowed here.', 'error'); } };
  const deletePosts = async (nos, fileOnly) => {
    const own = nos.every(no => 'deletable' in ($('.ch-post', pcOf(no))?.dataset || {}));
    // guests: always with the password; accounts: only for posts they wrote as a guest
    const field = $('#ch-del [name="password"]');
    const ask = field && !(own && window.f0ckSession?.logged_in) ? field.value : null;
    const text = fileOnly ? 'Delete the file?' : nos.includes(threadNo) || (!inThread && nos.length === 1) ? 'Delete the post? (The first post takes its thread with it.)' : `Delete ${nos.length === 1 ? 'this post' : `${nos.length} posts`}?`;
    await window.f0ckAsk(text, {
      yes: 'Delete',
      password: ask,
      run: async password => {
        const d = await api('/api/v2/boards/delete', { board: D.board.slug, no: nos, file_only: fileOnly, password: password || undefined });
        flash(d.msg, 'success');
        if (d.deleted.includes(threadNo)) { location.href = base; return; }
        d.deleted.forEach(no => {
          const pc = pcOf(no);
          if (!pc) return;
          if (fileOnly) $$('.ch-file', pc).forEach(f => f.replaceWith(el('div', { class: 'ch-filetext ch-dim' }, 'File deleted.')));
          else if (pc.classList.contains('ch-pc-op')) { const t = pc.closest('.ch-thread'); t.nextElementSibling?.matches('hr') && t.nextElementSibling.remove(); t.remove(); } else pc.remove();
        });
      },
    });
  };
  const threadAction = async (no, action) => {
    try {
      const d = await api('/api/v2/boards/mod', { board: D.board.slug, no, action });
      flash(d.msg, 'success');
      if (inThread) await swap(['#ch-staff', '.ch-pc-op .ch-icons', '#ch-ctrl']); else refreshIndex();
      if (inThread) update();
    } catch (err) { flash(err.message, 'error'); }
  };
  const swap = async selectors => {
    const doc = await readPage(location.pathname);
    selectors.forEach(s => { const [a, b] = [$(s), $(s, doc)]; if (a && b) { const open = a.open; const n = document.importNode(b, true); if (open) n.open = true; a.replaceWith(n); } });
    if (inThread) { drawUpdater(); tick(); }
  };
  const report = no => {
    const dlg = $('[data-ch-report]');
    if (!dlg) return;
    dlg.id = `r${no}`;
    $('.ch-report-no', dlg).textContent = no;
    $('input[name="comment_id"]', dlg).value = $('.ch-post', pcOf(no))?.dataset.id || '';
    location.hash = `r${no}`;
  };
  const banState = (dlg, ban) => {
    $('.ch-ban-now', dlg).hidden = !ban;
    $('.ch-ban-text', dlg).textContent = ban?.text || '';
    $('.ch-ban-clear', dlg).hidden = !ban?.note;
    $('.ch-ban-go', dlg).textContent = ban ? 'Change the ban' : 'Ban';
  };
  const banUser = no => {
    const dlg = $('[data-ch-ban]');
    if (!dlg) return;
    dlg.id = `b${no}`;
    $('.ch-ban-no', dlg).textContent = no;
    $$('#ch-banform [name="no"], #ch-unbanform [name="no"]').forEach(x => { x.value = no; });
    banState(dlg, null);
    location.hash = `b${no}`;
    $('input[name="reason"]', dlg).focus();
    api(`/api/v2/boards/ban?board=${D.board.slug}&no=${no}`).then(d => { if (dlg.id === `b${no}`) banState(dlg, d.ban); }).catch(err => flash(err.message, 'error'));
  };
  const postMenu = (a, no) => {
    const pc = a.closest('.ch-pc');
    const p = info(pc);
    const post = $('.ch-post', pc);
    const mine = 'deletable' in post.dataset || D.staff;
    const f = p.files[0];
    const r = a.getBoundingClientRect();
    openMenu(r.left + scrollX, r.bottom + scrollY + 2, [
      ['Report', () => report(no)],
      mine && ['Delete', () => deletePosts([no], false)],
      mine && f && !p.op && ['Delete file', () => deletePosts([no], true)],
      D.lookup && !p.you && ['Ban user', () => banUser(no)],
      p.op ? !inThread && ['Hide thread', () => toggleThread(no)] : ['Hide only this', () => { hidden[keyOf(no)] = 1; saveHidden(); refreshHiding(); }],
      !p.op && ['Hide with replies', () => { hidden[keyOf(no)] = 2; saveHidden(); refreshHiding(); }],
      on('watcher') && p.op && [isWatched(no) ? 'Stop watching' : 'Watch thread', () => toggleWatch(threadInfo(pc.closest('.ch-thread')))],
      f && ['Download file', () => el('a', { href: f.url, download: f.name || '' }).click()],
      ...(f ? sauces($('.ch-file', post).dataset).map(([text, href]) => [`Search on ${text}`, () => window.open(href, '_blank', 'noopener,noreferrer')]) : []),
      ['Copy text', () => copy($('.ch-msg', post).innerText)],
      ['Copy link', () => copy(new URL(`/${post.dataset.board}/thread/${post.dataset.thread}#p${no}`, location.href).href)],
      p.name !== 'Anonymous' && ['Filter name', () => addFilter('name', p.name)],
      p.tripcode && ['Filter tripcode', () => addFilter('tripcode', p.tripcode)],
      p.uniqueID && ['Filter poster ID', () => addFilter('uniqueID', p.uniqueID)],
      f?.hash && ['Filter file', () => addFilter('MD5', f.hash)],
      D.lookup && ['Who wrote it (logged)', `/mod/boards/post/${post.dataset.board}/${no}`],
      ...(D.staff && p.op ? [['Pin', 'sticky'], ['Unpin', 'unsticky'], ['Close', 'lock'], ['Open', 'unlock'], ['Archive', 'archive']]
        .filter(([, act]) => act === 'archive' || !inThread || (act === 'sticky') === !D.thread.sticky && /sticky/.test(act) || /lock/.test(act) && (act === 'lock') === !D.thread.locked)
        .map(([l, act]) => [l, () => threadAction(no, act)]) : []),
    ]);
  };

  // ── settings ──
  let dialog = null;
  const closeSettings = () => { dialog?.remove(); dialog = null; };
  const openSettings = tab => {
    closeSettings();
    const body = el('div', { class: 'chx-dialog-body' });
    const changed = () => { save(); dialog.dataset.changed = '1'; applyLook(); };
    const area = (key, label, note, get = () => conf[key], set = v => { conf[key] = v; }) => el('fieldset', {}, el('legend', {}, label), note ? el('p', {}, note) : null,
      el('textarea', { spellcheck: 'false', 'aria-label': label, value: get(), onchange: e => { set(e.target.value); changed(); } }));
    const field = (key, label, note) => el('label', { class: 'chx-opt' }, `${label} `, el('input', { type: 'text', value: conf[key], onchange: e => { conf[key] = e.target.value.trim(); changed(); } }), note ? el('small', {}, ` ${note}`) : null);
    const TABS = {
      Main: () => [
        el('p', {}, 'Kept in this browser only. ',
          btn('Export', () => { const a = el('a', { href: URL.createObjectURL(new Blob([JSON.stringify({ conf, watch: watched, hidden, hiddenThreads, pinned }, null, 2)], { type: 'application/json' })), download: 'board-settings.json' }); a.click(); URL.revokeObjectURL(a.href); }), ' · ',
          btn('Import', () => { const i = el('input', { type: 'file', accept: 'application/json,.json' }); i.addEventListener('change', async () => { try { const d = JSON.parse(await i.files[0].text()); if (!d.conf) throw new Error(); Object.entries(d).forEach(([k, v]) => { if (['conf', 'watch', 'hidden', 'hiddenThreads', 'pinned'].includes(k)) store.set(k, v); }); location.reload(); } catch { flash('This isn\'t a settings file.', 'error'); } }); i.click(); }), ' · ',
          btn('Reset', async () => { if (await window.f0ckAsk('Set everything back?', { yes: 'Reset' })) { store.set('conf', {}); location.reload(); } })),
        ...Object.entries(OPTIONS).map(([title, list]) => el('fieldset', {}, el('legend', {}, title), ...list.map(([k, , label, note, parent]) => el('label', { class: `chx-opt${parent ? ' chx-sub' : ''}` },
          el('input', { type: 'checkbox', checked: Boolean(conf[k]), onchange: e => { conf[k] = e.target.checked; if (k === 'notify' && conf[k]) Notification?.requestPermission?.(); changed(); } }), ` ${label}`, note ? el('small', {}, ` – ${note}`) : null)))),
        el('fieldset', {}, el('legend', {}, 'Numbers'), field('interval', 'Update every', 'seconds'), field('keepReplies', 'Reply pruning keeps', 'replies'), field('dateFormat', 'Date format', '%m/%d/%y(%a)%H:%M:%S when empty')),
      ],
      Filters: () => [
        el('p', {}, 'One per line: /pattern/flags. A matching post is hidden. Options after a semicolon: op:no, op:only, highlight, top:yes, stub:no, boards:a,b. A line starting with # is off. Example: /buy now/i;op:no'),
        ...FILTERS.map(([k, label, note]) => area(k, label, note, () => conf.filters[k] || '', v => { conf.filters[k] = v; const bad = compileFilters(); if (bad.length) flash(`Not a filter: ${bad[0]}`, 'error'); refreshHiding(); })),
      ],
      Sauce: () => [area('sauce', 'Sauce', 'One address per line, then ;name. %URL the picture\'s address, %name, %hash. The address of a picture is only sent when you click.')],
      Look: () => [area('boardNav', 'Board links in the bar', 'Boards by address, as you like: "b / g-catalog / a-title". Empty: all of them.'), area('css', 'Your own CSS')],
      Keys: () => [el('table', { class: 'chx-keys' }, el('tbody', {}, ...KEYS.map(([k, d, label]) => el('tr', {}, el('td', {}, label), el('td', {}, el('input', {
        type: 'text', readonly: '', value: conf.keys[k], title: 'Press the new key; Backspace: none', 'aria-label': label,
        onkeydown: e => { if (e.key === 'Tab' || (e.key === 'Escape' && k !== 'close')) return; const c = combo(e); if (!c) return; e.preventDefault(); e.stopPropagation(); conf.keys[k] = e.key === 'Backspace' ? '' : c; e.target.value = conf.keys[k]; changed(); },
      })), el('td', {}, btn('reset', ev => { conf.keys[k] = d; $('input', ev.target.closest('tr')).value = d; changed(); })))))),
      el('p', {}, 'In the gallery: ←, →, Enter next / previous, p play or pause, Shift+← / Shift+→ rotate, Ctrl+→ slideshow, Shift+j to the post.')],
    };
    const nav = el('nav', {});
    const show = name => {
      body.replaceChildren(...TABS[name]());
      $$('.chx-btn', nav).forEach(b => b.classList.toggle('on', b.textContent === name));
      body.scrollTo(0, 0);
    };
    Object.keys(TABS).forEach(n => nav.append(btn(n, () => show(n))));
    nav.append(btn('Close', () => finish(), { class: 'chx-btn chx-close' }));
    // most options are read when the page is drawn: draw it again (in place, on the next page view)
    const finish = () => {
      const c = dialog?.dataset.changed;
      closeSettings();
      if (c) flash('Saved. Some of it shows on the next page.', 'success');
    };
    dialog = el('div', { class: 'chx-overlay', onclick: e => { if (e.target === dialog) finish(); } }, el('div', { class: 'chx-dialog', role: 'dialog', 'aria-modal': 'true', 'aria-label': 'Settings' }, nav, body));
    dialog.chxFinish = finish;
    document.body.append(dialog);
    show(tab || 'Main');
    $('.chx-btn', nav).focus();
  };

  // ── looks that settings switch at once ──
  const sheet = typeof CSSStyleSheet === 'function' && 'adoptedStyleSheets' in document ? new CSSStyleSheet() : null;
  if (sheet) document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
  const navBox = $('#ch-boards-list');
  const navDefault = navBox ? [...navBox.childNodes] : [];
  const applyLook = () => {
    const cls = { 'chx-hl-own': 'hlOwn', 'chx-hl-quoting': 'hlQuoting', 'chx-fit-w': 'fitWidth', 'chx-fit-h': 'fitHeight', 'chx-reveal': 'revealSpoilers', 'chx-top-bottom': 'barBottom', 'chx-top-hide': 'barHide' };
    Object.entries(cls).forEach(([c, k]) => root.classList.toggle(c, on(k)));
    if (sheet) sheet.replaceSync(conf.css || '');
    if (navBox) {
      const known = Object.fromEntries((D.boards || []).flatMap(c => c.boards).map(b => [b.slug, b]));
      navBox.replaceChildren(...(conf.boardNav.trim()
        ? conf.boardNav.split(/([a-z0-9]+(?:-(?:catalog|title|archive))*)/).filter(Boolean).map(t => {
          const [slug, ...mods] = t.split('-');
          if (!known[slug]) return t;
          const page = mods.find(m => m !== 'title');
          return el('a', { href: `/${slug}${page ? `/${page}` : ''}`, title: known[slug].name, class: slug === D.board?.slug ? 'current' : '' }, mods.includes('title') ? known[slug].name : slug);
        })
        : navDefault));
    }
    mainPosts().forEach(pc => setTime($('.ch-post', pc)));
  };
  let lastY = scrollY;
  addEventListener('scroll', () => {
    if (Math.abs(scrollY - lastY) > 8) { $('#ch-top')?.classList.toggle('chx-away', scrollY > lastY && scrollY > 100); lastY = scrollY; }
    markRead();
    if (inIndex && conf.indexMode === 'infinite' && innerHeight + scrollY > document.body.scrollHeight - 1500) loadNext();
  }, { passive: true });
  document.addEventListener('visibilitychange', () => { if (!document.hidden) { markRead(); if (inThread && on('autoUpdate') && !dead) nextAt = Math.min(nextAt, Date.now() + 1000); } });

  // ── the buttons in the bar, the line above the threads ──
  const drawBar = () => {
    const bar = $('#ch-shortcuts');
    if (!bar) return;
    if (on('watcher')) {
      watcherCount = el('span', { class: 'chx-count' });
      const b = icon('eye', 'Thread watcher', toggleWatcher);
      b.append(watcherCount);
      bar.append(b);
    }
    if (inThread || inIndex) {
      if (on('gallery')) bar.append(icon('images', 'Gallery', () => openGallery()));
      if (on('expand')) { const b = icon('expand', 'Expand all files', expandAll); b.id = 'chx-expandall'; bar.append(b); }
    }
    if (canPost && on('qr')) bar.append(icon('pen', 'Quick reply', () => (QR?.open ? closeQR() : openQR())));
    if (D.board) bar.append(icon('rotate', 'Update', () => update()));
    bar.append(icon('wrench', 'Settings', () => openSettings()));
  };
  const MODES = [['paged', 'Pages'], ['infinite', 'Endless'], ['all', 'All pages']];
  const drawControls = () => {
    if (!inIndex && !inCatalog) return;
    let box = $('#chx-modes');
    if (!box) { box = el('span', { id: 'chx-modes' }); $('#ch-orderform')?.after(' ', box); }
    const now = inCatalog ? 'catalog' : conf.indexMode;
    box.replaceChildren(...MODES.flatMap(([k, l]) => ['[', btn(l, () => setMode(k), { class: `chx-btn${k === now ? ' on' : ''}` }), '] ']));
    if (inCatalog && !$('#chx-hiddennote')) box.after(' ', el('span', { id: 'chx-hiddennote' }));
  };

  // ── clicks and forms ──
  document.addEventListener('click', e => {
    if (menu && !menu.contains(e.target)) closeMenu();
    if (e.button !== 0 || e.ctrlKey || e.metaKey || e.altKey) return;
    const t = e.target;
    const card = t.closest?.('.ch-ct');
    if (e.shiftKey) {
      if (card && on('threadHiding')) { e.preventDefault(); toggleThread(Number(card.dataset.no)); }
      return;
    }
    const arrow = t.closest?.('.ch-postmenu');
    if (arrow) {
      e.preventDefault();
      e.stopPropagation();
      if (on('menu') && arrow.closest('.ch-thread')) postMenu(arrow, Number(arrow.dataset.no)); else report(arrow.dataset.no);
      return;
    }
    const q = t.closest?.('.ch-quote');
    if (q) {
      if (on('quoteInline') && !q.closest('.chx-preview')) { e.preventDefault(); inline(q); }
      return;
    }
    if (canPost && t.closest?.('.ch-filereply a, .ch-bottomreply a')) { e.preventDefault(); openQR(); return; }
    const no = t.closest?.('.ch-quote-no');
    if (no && canPost) {
      const post = no.closest('.ch-post');
      e.preventDefault();
      quote(Number(post.dataset.no), Number(post.dataset.thread));
      return;
    }
    const uid = t.closest?.('.ch-uid-v');
    if (uid) {
      const same = $$('.ch-thread .ch-uid-v').filter(u => u.textContent === uid.textContent).map(u => u.closest('.ch-post'));
      const mark = !uid.closest('.ch-post').classList.contains('ch-hl');
      $$('.ch-post.ch-hl').forEach(p => p.classList.remove('ch-hl'));
      if (mark) same.forEach(p => p.classList.add('ch-hl'));
      return;
    }
    const thumb = t.closest?.('.ch-file .ch-thumb');
    if (thumb && on('expand')) {
      const node = thumb.closest('.ch-file');
      if (!expandable(node)) return;
      if (t.matches('video, audio')) { e.preventDefault(); return; }
      e.preventDefault();
      closeHover();
      if (node.classList.contains('chx-expanded') || node.classList.contains('chx-loading')) {
        contract(node);
        if (node.getBoundingClientRect().top < 0) scrollToNode(node.closest('.ch-post'));
      } else expand(node);
      return;
    }
    // the board's page links, in place
    const page = t.closest?.('#ch-pagelist a[href]');
    if (page && inIndex && new RegExp(`^${base}(/\\d+)?$`).test(new URL(page.href).pathname) && conf.indexMode === 'paged') {
      e.preventDefault();
      go(page.getAttribute('href')).then(() => scrollTo(0, 0));
    }
  });
  addEventListener('popstate', e => { if (inIndex && e.state?.chx !== undefined) go2(); });
  const go2 = () => { const u = new URL(location.href); D.page = Number(u.pathname.split('/')[2]) || 1; D.order = u.searchParams.get('sort') || 'bump'; refreshIndex(); };
  if (inIndex) history.replaceState({ chx: 0 }, '');
  document.addEventListener('contextmenu', e => {
    const card = e.target.closest?.('.ch-ct');
    if (!card || e.shiftKey || !on('menu')) return;
    e.preventDefault();
    const no = Number(card.dataset.no);
    openMenu(e.pageX, e.pageY, [
      ['Open', `${base}/thread/${no}`],
      [hiddenThreads[keyOf(no)] > 0 ? 'Show again' : 'Hide thread', () => toggleThread(no)],
      [pinned[keyOf(no)] ? 'Unpin' : 'Pin to the front', () => { if (pinned[keyOf(no)]) delete pinned[keyOf(no)]; else pinned[keyOf(no)] = 1; store.set('pinned', store.trim(pinned, 200)); $('#ch-threads').chxTop = false; refreshCatalog(); }],
      on('watcher') && [isWatched(no) ? 'Stop watching' : 'Watch thread', () => toggleWatch(threadInfo(card))],
      ['Report', () => { location.href = `${base}/thread/${no}?report=${no}#r${no}`; }],
      D.staff && ['Pin / unpin on the board', () => threadAction(no, 'sticky' in card.dataset ? 'unsticky' : 'sticky')],
    ]);
  });
  document.addEventListener('submit', async e => {
    const f = e.target;
    if (f === form) {
      // the page's own form, sent from here too (the quick reply is off)
      e.preventDefault();
      const b = $('button[type="submit"]', f);
      b.disabled = true;
      try {
        const res = await (await fetch(f.getAttribute('action'), { method: 'POST', credentials: 'same-origin', headers: { Accept: 'application/json', 'X-CSRF-Token': csrf() }, body: new FormData(f) })).json();
        if (!res.success) {
          if (res.banned) { toBanned(); return; }
          if (res.captcha_required && res.captcha_required !== 'board' && window.f0ckCaptchaGate && $('#cap-gate-template')) { try { await window.f0ckCaptchaGate(res.captcha_required); b.disabled = false; f.requestSubmit(); return; } catch { /* closed */ } }
          window.f0ckCapReset?.(f);
          throw new Error(res.msg);
        }
        learnYou([keyOf(res.no, res.board)]);
        f.reset();
        if (res.pending) flash(res.msg, 'success');
        else if (inThread) { formBox.open = false; update(); } else location.href = res.url;
      } catch (err) { flash(err.message || 'Posting failed.', 'error'); } finally { b.disabled = false; }
    } else if (f.id === 'ch-del') {
      e.preventDefault();
      const nos = $$('.ch-check-post:checked').map(c => Number(c.value));
      if (!nos.length) { flash('Tick the posts to delete first.', 'info'); return; }
      deletePosts(nos, f.elements.file_only.checked);
    } else if (f.id === 'ch-reportform') {
      e.preventDefault();
      const d = new FormData(f);
      try {
        const r = await api('/api/v2/report', { comment_id: d.get('comment_id'), categories: d.getAll('categories[]'), reason: d.get('reason'), 'cap-token': d.get('cap-token') || undefined });
        flash(r.msg || 'Reported.', 'success');
        f.reset();
        location.hash = '_';
      } catch (err) { flash(err.message, 'error'); }
      window.f0ckCapReset?.(f);
    } else if (f.id === 'ch-banform' || f.id === 'ch-unbanform') {
      e.preventDefault();
      const b = $(f.id === 'ch-banform' ? '.ch-ban-go' : '[form="ch-unbanform"][type="submit"]');
      b.disabled = true;
      try {
        const r = await api(f.getAttribute('action'), Object.fromEntries(new FormData(f)));
        flash(r.msg, 'success');
        $('#ch-banform').reset();
        location.hash = '_';
        if (inThread) update(); else refreshIndex();
      } catch (err) { flash(err.message, 'error'); } finally { b.disabled = false; }
    } else if (f.classList.contains('ch-modform')) {
      e.preventDefault();
      const body = Object.fromEntries(new FormData(f, e.submitter));
      try {
        const d = await api('/api/v2/boards/mod', body);
        flash(d.msg, 'success');
        if (body.action === 'move') { location.href = d.url; return; }
        await swap(['#ch-staff', '.ch-pc-op .ch-icons']);
        dead = false;
        update();
      } catch (err) { flash(err.message, 'error'); }
    } else if (f.id === 'ch-orderform') {
      e.preventDefault();
      if (inIndex) go(`${base}${f.elements.sort.value === 'bump' ? '' : `?sort=${f.elements.sort.value}`}`);
      else refreshCatalog();
    }
  });
  const orderForm = $('#ch-orderform');
  orderForm?.addEventListener('change', e => {
    if (e.target.name !== 'sort') return;
    if (inIndex) { orderForm.requestSubmit(); return; }
    const box = $('#ch-threads');
    const key = { bump: 'bumped', last: 'last', created: 'no', replies: 'replies', files: 'files' }[e.target.value];
    box.append(...$$('.ch-ct', box).sort((a, b) => ('sticky' in b.dataset) - ('sticky' in a.dataset) || b.dataset[key] - a.dataset[key]));
    box.chxTop = false;
    history.replaceState(history.state, '', e.target.value === 'bump' ? location.pathname : `?sort=${e.target.value}`);
    refreshCatalog();
  });
  orderForm?.elements.q?.addEventListener('input', debounce(refreshCatalog, 120));

  // the whole post when pointing at a thread of the catalog
  if (inCatalog) {
    let timer = 0;
    document.addEventListener('mouseover', e => {
      const a = e.target.closest?.('.ch-ct-img');
      clearTimeout(timer);
      if (!on('catalogHover')) return;
      if (a) { if (a !== previewFor) timer = setTimeout(() => openPreview(a, a.closest('.ch-ct')), 350); } else if (previewFor) closePreview();
    });
  }

  // the page's own form: a file that can't be posted is taken out again, with the reason next to it
  form?.elements.file.addEventListener('change', e => {
    const input = e.target;
    const problem = input.files[0] ? fileProblem(input.files[0]) : '';
    let note = $('.ch-fileproblem', form);
    if (!note) { note = el('p', { class: 'ch-fileproblem', role: 'alert' }); input.closest('.ch-row-file').append(note); }
    note.textContent = problem;
    if (problem) input.value = '';
  });

  // a file dropped on a board goes into the quick reply, not into the site's upload dialog
  if (canPost && on('qr')) {
    const files = e => [...(e.dataTransfer?.types || [])].includes('Files') && !e.target.closest?.('input[type="file"], #upload-drag-modal');
    ['dragenter', 'dragover'].forEach(n => addEventListener(n, e => { if (files(e)) { e.preventDefault(); e.stopImmediatePropagation(); } }, true));
    addEventListener('drop', e => { if (files(e)) { e.preventDefault(); e.stopImmediatePropagation(); openQR()?.takeFile(e.dataTransfer.files[0]); } }, true);
  }

  // ── keys ──
  const combo = e => {
    if (['Control', 'Shift', 'Alt', 'Meta'].includes(e.key)) return '';
    // Alt+1, Alt+s: the key itself, not the character a layout makes of it
    const key = e.altKey && /^(Key|Digit)/.test(e.code) ? e.code.replace(/^(Key|Digit)/, '').toLowerCase() : e.key.length === 1 ? e.key.toLowerCase() : e.key;
    return `${e.ctrlKey || e.metaKey ? 'Ctrl+' : ''}${e.altKey ? 'Alt+' : ''}${e.shiftKey ? 'Shift+' : ''}${key}`;
  };
  let focused = null;
  const focusables = () => (inThread ? mainPosts().filter(p => p.classList.contains('ch-pc-reply') && p.offsetParent) : inCatalog ? $$('.ch-ct').filter(c => c.offsetParent) : (() => { const t = currentThread(); return t ? $$('.ch-pc-reply', t).filter(p => p.offsetParent) : []; })());
  const currentThread = () => (inThread ? $('.ch-thread') : focused?.closest('.ch-thread') || $$('.ch-thread').find(t => t.getBoundingClientRect().bottom > barHeight() + 20));
  const focusOn = node => {
    focused?.classList.remove('chx-focus');
    focused = node || null;
    if (!node) return;
    node.classList.add('chx-focus');
    if (!inView(node, true)) node.scrollIntoView({ block: 'center' });
  };
  const step = by => {
    const list = focusables();
    if (!list.length) return;
    let i = list.indexOf(focused);
    if (i < 0) i = by > 0 ? list.findIndex(n => n.getBoundingClientRect().top >= barHeight()) - 1 : list.length;
    focusOn(list[Math.max(0, Math.min(list.length - 1, i + by))]);
  };
  const threadOf = () => { const n = inCatalog ? focused : currentThread(); return n ? Number(n.dataset.no) : 0; };
  const pageLink = rel => { const a = $(`#ch-pagelist a[rel="${rel}"]`); if (a) a.click(); };
  const hashOf = n => n && info(n).files[0]?.hash;
  const actions = {
    settings: () => (dialog ? dialog.chxFinish() : openSettings()),
    qr: () => openQR(),
    qrQuote: () => { if (inThread) quote(focused ? Number(focused.id.slice(2)) : threadNo, threadNo); else openQR(); },
    watch: () => { const t = inCatalog ? focused : currentThread(); if (t && on('watcher')) toggleWatch(threadInfo(t)); },
    watcherToggle: () => { if (on('watcher')) toggleWatcher(); },
    update: () => update(),
    threading: () => setThreading(!root.classList.contains('chx-threading')),
    expand: () => { const n = $('.ch-file', focused || currentThread() || document); if (n) (n.classList.contains('chx-expanded') ? contract(n) : expand(n)); },
    expandAll: () => expandAll(),
    gallery: () => { if (on('gallery') && !inCatalog) openGallery(focused && $('.ch-file', focused)); },
    fappe: () => root.classList.toggle('chx-fappe'),
    werk: () => root.classList.toggle('chx-werk'),
    front: () => { location.href = base; },
    nextPage: () => pageLink('next'),
    prevPage: () => pageLink('prev'),
    modePaged: () => setMode('paged'),
    modeInfinite: () => setMode('infinite'),
    modeAll: () => setMode('all'),
    catalog: () => { location.href = `${base}/catalog`; },
    search: () => { const i = orderForm?.elements.q; if (i) i.focus(); else location.href = `${base}/catalog`; },
    sort: () => { const s = orderForm?.elements.sort; if (!s) return; s.selectedIndex = (s.selectedIndex + 1) % s.options.length; s.dispatchEvent(new Event('change', { bubbles: true })); },
    nextThread: () => { const list = $$('.ch-thread').filter(t => t.offsetParent); const t = list.find(x => x.getBoundingClientRect().top > barHeight() + 10); if (t) { focusOn(null); scrollToNode(t); } },
    prevThread: () => { const list = $$('.ch-thread').filter(t => t.offsetParent); const t = list.reverse().find(x => x.getBoundingClientRect().top < barHeight() - 2); if (t) { focusOn(null); scrollToNode(t); } },
    expandThread: () => { const t = currentThread(); if (t && inIndex && on('threadExpansion') && ($('.ch-omitted', t))) expandThread(t); },
    open: () => { const n = threadOf(); if (n && !inThread) location.href = `${base}/thread/${n}`; },
    openTab: () => { const n = threadOf(); if (n && !inThread) window.open(`${base}/thread/${n}`, '_blank'); },
    nextReply: () => step(1),
    prevReply: () => step(-1),
    deselect: () => focusOn(null),
    hide: () => { const n = threadOf(); if (n && !inThread) toggleThread(n); },
    filterHash: () => { const h = hashOf(focused || (inThread ? pcOf(threadNo) : null)); if (h) addFilter('MD5', h); },
    prevQuoting: () => jumpQuoting(-1),
    nextQuoting: () => jumpQuoting(1),
  };
  const jumpQuoting = by => {
    const list = $$('.ch-thread .chx-quotesyou').map(p => p.closest('.ch-pc')).filter(p => p.offsetParent);
    if (!list.length) return;
    const i = list.indexOf(focused);
    focusOn(i >= 0 ? list[(i + by + list.length) % list.length] : by > 0 ? list.find(p => p.getBoundingClientRect().top > barHeight()) || list[0] : [...list].reverse().find(p => p.getBoundingClientRect().top < innerHeight) || list.at(-1));
  };
  const onBoard = new Set(['settings', 'watcherToggle']); // the ones that work on every page
  document.addEventListener('keydown', e => {
    const c = combo(e);
    if (!c || document.querySelector('dialog.f0ck-ask[open]')) return;
    if (gallery) {
      const g = { ArrowLeft: () => gallery.show(gallery.at - 1), ArrowRight: () => gallery.show(gallery.at + 1), Enter: () => gallery.show(gallery.at + 1), p: () => gallery.pause(), 'Ctrl+ArrowRight': () => gallery.slideshow(), 'Shift+ArrowRight': () => gallery.rotate(90), 'Shift+ArrowLeft': () => gallery.rotate(-90), 'Shift+j': () => gallery.jump(), Escape: closeGallery }[c];
      if (g) { e.preventDefault(); e.stopImmediatePropagation(); g(); return; }
    }
    if (c === conf.keys.close) {
      if (menu) closeMenu();
      else if (dialog) dialog.chxFinish();
      else if (QR?.open && QR.win.contains(e.target)) { QR.com.blur(); closeQR(); } else if (focused) focusOn(null);
      else if (QR?.open) closeQR();
      return;
    }
    const field = e.target.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(e.target.tagName);
    const inQR = QR?.open && QR.win.contains(e.target);
    if (inQR) {
      const k = { [conf.keys.submit]: () => QR.submit(), [conf.keys.sage]: () => QR.sage(), [conf.keys.spoilerTag]: () => QR.wrap('[spoiler]', '[/spoiler]') }[c];
      if (k) { e.preventDefault(); e.stopPropagation(); k(); return; }
    }
    if (!on('keybinds') || (field && e.target.type !== 'checkbox') || dialog) return;
    const name = Object.keys(actions).find(k => conf.keys[k] === c);
    if (!name || (!D.board && !onBoard.has(name))) return;
    e.preventDefault();
    e.stopImmediatePropagation();
    actions[name]();
  }, true);

  // ── start ──
  compileFilters();
  drawBar();
  applyLook();
  drawControls();
  if (D.board) initThreads(document);
  if (inCatalog) refreshCatalog();
  if (inIndex) applyMode();
  if (canPost && on('qr')) {
    // the big link opens the quick reply; a quote from another page or a message about a failed post
    // keeps the page's own form as it is
    $('summary', formBox).addEventListener('click', e => { if (!formBox.open) { e.preventDefault(); if (QR?.open) closeQR(); else openQR(); } });
    const m = location.hash.match(/^#q(\d+)$/);
    if (m && inThread) { formBox.open = false; form.elements.com.value = ''; quote(Number(m[1]), threadNo); history.replaceState(history.state, '', location.pathname); scrollToNode(pcOf(m[1]) || $('.ch-thread')); } else if (on('qrPersistent')) openQR(false);
  }
  if (inThread) {
    dead = D.thread.archived;
    seen = store.map('read')[threadKey] || 0;
    const first = !seen;
    const pcs = mainPosts();
    if (first) seen = lastNo();
    unread = pcs.filter(pc => Number(pc.id.slice(2)) > seen && !('you' in $('.ch-post', pc).dataset) && !pc.classList.contains('chx-hidden'));
    if (first) saveRead();
    drawLine();
    prune();
    if (on('threading')) setThreading(true);
    if (!first && unread.length && on('scrollToUnread') && !location.hash) { const line = unread[0].previousElementSibling; if (line) scrollToNode(line); }
    drawStats({ ...D.thread, pages: Math.ceil(D.board.max_threads / D.board.threads_per_page) });
    drawUnread();
    markRead();
    if (on('updater')) {
      drawUpdater();
      nextAt = Date.now() + interval() * 1000;
      setInterval(tick, 1000);
      tick();
    }
  }
  if (on('watcher')) {
    drawWatcher();
    if (store.get('watcherOpen', false)) toggleWatcher();
    setTimeout(refreshWatcher, 1500);
    setInterval(refreshWatcher, 60000);
  }
  if (on('relativeTime')) setInterval(() => { if (!document.hidden) mainPosts().forEach(pc => setTime($('.ch-post', pc))); }, 30000);
  addEventListener('storage', e => {
    if (e.key === 'chx.watch') { watched = store.map('watch'); drawWatcher(); }
  });

  // ── live events (f0ck-frontend.js): new posts and threads without waiting for the next look ──
  const fe = window.f0ckFrontend ||= {};
  const wrap = (name, fn) => { const old = fe[name]; fe[name] = data => { old?.(data); fn(data); }; };
  if (inThread) {
    fe.itemId = D.thread.item_id;
    // a reply that shows up in front of them needs no message about it
    const told = fe.notify;
    fe.notify = data => { if (document.hidden || Number(data?.item_id) !== Number(D.thread.item_id)) told?.(data); };
    wrap('comments', data => { if (Number(data?.item_id) === Number(D.thread.item_id) && on('updater') && on('autoUpdate')) { quiet = 0; update(); } });
    wrap('reconnected', () => { if (on('updater') && on('autoUpdate')) update(); });
  } else if (inIndex || inCatalog) {
    const newThread = debounce(() => {
      if ($('#chx-newnote') || (inIndex && (D.page || 1) > 1)) return;
      $('#ch-threads')?.before(el('p', { id: 'chx-newnote', class: 'chx-threads-hidden-note' }, btn('[There may be new threads. Show them]', refreshIndex)));
    }, 500);
    fe.newItem = newThread;
    // boards next to a site of another frontend: a thread isn't one of its uploads
    wrap('live', msg => { if (msg?.type === 'new_thread') newThread(); });
  }
})();
