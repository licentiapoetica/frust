// f0ckv2 frontend: notifications, working like f0ckm's NotificationSystem (f0ckm.js): the bell with
// its panel (tabs, unread ones, mark read), the live notifications page, and the mark on the grid's
// thumbnails. Loaded once; the page setup runs for every page shown (v2Page.onPage, early.js).
(() => {
  // the tabs, as in routes/notifications.rs
  const TABS = {
    user: ['comment_reply', 'subscription', 'mention', 'upload_comment'],
    system: ['approve', 'deny', 'item_deleted', 'upload_success', 'upload_error', 'admin_pending', 'report', 'warning', 'invite_approved', 'invite_denied'],
    admin: ['invite_request', 'account_application', 'server_error']
  };
  // not read by looking at the item, only by a click on them (routes/notifications.rs read_item)
  const EXPLICIT = ['item_deleted', 'deny', 'admin_pending', 'report', 'warning'];
  const MAX_COUNT = 99;

  const esc = s => String(s ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const tr = (key, fallback) => (window.f0ckI18n || {})[key] || fallback;
  const bell = () => document.getElementById('notifs');
  const pageList = () => document.getElementById('v2-notif-list');
  const ofTab = tab => unread.filter(n => TABS[tab].includes(n.type));

  let unread = [];      // what GET /api/notifications said last
  let loaded = false;
  let panelTab = null;
  let marking = Promise.resolve(); // "read" requests on their way: asking before they are through brings the old count back

  const post = url => fetch(url, { method: 'POST', credentials: 'same-origin', keepalive: true, headers: { 'X-CSRF-Token': window.getCsrfToken() } });
  const mark = request => {
    const done = request.then(res => res.ok, () => false);
    marking = Promise.all([marking, done]);
    return done;
  };

  // ── the bell's rows (the page's come from the server: snippets/notifications-list.html) ──
  const describe = n => {
    const key = n.item_slug || n.item_id;
    const d = n.data || {};
    const system = tr('notif_system', 'System');
    const item = n.item_id ? `/${key}` : '';
    const history = `/notifications?tab=system#notif-${n.id}`; // the reason in full
    const reason = n.reason || tr('notif_no_reason', 'No reason provided');
    if(n.unavailable) return { href: '', who: n.from_display_name || n.from_user, text: tr('notif_unavailable', 'Unavailable post') };
    switch(n.type) {
      case 'approve': return { href: item, who: system, text: tr('notif_upload_approved', 'Your Upload has been approved') };
      case 'upload_success': return { href: item, who: system, text: tr('notif_upload_success', 'Your background upload is finished!') };
      case 'upload_error': return { href: item, who: system, text: tr('notif_upload_error', 'Your background upload failed.'), reason: d.msg, url: d.url, icon: 'warning' };
      case 'deny': return { href: history, who: system, text: `${tr('notif_upload_denied', 'Your Upload was denied')} #${key}`, reason: tr('notif_click_reason', 'Click to see reason') };
      case 'item_deleted': return { href: history, who: tr('notif_moderation', 'Moderation'), text: `${tr('notif_upload_deleted', 'A moderator deleted your upload')} #${key}`, reason: tr('notif_click_reason', 'Click to see reason') };
      case 'admin_pending': return { href: '/mod/approve', who: tr('notif_admin', 'Admin'), text: tr('notif_upload_pending', 'A new upload needs approval') };
      case 'report': return { href: '/mod/reports', who: tr('notif_moderation', 'Moderation'), text: tr('notif_new_report', 'A new user report has been submitted') };
      case 'warning': return { href: history, who: system, text: window.f0ckI18n?.account_warning?.title || 'Account Warning', reason, icon: 'warning' };
      case 'invite_request': return { href: '/admin/tokens#invite-requests', who: d.username || '???', text: 'invite request', reason: d.reason };
      case 'account_application': return { href: '/admin/applications', who: d.username || '???', text: 'account application', reason: d.reason };
      case 'invite_approved': return { href: '/settings', who: system, text: 'your invite request was approved, your token is in the settings' };
      case 'invite_denied': return { href: '/settings', who: system, text: d.revoked ? 'your invite token was revoked' : 'your invite request was denied', icon: 'cross' };
      case 'server_error': return { href: '/admin/errors', who: 'server error', text: d.message, reason: d.location, icon: 'warning' };
    }
    const what = {
      comment_reply: tr('notif_replied', 'replied to you'),
      subscription: tr('notif_subscribed', 'commented in a thread you follow'),
      mention: tr('notif_mentioned', 'mentioned you')
    }[n.type] || `${tr('notif_commented', 'commented')} #${key}`;
    return { href: `${item}#c${n.comment_id || n.reference_id}`, who: n.from_display_name || n.from_user, color: n.username_color, text: what };
  };

  // the mode picked in the navbar's view menu (an item page changes it without loading again)
  const mode = () => +(document.querySelector('#view-settings a.active[href^="/mode/"]')?.getAttribute('href').slice(6) || 0);
  const isBlurred = (itemMode, m) => ({ 0: ['nsfw', 'nsfl'], 1: ['nsfl'], 4: ['sfw', 'nsfw'] }[m] || []).includes(itemMode);

  const thumb = (n, icon, m) => {
    if(!n.item_id) {
      const sprite = document.querySelector('#nav-notifs use')?.getAttribute('href').split('#')[0];
      return `<span class="v2-nthumb"><svg class="v2-nicon" aria-hidden="true"><use href="${esc(sprite)}#${icon || (TABS.user.includes(n.type) ? 'bell_solid' : 'info')}"></use></svg></span>`;
    }
    const own = { admin_pending: `/pending/t/${+n.item_id}.webp`, deny: `/mod/deleted/t/${+n.item_id}.webp`, item_deleted: `/mod/deleted/t/${+n.item_id}.webp` }[n.type];
    const pic = window.f0ckThumb(n);
    return `<span class="v2-nthumb${isBlurred(n.item_mode, m) ? ' v2-nblur' : ''}"><img src="${esc(own || pic)}" alt="" data-on="error:img-fallback" data-fallback="${esc(pic)}" data-fallback-hide></span>`;
  };

  const row = (n, m) => {
    const r = describe(n);
    const tag = r.href ? 'a' : 'div';
    return `<${tag}${r.href ? ` href="${esc(r.href)}"` : ''} class="v2-nrow v2-unread" data-id="${+n.id}" data-type="${esc(n.type)}" data-item-id="${esc(n.item_id)}" data-item-slug="${esc(n.item_slug)}">
      ${thumb(n, r.icon, m)}
      <span class="v2-ntext">
        <span class="v2-nhead"><span class="v2-nwho"${r.color ? ` data-color="${esc(r.color)}"` : ''}>${esc(r.who || tr('notif_system', 'System'))}</span> <time class="v2-ntime timeago" data-iso="${esc(n.created_at)}" tooltip="${esc(new Date(n.created_at).toLocaleString())}">${esc(window.f0ckTimeAgo(n.created_at))}</time></span>
        <span class="v2-nmsg">${esc(r.text)}</span>
        ${r.reason ? `<span class="v2-nreason">${esc(r.reason)}</span>` : ''}
        ${r.url ? `<span class="v2-nurl">${esc(r.url)}</span>` : ''}
      </span>
    </${tag}>`;
  };

  // ── showing what is unread ──
  const renderPanel = () => {
    const panel = document.getElementById('v2-npanel');
    if(!panel) return;
    const tabs = [...panel.querySelectorAll('[data-ntab]')];
    if(!tabs.some(t => t.dataset.ntab === panelTab)) panelTab = tabs[0]?.dataset.ntab;
    tabs.forEach(t => t.classList.toggle('active', t.dataset.ntab === panelTab));
    const list = panel.querySelector('.v2-nlist');
    const m = mode();
    list.innerHTML = ofTab(panelTab).map(n => row(n, m)).join('');
    list.querySelectorAll('[data-color]').forEach(el => {
      el.classList.add('v2-ncolor');
      el.style.setProperty('--user-color', el.dataset.color);
    });
  };

  const showCount = (el, count) => {
    if(!el) return;
    el.textContent = count > MAX_COUNT ? `${MAX_COUNT}+` : count;
    el.hidden = !count;
  };
  const renderCounts = () => {
    showCount(document.getElementById('v2-bell-count'), Object.keys(TABS).reduce((sum, tab) => sum + ofTab(tab).length, 0));
    document.querySelectorAll('[data-ncount]').forEach(el => showCount(el, ofTab(el.dataset.ncount).length));
  };

  // the dot on the thumbnails of items with something unread (the server draws it with the page:
  // snippets/posts.html)
  const markGrid = () => {
    const keys = new Set(unread.filter(n => n.item_id).flatMap(n => [String(n.item_id), String(n.item_slug || n.item_id)]));
    document.querySelectorAll('div.posts > a[data-mime]').forEach(a => {
      const has = keys.has((a.getAttribute('href') || '').split(/[?#]/)[0].split('/').pop());
      const dot = a.querySelector('.thumb-notif');
      if(has === !!dot) return;
      if(!has) {
        const flags = dot.parentElement;
        dot.remove();
        if(!flags.children.length) flags.remove();
        return;
      }
      let flags = a.querySelector('.thumb-flags');
      if(!flags) {
        flags = document.createElement('span');
        flags.className = 'thumb-flags';
        a.append(flags);
      }
      const flag = document.createElement('span');
      flag.className = 'thumb-flag thumb-notif';
      flag.title = 'new comments';
      flag.textContent = '\u25cf';
      flags.append(flag);
    });
  };

  const render = () => { renderCounts(); renderPanel(); markGrid(); };

  let asking = 0;
  const refresh = async () => {
    if(document.hidden || !document.getElementById('nav-notifs')) return; // asked again when the tab is looked at
    const mine = ++asking;
    await marking;
    let data = null;
    try { data = await (await fetch('/api/notifications', { credentials: 'same-origin' })).json(); } catch { return; }
    if(mine !== asking || !data?.success) return;
    unread = (data.notifications || []).filter(n => !n.is_read);
    loaded = true;
    render();
    // finished links of the quick upload (upload.js)
    const uploads = unread.filter(n => n.type === 'upload_success' || n.type === 'upload_error');
    if(uploads.length) document.dispatchEvent(new CustomEvent('f0ck:upload_bg_update', { detail: uploads }));
    addNewRows();
  };
  let timer = null;
  const refreshSoon = () => { clearTimeout(timer); timer = setTimeout(refresh, 300); };

  // ── the notifications page ──
  const fetchRows = async (tab, page) => {
    const data = await (await fetch(`/ajax/notifications?page=${page}&tab=${encodeURIComponent(tab)}`, { credentials: 'same-origin' })).json();
    if(!data.success) throw new Error('notifications');
    const box = document.createElement('template');
    box.innerHTML = data.html;
    return { rows: [...box.content.querySelectorAll('.v2-nrow')], next: data.nextPage };
  };
  const shownIds = list => new Set([...list.querySelectorAll('.v2-nrow')].map(r => r.dataset.id));

  // what arrived while the page is open goes on top
  const addNewRows = async () => {
    const list = pageList();
    if(!list || !TABS[list.dataset.tab] || /[?&]page=(?!1(?:&|$))/.test(location.search)) return;
    const before = shownIds(list);
    const newest = Math.max(0, ...[...before].map(Number));
    if(!ofTab(list.dataset.tab).some(n => +n.id > newest)) return;
    try {
      const { rows } = await fetchRows(list.dataset.tab, 1);
      if(!list.isConnected) return;
      const shown = shownIds(list);
      list.prepend(...rows.filter(r => !shown.has(r.dataset.id) && +r.dataset.id > newest));
    } catch { /* the next event tries again */ }
  };

  let loadingOlder = false;
  const loadOlder = async () => {
    const link = document.getElementById('v2-notif-older');
    const list = pageList();
    if(!link || !list || loadingOlder) return;
    loadingOlder = true;
    try {
      const { rows, next } = await fetchRows(list.dataset.tab, link.dataset.page);
      if(!list.isConnected) return;
      // (new ones on top moved the pages on: some of these may be here already)
      const shown = shownIds(list);
      list.append(...rows.filter(r => !shown.has(r.dataset.id)));
      if(next) {
        link.dataset.page = next;
        link.href = `/notifications?tab=${encodeURIComponent(list.dataset.tab)}&page=${next}`;
      } else link.remove();
    } catch {
      window.flashMessage?.('could not load older notifications', 3000, 'error');
    } finally {
      loadingOlder = false;
    }
    watchOlder();
  };
  let io = null;
  const watchOlder = () => {
    io?.disconnect();
    const link = document.getElementById('v2-notif-older');
    if(!link) return;
    // (observed anew after every page: one that is still in view counts again)
    io = new IntersectionObserver(seen => { if(seen.some(e => e.isIntersecting)) loadOlder(); }, { rootMargin: '500px' });
    io.observe(link);
  };

  // /notifications#notif-12: the one to look at
  const highlight = () => {
    const id = location.hash.match(/^#notif-\d+$/)?.[0].slice(1);
    const el = id && pageList() && document.getElementById(id);
    if(!el) return;
    el.scrollIntoView({ block: 'center' });
    el.classList.add('v2-nhl');
    setTimeout(() => el.classList.remove('v2-nhl'), 2500);
  };

  // ── reading ──
  const readRow = el => {
    const { id, type, itemId } = el.dataset;
    const sameItem = (item, t) => itemId && String(item) === itemId && !EXPLICIT.includes(t);
    const wasUnread = el.classList.contains('v2-unread');
    const items = unread.some(n => sameItem(n.item_id, n.type)) || (wasUnread && sameItem(itemId, type));
    unread = unread.filter(n => String(n.id) !== id && !sameItem(n.item_id, n.type));
    pageList()?.querySelectorAll('.v2-unread').forEach(r => {
      if(r.dataset.id === id || sameItem(r.dataset.itemId, r.dataset.type)) r.classList.remove('v2-unread');
    });
    renderCounts();
    markGrid();
    // after the click went on to the page change: a request that changes something drops the pages
    // loaded ahead (f0ck.js <navigation>), the one clicked among them
    mark(new Promise(done => { setTimeout(done); }).then(() => Promise.all([
      wasUnread ? post(`/api/notifications/${id}/read`) : null,
      items ? post(`/api/notifications/item/${itemId}/read`) : null
    ])).then(() => ({ ok: true })));
  };

  const readAll = async tab => {
    if(!await mark(post(`/api/notifications/read?tab=${encodeURIComponent(tab)}`))) {
      window.flashMessage?.('could not mark them read', 3000, 'error');
      return;
    }
    asking++; // an answer still on its way is older than this
    unread = unread.filter(n => !TABS[tab]?.includes(n.type));
    const list = pageList();
    if(list?.dataset.tab === tab) list.querySelectorAll('.v2-unread').forEach(r => r.classList.remove('v2-unread'));
    render();
  };

  // ── the panel ──
  const setOpen = open => {
    const li = bell();
    if(!li || li.classList.contains('v2-nopen') === open) return;
    if(open) renderPanel(); // times and mode of now
    li.classList.toggle('v2-nopen', open);
    document.getElementById('nav-notifs').setAttribute('aria-expanded', open);
  };

  document.addEventListener('click', e => {
    const plain = e.button === 0 && !e.ctrlKey && !e.metaKey && !e.shiftKey && !e.altKey;
    if(e.target.closest('#nav-notifs')) {
      if(!plain) return;
      e.preventDefault();
      setOpen(!bell().classList.contains('v2-nopen'));
      return;
    }
    const panel = e.target.closest('#v2-npanel');
    if(!panel) setOpen(false);
    const tab = panel && e.target.closest('[data-ntab]');
    if(tab) {
      panelTab = tab.dataset.ntab;
      renderPanel();
      return;
    }
    if(panel && e.target.closest('.v2-nreadall')) {
      readAll(panelTab);
      return;
    }
    if(e.target.closest('#v2-notif-older') && plain) {
      e.preventDefault();
      loadOlder();
      return;
    }
    const el = e.target.closest('.v2-nrow');
    if(!el) {
      if(panel && e.target.closest('a')) setOpen(false);
      return;
    }
    const blurred = e.target.closest('.v2-nthumb.v2-nblur');
    if(blurred) { // the first click only shows the picture
      e.preventDefault();
      blurred.classList.remove('v2-nblur');
      return;
    }
    readRow(el);
    if(!panel || !plain) return;
    if(el.matches('a')) setOpen(false);
    el.remove();
    // (the link is followed by f0ck.js <navigation>, or jumps to the comment on this very page)
  });

  document.addEventListener('keydown', e => {
    if(e.key !== 'Escape' || !bell()?.classList.contains('v2-nopen')) return;
    setOpen(false);
    document.getElementById('nav-notifs').focus();
  });

  document.addEventListener('submit', e => {
    if(e.target.id !== 'v2-notif-readall') return;
    e.preventDefault();
    readAll(pageList().dataset.tab);
  });

  window.addEventListener('hashchange', highlight);
  document.addEventListener('v2:page', highlight); // after the scroll position of a new page is set
  document.addEventListener('visibilitychange', () => { if(!document.hidden) refreshSoon(); });
  // live events keep it up to date; this only catches a dropped connection
  setInterval(refresh, 300000);

  window.v2Page.onPage(() => {
    const fe = window.f0ckFrontend = window.f0ckFrontend || {};
    fe.notify = refreshSoon;
    if(loaded) render(); // the navbar is a new one: what is known already, without waiting
    refresh();
    watchOlder();
    window.v2Page.onLeave(() => io?.disconnect());
  });
  highlight();
})();
