// The small arrow next to a name (views/snippets/name-menu.html, entries: server/src/name_menu.rs). The menu
// opens by itself (<details>); this closes it again, builds it for f0ckm's comments, and for who may ban
// asks whether the poster is banned and opens the dialogs in place (server/src/routes/mod_history.rs).
(() => {
  'use strict';
  const BAN = '/api/v2/posters/ban';
  const csrf = () => window.f0ckSession?.csrf_token || '';
  const flash = (msg, type) => {
    if (typeof window.flashMessage === 'function') window.flashMessage(msg, 4000, type);
    else window.showFlash?.(msg, type);
  };

  const labels = (() => { try { return JSON.parse(document.currentScript.dataset.labels); } catch { return {}; } })();
  const esc = (t) => String(t ?? '').replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);

  /** The menu as markup, for comments drawn in the browser (comments.js); the entries of name_menu.rs. */
  window.f0ckNameMenu = (kind, id, { user, uid, anon, guest }) => {
    const me = window.f0ckSession || {};
    if (me.is_anonymized || !user || (!anon && ['deleted_user', 'board_anonymous'].includes(user))) return '';
    const own = !!me.id && Number(uid) === Number(me.id);
    const list = [];
    const add = (key, href, more = '') => list.push(`<a href="${esc(href)}"${more}>${esc(labels[key] || key)}</a>`);
    if (!anon) {
      const home = `/user/${encodeURIComponent(user.toLowerCase())}`;
      add('profile', home);
      add('uploads', `${home}/uploads`);
      add('comments', `${home}/comments`);
      if (me.logged_in && !me.is_anon && !own && me.private_messages) add('message', `/messages/${encodeURIComponent(user)}`);
    }
    if (me.can?.mod_ban && !own) {
      const page = `/mod/history/${kind}/${id}`;
      add('history', page, ' rel="nofollow" class="f0ck-who-staff"');
      add(guest ? 'ban_ip' : 'ban', `${page}#ban`, ' rel="nofollow" data-who-act="ban"');
    }
    return list.length ? `<details class="f0ck-who" name="f0ck-who" data-kind="${kind}" data-id="${id}"><summary aria-label="Menu"></summary><span class="f0ck-who-box">${list.join('')}</span></details>` : '';
  };

  const api = async (url, body) => {
    const r = await fetch(url, body ? {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'Accept': 'application/json', 'Content-Type': 'application/json', 'X-Requested-With': 'XMLHttpRequest', 'X-CSRF-Token': csrf() },
      body: JSON.stringify({ ...body, csrf_token: csrf() }),
    } : { credentials: 'same-origin', cache: 'no-store', headers: { 'Accept': 'application/json', 'X-Requested-With': 'XMLHttpRequest' } });
    const data = await r.json().catch(() => null);
    if (!data?.success) throw new Error(data?.msg || `Error ${r.status}`);
    return data;
  };

  const closeMenus = (but) => document.querySelectorAll('.f0ck-who[open]').forEach((d) => { if (d !== but) d.open = false; });

  // what the menu says about the address, asked each time it opens
  const states = new WeakMap();
  const state = async (menu) => {
    const box = menu.querySelector('.f0ck-who-box');
    const line = (text, cls = 'f0ck-who-state') => {
      const n = document.createElement('span');
      n.className = cls;
      n.textContent = text;
      return n;
    };
    let d;
    try { d = await api(`${BAN}?kind=${menu.dataset.kind}&id=${menu.dataset.id}`); } catch (err) { d = { failed: err.message }; }
    if (!menu.isConnected) return;
    states.set(menu, d);
    box.querySelectorAll('.f0ck-who-state, .f0ck-who-unban').forEach((n) => n.remove());
    box.classList.toggle('is-unknown', !!d.failed || d.stored === false);
    if (d.failed || d.stored === false) { box.prepend(line(d.failed || d.msg)); return; }
    const ban = box.querySelector('[data-who-act="ban"]');
    ban.textContent = d.ban ? 'Change the ban' : (labels[d.guest ? 'ban_ip' : 'ban'] || 'Ban');
    if (d.ban?.can_lift) {
      const b = document.createElement('button');
      b.type = 'button';
      b.className = 'f0ck-who-unban';
      b.dataset.whoAct = 'unban';
      b.textContent = 'Unban';
      ban.after(b);
    }
    if (d.ban) box.prepend(...d.ban.lines.map((t) => line(t)));
    else if (d.own && d.guest) box.prepend(line('This is your own address.'));
  };

  // (toggle doesn't bubble)
  document.addEventListener('toggle', (e) => {
    const menu = e.target;
    if (!menu.matches?.('.f0ck-who')) return;
    const box = menu.querySelector('.f0ck-who-box');
    box.classList.remove('is-left');
    if (!menu.open) return;
    closeMenus(menu);
    box.classList.toggle('is-left', box.getBoundingClientRect().right > document.documentElement.clientWidth - 4);
    if (menu.querySelector('[data-who-act]')) state(menu);
  }, true);

  const open = (menu, name) => {
    const dlg = document.querySelector(`[data-who-dialog="${name}"]`);
    if (!dlg) return false;
    const form = dlg.querySelector('form');
    form.reset();
    form.dataset.kind = menu.dataset.kind;
    form.dataset.id = menu.dataset.id;
    dlg.querySelector('.f0ck-ask-problem').hidden = true;
    if (name === 'ban') {
      const d = states.get(menu);
      const now = dlg.querySelector('.f0ck-who-now');
      now.textContent = d?.ban ? d.ban.lines.join('\n') : '';
      now.hidden = !d?.ban;
      dlg.querySelector('[data-who-title]').textContent = d?.guest ? 'Ban the IP address of this guest' : 'Ban this account';
      dlg.querySelector('.f0ck-who-check').hidden = !d?.range;
      dlg.querySelector('[data-who-bulk]')?.toggleAttribute('hidden', !d?.bulk);
      const ok = dlg.querySelector('[type="submit"]');
      ok.textContent = d?.ban ? 'Change the ban' : (labels[d?.guest ? 'ban_ip' : 'ban'] || 'Ban');
      // (the server refuses it too: it would lock the moderator out)
      ok.disabled = !!d?.own;
      if (d?.own) {
        const problem = dlg.querySelector('.f0ck-ask-problem');
        problem.textContent = d.guest ? 'This is your own address, you can\'t ban it.' : 'You can\'t ban yourself.';
        problem.hidden = false;
      }
    }
    dlg.showModal();
    return true;
  };

  // before the frontends' own handlers: these links aren't pages to load in place
  document.addEventListener('click', (e) => {
    const act = e.target.closest?.('[data-who-act]');
    const menu = e.target.closest?.('.f0ck-who');
    if (!menu) closeMenus();
    if (e.target.closest?.('[data-who-close]') || e.target.matches?.('dialog.f0ck-who-dialog')) {
      e.target.closest('dialog').close();
      return;
    }
    if (!act || !menu || e.button || e.ctrlKey || e.metaKey || e.shiftKey) return;
    const what = act.dataset.whoAct;
    if (what === 'unban') {
      e.preventDefault();
      e.stopPropagation();
      act.disabled = true;
      api('/api/v2/posters/unban', { kind: menu.dataset.kind, id: menu.dataset.id })
        .then((d) => { menu.open = false; flash(d.msg, 'success'); })
        .catch((err) => { act.disabled = false; flash(err.message, 'error'); });
    } else if (open(menu, what)) {
      e.preventDefault();
      e.stopPropagation();
      menu.open = false;
    }
  }, true);

  document.addEventListener('keydown', (e) => {
    const menu = e.key === 'Escape' && document.querySelector('.f0ck-who[open]');
    if (!menu) return;
    e.stopPropagation();
    menu.open = false;
    menu.querySelector('summary').focus();
  }, true);

  document.querySelectorAll('.f0ck-who-dialog').forEach((dlg) => {
    // the page's own keys and form scripts don't see any of it
    ['keydown', 'keyup', 'keypress'].forEach((t) => dlg.addEventListener(t, (e) => e.stopPropagation()));
    dlg.querySelector('form').addEventListener('submit', async (e) => {
      e.preventDefault();
      e.stopPropagation();
      const form = e.currentTarget;
      const problem = form.querySelector('.f0ck-ask-problem');
      const ok = form.querySelector('[type="submit"]');
      ok.disabled = true;
      problem.hidden = true;
      try {
        const d = await api(form.getAttribute('action'), { ...Object.fromEntries(new FormData(form)), kind: form.dataset.kind, id: form.dataset.id });
        dlg.close();
        flash(d.msg, 'success');
      } catch (err) {
        problem.textContent = err.message;
        problem.hidden = false;
      } finally {
        ok.disabled = false;
      }
    });
  });
})();
