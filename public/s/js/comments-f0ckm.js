/* f0ckm's page around the shared comment part (the comments themselves: comments-shared.js).
 * Moved here from the old comments.js, unchanged in behaviour:
 *   - comments hidden / shown (localStorage comments_hidden; the modern layout's left sidebar via
 *     window.toggleSidebarLeft, the legacy layout's slide behind the info box), the `c` hotkey,
 *     Ctrl+. to focus the comment field
 *   - the legacy layout's scroll-to-bottom / -top button
 *   - the subscribe bell (#subscribe-btn) in the item's info box
 */
(() => {
  if (window.f0ckmComments) return;
  const box = () => document.getElementById('comments-container');
  let legacySlide = null;

  const isHidden = (el) => el.classList.contains('faded-out') || el.classList.contains('is-hidden')
    || el.style.display === 'none' || document.body.classList.contains('sidebar-left-hidden')
    || document.body.classList.contains('comments-hidden') || localStorage.getItem('comments_hidden') === 'true';

  // the state the visitor left the comments in (body classes are set early by header.html)
  const restore = () => {
    const el = box();
    if (!el) return;
    legacySlide = null;
    document.body.classList.remove('comments-sliding');
    const layout = el.closest('.item-layout-container');
    const sidebar = el.closest('.item-sidebar-left');
    if (location.hash.startsWith('#c')) {
      el.classList.remove('faded-out', 'is-hidden');
      el.style.removeProperty('display');
      localStorage.setItem('comments_hidden', 'false');
      document.body.classList.remove('sidebar-left-hidden', 'comments-hidden');
      layout?.classList.remove('sidebar-hidden');
      if (sidebar) { sidebar.classList.remove('is-hidden'); sidebar.style.removeProperty('display'); }
    } else if (localStorage.getItem('comments_hidden') === 'true') {
      el.classList.add('faded-out', 'is-hidden');
      el.style.setProperty('display', 'none', 'important');
      document.body.classList.add('sidebar-left-hidden', 'comments-hidden');
      layout?.classList.add('sidebar-hidden');
      if (sidebar) { sidebar.classList.add('is-hidden'); sidebar.style.setProperty('display', 'none', 'important'); }
    }
    scrollButton();
  };

  // Legacy layout slide: the box shrinks from the bottom up while its content moves up by the same
  // amount, so the comments retract behind the box above them (reverse on show). Pressing again
  // mid-slide turns it around from where it is.
  const slideLegacy = (el, hide, layout, sidebar, siblings) => {
    const kids = Array.from(el.children);
    const DURATION = 900;
    const EASING = 'cubic-bezier(0.45, 0, 0.2, 1)';
    let startH = null;
    if (legacySlide) {
      if (legacySlide.el === el) startH = el.getBoundingClientRect().height;
      legacySlide.anims.forEach((a) => a.cancel());
      legacySlide = null;
    }
    if (!hide) {
      layout?.classList.remove('sidebar-hidden');
      document.body.classList.remove('sidebar-left-hidden', 'comments-hidden');
      document.body.classList.add('comments-sliding');
      el.classList.remove('is-hidden', 'faded-out');
      el.style.removeProperty('display');
      if (sidebar) { sidebar.classList.remove('is-hidden'); sidebar.style.removeProperty('display'); }
      siblings.forEach((s) => s.classList.remove('faded-out'));
      localStorage.setItem('comments_hidden', 'false');
      if (startH === null) startH = 0;
    } else {
      localStorage.setItem('comments_hidden', 'true');
      document.body.classList.add('comments-sliding');
      if (startH === null) startH = el.getBoundingClientRect().height;
    }
    const fullH = el.scrollHeight;
    const endH = hide ? 0 : fullH;
    // height + clipping through a class and a registered custom property (f0ckm.css), which beats the
    // Onara modal's `height: auto !important; overflow: visible !important`
    el.style.setProperty('--comments-slide-h', `${endH}px`);
    el.classList.add('is-comments-sliding');
    const frames = (h0, h1) => [{ transform: `translateY(${h0 - fullH}px)` }, { transform: `translateY(${h1 - fullH}px)` }];
    const share = fullH > 0 ? Math.abs(endH - startH) / fullH : 1;
    const opts = { duration: Math.round(DURATION * Math.max(0.3, Math.min(1, share))), easing: EASING };
    const anims = [el.animate([{ '--comments-slide-h': `${startH}px` }, { '--comments-slide-h': `${endH}px` }], opts)];
    kids.forEach((k) => anims.push(k.animate(frames(startH, endH), opts)));
    const slide = { dir: hide ? 'hide' : 'show', anims, el };
    legacySlide = slide;
    anims[0].onfinish = () => {
      if (legacySlide !== slide) return;
      legacySlide = null;
      el.classList.remove('is-comments-sliding');
      el.style.removeProperty('--comments-slide-h');
      if (!hide) { document.body.classList.remove('comments-sliding'); return; }
      el.classList.add('faded-out', 'is-hidden');
      el.style.setProperty('display', 'none', 'important');
      siblings.forEach((s) => s.classList.add('faded-out'));
      if (sidebar) { sidebar.classList.add('is-hidden'); sidebar.style.setProperty('display', 'none', 'important'); }
      layout?.classList.add('sidebar-hidden');
      document.body.classList.add('sidebar-left-hidden', 'comments-hidden');
      document.body.classList.remove('comments-sliding');
    };
  };

  const toggle = () => {
    const el = box();
    if (!el) return;
    if (document.body.classList.contains('layout-modern') && !document.body.classList.contains('onara-modal-open')) {
      if (window.innerWidth < 1000) return;
      if (typeof window.toggleSidebarLeft === 'function') { window.toggleSidebarLeft(); return; }
    }
    const layout = el.closest('.item-layout-container');
    const sidebar = el.closest('.item-sidebar-left');
    const siblings = sidebar ? [...sidebar.querySelectorAll('.sidebar-tags-container, .tag-controls')] : [];
    const hidden = isHidden(el);
    const reduceMotion = window.matchMedia?.('(prefers-reduced-motion: reduce)').matches;
    if (document.body.classList.contains('layout-legacy') && typeof el.animate === 'function' && !reduceMotion) {
      const running = legacySlide && legacySlide.el === el ? legacySlide : null;
      slideLegacy(el, !(running ? running.dir === 'hide' : hidden), layout, sidebar, siblings);
      return;
    }
    if (hidden) {
      layout?.classList.remove('sidebar-hidden');
      document.body.classList.remove('sidebar-left-hidden', 'comments-hidden');
      el.classList.remove('is-hidden');
      el.style.removeProperty('display');
      if (sidebar) { sidebar.classList.remove('is-hidden'); sidebar.style.removeProperty('display'); }
      localStorage.setItem('comments_hidden', 'false');
      void el.offsetWidth;
      el.classList.remove('faded-out');
      siblings.forEach((s) => s.classList.remove('faded-out'));
    } else {
      localStorage.setItem('comments_hidden', 'true');
      el.classList.add('faded-out');
      siblings.forEach((s) => s.classList.add('faded-out'));
      setTimeout(() => {
        if (!el.classList.contains('faded-out')) return;
        el.classList.add('is-hidden');
        el.style.setProperty('display', 'none', 'important');
        if (sidebar) { sidebar.classList.add('is-hidden'); sidebar.style.setProperty('display', 'none', 'important'); }
        layout?.classList.add('sidebar-hidden');
        document.body.classList.add('sidebar-left-hidden', 'comments-hidden');
      }, 300);
    }
  };

  document.addEventListener('keydown', (e) => {
    const tag = e.target.tagName?.toLowerCase();
    const typing = tag === 'input' || tag === 'textarea' || tag === 'select' || e.target.isContentEditable;
    if (!e.ctrlKey && !e.altKey && !e.metaKey && !e.shiftKey && !typing && e.key.toLowerCase() === 'c') toggle();
    if (e.ctrlKey && !e.altKey && !e.metaKey && e.key === '.') {
      const el = box();
      if (!el) return;
      e.preventDefault();
      const hidden = isHidden(el);
      if (hidden) toggle();
      const legacy = !!el.closest('.item-main-content');
      setTimeout(() => {
        const ta = el.querySelector('#comment-form textarea');
        if (!ta) return;
        if (legacy) window.scrollTo({ top: document.body.scrollHeight, behavior: 'smooth' });
        ta.focus();
        if (!legacy) ta.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
      }, hidden ? 320 : 0);
    }
  });

  // legacy layout: one button that goes to the end of the comments, then back to the top
  let scrollTimer = 0;
  const scrollButton = () => {
    const el = box();
    clearInterval(scrollTimer);
    if (!el || !document.body.classList.contains('layout-legacy')) return;
    let btn = el.querySelector('.scroll-to-bottom');
    if (!btn) {
      btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'scroll-to-bottom';
      btn.title = 'Scroll to bottom';
      btn.innerHTML = '<i class="fa-solid fa-chevron-down"></i>';
      const wrap = document.createElement('div');
      wrap.className = 'scroll-nav-wrapper';
      wrap.append(btn);
      el.prepend(wrap);
    }
    const end = () => el.querySelector('#comment-form, .cm-notice, .cm-login') || el;
    const update = () => {
      const at = btn.classList.contains('is-at-bottom');
      const top = end().getBoundingClientRect().top;
      if (!at && top <= window.innerHeight + 50) { btn.classList.add('is-at-bottom'); btn.title = 'Scroll to top'; }
      if (at && top > window.innerHeight + 250) { btn.classList.remove('is-at-bottom'); btn.title = 'Scroll to bottom'; }
    };
    btn.onclick = () => {
      if (btn.classList.contains('is-at-bottom')) window.scrollTo({ top: 0, behavior: 'smooth' });
      else end().scrollIntoView({ behavior: 'smooth', block: 'center' });
    };
    window.addEventListener('scroll', update, { passive: true });
    scrollTimer = setInterval(update, 1000);
  };

  // the subscribe bell in the item's info box
  const syncBell = (on) => document.querySelectorAll('#subscribe-btn').forEach((b) => {
    b.classList.toggle('active', on);
    b.classList.toggle('fa-solid', on);
    b.classList.toggle('fa-regular', !on);
    b.title = on ? 'Subscribed' : 'Subscribe';
  });
  document.addEventListener('click', async (e) => {
    const b = e.target.closest('#subscribe-btn');
    if (!b) return;
    e.preventDefault();
    if (b.classList.contains('is-busy')) return;
    const id = b.dataset.itemId || box()?.querySelector('[data-cm]')?.dataset.itemId;
    if (!id) return;
    b.classList.add('is-busy');
    try {
      const r = await fetch(`/api/subscribe/${id}`, { method: 'POST', credentials: 'same-origin', headers: { 'X-CSRF-Token': window.f0ckSession?.csrf_token || '' } });
      const j = await r.json();
      if (!j.success) { window.flashMessage?.('Failed to toggle subscription', 'error'); return; }
      syncBell(!!j.subscribed);
      const i18n = window.f0ckI18n || {};
      window.flashMessage?.((j.subscribed ? i18n.subscribed_thread : i18n.unsubscribed_thread) || (j.subscribed ? 'SUBSCRIBED TO THREAD' : 'UNSUBSCRIBED FROM THREAD'));
    } catch (_) { /* offline */ } finally {
      b.classList.remove('is-busy');
    }
  });
  // posting subscribes you to the thread
  window.addEventListener('f0ck:commentPosted', () => syncBell(true));

  window.f0ckmComments = { toggle, restore };
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', restore); else restore();
  document.addEventListener('f0ck:contentLoaded', restore);
})();
