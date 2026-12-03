// Server errors admin page (views/admin/errors.html): sends the clear forms with fetch and swaps the
// list ([data-errs-live]) for the server's fresh one, after a clear and every 30 s, so new errors
// show up without a reload. Without JavaScript the forms post and come back (crate::nojs).
(function () {
  'use strict';
  var root = document.getElementById('adm-errs');
  if (!root) return;
  var busy = false;

  function flash(msg, type) {
    if (typeof window.flashMessage === 'function') window.flashMessage(msg, 3000, type || 'info');
  }

  function csrf(form) {
    return (typeof window.getCsrfToken === 'function' && window.getCsrfToken()) ||
      (form.querySelector('input[name="csrf_token"]') || {}).value || '';
  }

  function refresh() {
    if (busy) return Promise.resolve();
    busy = true;
    // the open tab (?tab=warnings) comes along
    return fetch(location.pathname + location.search, { credentials: 'same-origin', cache: 'no-store' })
      .then(function (r) { if (!r.ok) throw new Error(r.status); return r.text(); })
      .then(function (html) {
        var doc = new DOMParser().parseFromString(html, 'text/html');
        root.querySelectorAll('[data-errs-live]').forEach(function (el) {
          var fresh = doc.querySelector('[data-errs-live="' + el.getAttribute('data-errs-live') + '"]');
          if (!fresh) return;
          // keep opened "Latest message" boxes open
          var open = Array.prototype.map.call(el.querySelectorAll('details[open]'), function (d) { return d.closest('.adm-err').id; });
          var node = document.importNode(fresh, true);
          open.forEach(function (id) { var d = node.querySelector('#' + id + ' details'); if (d) d.open = true; });
          el.replaceWith(node);
        });
      })
      .catch(function () { /* server restarting: next time */ })
      .then(function () { busy = false; });
  }

  root.addEventListener('submit', function (e) {
    var form = e.target.closest('form.adm-errs-form');
    if (!form) return;
    e.preventDefault();
    if (form.classList.contains('adm-errs-clear-all') && !confirm('Clear the whole list of this tab?')) return;
    var button = form.querySelector('button[type="submit"]');
    if (button) button.disabled = true;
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
        flash(data.msg || (data.success ? 'Done' : 'Failed'), data.success ? 'success' : 'error');
        if (data.success) return refresh();
      })
      .catch(function () { flash('Network error', 'error'); })
      .then(function () { if (button && button.isConnected) button.disabled = false; });
  });

  setInterval(function () { if (!document.hidden) refresh(); }, 30000);
})();
