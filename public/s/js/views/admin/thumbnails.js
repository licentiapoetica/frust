// Thumbnails admin page (views/admin/thumbnails.html). Without JavaScript the forms post and come
// back (crate::nojs). Here they are sent with fetch, and while a run is on its numbers are fetched
// every 3 s (every 15 s else: another admin may start one).
(function () {
  'use strict';
  var root = document.getElementById('adm-thumbs');
  if (!root) return;
  var asked = 0;
  var ticks = 0;

  function flash(msg, type) {
    if (typeof window.flashMessage === 'function') window.flashMessage(msg, 3000, type);
  }

  function part() { return document.getElementById('adm-thumbs-run'); }

  // Swaps the run and the form for the server's fresh ones. By itself (`quiet`) the form stays as it
  // is being filled in until a run is on.
  function refresh(quiet) {
    var mine = ++asked;
    return fetch('/admin/thumbnails', { credentials: 'same-origin', cache: 'no-store' })
      .then(function (r) { if (!r.ok) throw new Error(r.status); return r.text(); })
      .then(function (html) {
        // an older answer than the one of a click just now
        if (mine !== asked) return;
        var old = part();
        var fresh = new DOMParser().parseFromString(html, 'text/html').getElementById('adm-thumbs-run');
        if (!old || !fresh) return;
        if (quiet && !old.hasAttribute('data-on') && !fresh.hasAttribute('data-on')) return;
        // the keyboard's place and the opened list stay
        var focused = old.contains(document.activeElement) && document.activeElement.closest('form');
        var open = old.querySelector('details[open]');
        fresh = document.importNode(fresh, true);
        old.replaceWith(fresh);
        if (open && fresh.querySelector('details')) fresh.querySelector('details').open = true;
        var again = focused && fresh.querySelector('form[action="' + focused.getAttribute('action') + '"] button');
        if (again) again.focus();
      })
      .catch(function () { /* server restarting: next time */ });
  }

  function send(form) {
    var button = form.querySelector('button[type="submit"]');
    var body = new URLSearchParams(new FormData(form));
    button.disabled = true;
    return fetch(form.getAttribute('action'), {
      method: 'POST',
      credentials: 'same-origin',
      headers: {
        'Accept': 'application/json',
        'X-Requested-With': 'XMLHttpRequest',
        'X-CSRF-Token': body.get('csrf_token') || '',
        'Content-Type': 'application/x-www-form-urlencoded'
      },
      body: body
    })
      .then(function (r) { return r.json().catch(function () { return { success: false, msg: 'Error ' + r.status }; }); })
      .then(function (data) {
        flash(data.msg || (data.success ? 'Done' : 'Failed'), data.success ? 'success' : 'error');
        // (what was typed stays when it was refused)
        return refresh(!data.success);
      })
      .catch(function () { flash('Network error', 'error'); })
      .then(function () { if (button.isConnected) button.disabled = false; });
  }

  root.addEventListener('submit', function (e) {
    var form = e.target.closest('form.adm-thumbs-form');
    if (!form) return;
    e.preventDefault();
    if (!/\/stop$/.test(form.getAttribute('action'))) { send(form); return; }
    window.f0ckAsk('Stop this run? A stopped one can\'t go on, only a paused one.', { yes: 'Stop it' }).then(function (yes) {
      // (the numbers may have been refreshed meanwhile, and the form with them)
      var now = yes && root.querySelector('form[action="' + form.getAttribute('action') + '"]');
      if (now) send(now);
    });
  });

  // This runs again on every visit: the timer goes with the page it belongs to
  var timer = setInterval(function () {
    if (!root.isConnected) { clearInterval(timer); return; }
    if (document.hidden) return;
    ticks++;
    var run = part();
    if ((run && run.dataset.status === 'running') || ticks % 5 === 0) refresh(true);
  }, 3000);
})();
