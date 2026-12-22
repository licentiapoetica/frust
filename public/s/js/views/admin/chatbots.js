// Chat bots (views/admin/chatbots.html). Without JavaScript every bot and bot admin is a plain form
// (crate::nojs). Here the forms are sent in place: only the bot that was saved is shown afresh, so
// what is typed into the others stays, and each bot's status is followed live. The settings of the
// uploads on the same page are saved by site-settings.js.
(function () {
  'use strict';
  var root = document.getElementById('adm-site');
  if (!root || !root.querySelector('[data-bots]')) return;

  function flash(msg, type) {
    if (typeof window.flashMessage === 'function') window.flashMessage(msg, 4000, type || 'info');
  }

  function csrf(form) {
    return (typeof window.getCsrfToken === 'function' && window.getCsrfToken()) ||
      (form.querySelector('input[name="csrf_token"]') || {}).value || '';
  }

  // The page as the server has it now: bots that are new or gone, the one just saved, the bot admins
  function refresh(id) {
    return fetch(location.pathname, { credentials: 'same-origin', cache: 'no-store' })
      .then(function (r) { if (!r.ok) throw new Error(r.status); return r.text(); })
      .then(function (html) {
        var doc = new DOMParser().parseFromString(html, 'text/html');
        var list = root.querySelector('[data-bots]');
        var fresh = doc.querySelector('[data-bots]');
        if (!fresh) return;
        list.querySelectorAll('[data-bot], [data-bots-none]').forEach(function (el) {
          var same = el.dataset.bot && fresh.querySelector('[data-bot="' + el.dataset.bot + '"]');
          if (!same) el.remove();
          else if (el.dataset.bot === id) el.replaceWith(document.importNode(same, true));
        });
        fresh.querySelectorAll('[data-bot], [data-bots-none]').forEach(function (el) {
          if (el.dataset.bot && list.querySelector('[data-bot="' + el.dataset.bot + '"]')) return;
          var added = document.importNode(el, true);
          list.appendChild(added);
          var first = added.querySelector('input[type="text"], input[type="password"]');
          if (first) first.focus();
        });
        if (id === 'admins') root.querySelector('[data-bot-admins]').innerHTML = doc.querySelector('[data-bot-admins]').innerHTML;
      });
  }

  root.addEventListener('submit', function (e) {
    var form = e.target.closest('form.adm-bot-form');
    if (!form) return;
    e.preventDefault();
    if (form.dataset.confirm && !window.confirm(form.dataset.confirm)) return;
    var card = form.closest('[data-bot]');
    var part = card ? card.dataset.bot : form.closest('[data-bot-admins]') ? 'admins' : '';
    var button = e.submitter;
    if (button) button.disabled = true;
    root.querySelectorAll('.adm-site-row-error').forEach(function (el) { el.classList.remove('adm-site-row-error'); });
    fetch(form.getAttribute('action'), {
      method: 'POST',
      credentials: 'same-origin',
      headers: {
        'Accept': 'application/json',
        'X-Requested-With': 'XMLHttpRequest',
        'X-CSRF-Token': csrf(form),
        'Content-Type': 'application/x-www-form-urlencoded'
      },
      body: new URLSearchParams(new FormData(form))
    })
      .then(function (r) { return r.json().catch(function () { return { success: false, msg: 'Error ' + r.status }; }); })
      .then(function (data) {
        if (data.success) {
          flash(data.msg || 'Saved', 'success');
          return refresh(part).catch(function () { flash('Saved. Reload the page to see it.', 'info'); });
        }
        flash(data.msg || 'Saving failed', 'error');
        var row = data.field && form.querySelector('[data-field="' + data.field + '"]');
        if (!row) return;
        row.classList.add('adm-site-row-error');
        var input = row.querySelector('input:not([type="hidden"]), textarea');
        if (input) input.focus();
      })
      .catch(function () { flash('Network error: not saved', 'error'); })
      .then(function () { if (button) button.disabled = false; });
  });

  // How the bots are doing, until the page is left
  function follow() {
    if (!root.isConnected) return clearInterval(timer);
    if (document.hidden || !root.querySelector('[data-bot]')) return;
    fetch('/api/v2/admin/chatbots/status', {
      credentials: 'same-origin',
      cache: 'no-store',
      headers: { 'Accept': 'application/json', 'X-Requested-With': 'XMLHttpRequest' }
    })
      .then(function (r) { return r.ok ? r.json() : {}; })
      .then(function (data) {
        root.querySelectorAll('[data-bot]').forEach(function (card) {
          var now = data.bots && data.bots[card.dataset.bot];
          var line = card.querySelector('[data-bot-status]');
          if (!now || !line) return;
          line.textContent = now.text;
          line.className = 'adm-bot-status is-' + now.state;
        });
      })
      .catch(function () { /* the next round tries again */ });
  }
  var timer = setInterval(follow, 3000);
})();
