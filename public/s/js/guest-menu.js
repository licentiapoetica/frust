// The "?" next to the name of somebody who posted without an account (views/snippets/guest-menu.html),
// for moderators: ban, delete, everything from the address (server/src/routes/mod_guests.rs). The menu
// opens by itself (<details>); this asks whether the address is banned and opens the dialogs in place.
(() => {
  'use strict';
  const BAN = '/api/v2/guests/ban';
  const csrf = () => window.f0ckSession?.csrf_token || '';
  const flash = (msg, type) => {
    if (typeof window.flashMessage === 'function') window.flashMessage(msg, 4000, type);
    else window.showFlash?.(msg, type);
  };

  /** The menu as markup, for comments drawn in the browser (comments.js); same as the snippet. */
  window.f0ckGuestMenu = (kind, id) => {
    const page = `/mod/guest/${kind}/${id}`;
    return `<details class="f0ck-guest" name="f0ck-guest" data-kind="${kind}" data-id="${id}"><summary title="Guest: ban, delete, other posts" aria-label="Menu of this guest">?</summary><span class="f0ck-guest-box"><a href="${page}#ban" rel="nofollow" data-guest-act="ban">Ban</a><a href="${page}#delete" rel="nofollow" data-guest-act="delete">Delete their posts</a><a href="${page}" rel="nofollow">Everything from this address</a></span></details>`;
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

  const closeMenus = (but) => document.querySelectorAll('.f0ck-guest[open]').forEach((d) => { if (d !== but) d.open = false; });

  // what the menu says about the address, asked each time it opens
  const states = new WeakMap();
  const state = async (menu) => {
    const box = menu.querySelector('.f0ck-guest-box');
    const line = (text, cls = 'f0ck-guest-state') => {
      const n = document.createElement('span');
      n.className = cls;
      n.textContent = text;
      return n;
    };
    let d;
    try { d = await api(`${BAN}?kind=${menu.dataset.kind}&id=${menu.dataset.id}`); } catch (err) { d = { failed: err.message }; }
    if (!menu.isConnected) return;
    states.set(menu, d);
    box.querySelectorAll('.f0ck-guest-state, .f0ck-guest-unban').forEach((n) => n.remove());
    box.classList.toggle('is-unknown', !!d.failed || d.stored === false);
    if (d.failed || d.stored === false) { box.prepend(line(d.failed || d.msg)); return; }
    const ban = box.querySelector('[data-guest-act="ban"]');
    ban.hidden = d.own && !d.ban;
    ban.textContent = d.ban ? 'Change the ban' : 'Ban';
    if (d.ban?.can_lift) {
      const b = document.createElement('button');
      b.type = 'button';
      b.className = 'f0ck-guest-unban';
      b.dataset.guestAct = 'unban';
      b.textContent = 'Unban';
      ban.after(b);
    }
    if (d.ban) box.prepend(...d.ban.lines.map((t) => line(t)));
    else if (d.own) box.prepend(line('This is your own address.'));
  };

  // (toggle doesn't bubble)
  document.addEventListener('toggle', (e) => {
    const menu = e.target;
    if (!menu.matches?.('.f0ck-guest')) return;
    const box = menu.querySelector('.f0ck-guest-box');
    box.classList.remove('is-left');
    if (!menu.open) return;
    closeMenus(menu);
    box.classList.toggle('is-left', box.getBoundingClientRect().right > document.documentElement.clientWidth - 4);
    state(menu);
  }, true);

  const open = (menu, name) => {
    const dlg = document.querySelector(`[data-guest-dialog="${name}"]`);
    if (!dlg) return false;
    const form = dlg.querySelector('form');
    form.reset();
    form.dataset.kind = menu.dataset.kind;
    form.dataset.id = menu.dataset.id;
    dlg.querySelector('.f0ck-ask-problem').hidden = true;
    if (name === 'ban') {
      const d = states.get(menu);
      const now = dlg.querySelector('.f0ck-guest-now');
      now.textContent = d?.ban ? d.ban.lines.join('\n') : '';
      now.hidden = !d?.ban;
      dlg.querySelector('.f0ck-guest-check').hidden = d?.range === false;
      dlg.querySelector('[type="submit"]').textContent = d?.ban ? 'Change the ban' : 'Ban';
    }
    dlg.showModal();
    return true;
  };

  // before the frontends' own handlers: these links aren't pages to load in place
  document.addEventListener('click', (e) => {
    const act = e.target.closest?.('[data-guest-act]');
    const menu = e.target.closest?.('.f0ck-guest');
    if (!menu) closeMenus();
    if (e.target.closest?.('[data-guest-close]') || e.target.matches?.('dialog.f0ck-guest-dialog')) {
      e.target.closest('dialog').close();
      return;
    }
    if (!act || !menu || e.button || e.ctrlKey || e.metaKey || e.shiftKey) return;
    const what = act.dataset.guestAct;
    if (what === 'unban') {
      e.preventDefault();
      e.stopPropagation();
      act.disabled = true;
      api('/api/v2/guests/unban', { kind: menu.dataset.kind, id: menu.dataset.id })
        .then((d) => { menu.open = false; flash(d.msg, 'success'); })
        .catch((err) => { act.disabled = false; flash(err.message, 'error'); });
    } else if (open(menu, what)) {
      e.preventDefault();
      e.stopPropagation();
      menu.open = false;
    }
  }, true);

  document.addEventListener('keydown', (e) => {
    const menu = e.key === 'Escape' && document.querySelector('.f0ck-guest[open]');
    if (!menu) return;
    e.stopPropagation();
    menu.open = false;
    menu.querySelector('summary').focus();
  }, true);

  document.querySelectorAll('.f0ck-guest-dialog').forEach((dlg) => {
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
