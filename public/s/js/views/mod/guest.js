// Everything from a guest's address (views/mod/guest.html): its forms are sent with fetch, then the page's
// contents come again from a fresh render.
(function () {
  'use strict';
  var root = document.getElementById('adm-guest');
  if (!root || root.dataset.wired) return;
  root.dataset.wired = '1';
  var url = location.pathname;

  function flash(msg, type) {
    if (typeof window.flashMessage === 'function') window.flashMessage(msg, 4000, type || 'info');
  }

  root.addEventListener('submit', function (e) {
    var form = e.target.closest('form[data-guest-form]');
    if (!form) return;
    e.preventDefault();
    if (!form.dataset.confirm) { send(form); return; }
    window.f0ckAsk(form.dataset.confirm, { yes: 'Delete' }).then(function (yes) { if (yes) send(form); });
  });

  function send(form) {
    var button = form.querySelector('button[type="submit"]');
    button.disabled = true;
    fetch(form.getAttribute('action'), {
      method: 'POST',
      credentials: 'same-origin',
      headers: {
        'Accept': 'application/json',
        'X-Requested-With': 'XMLHttpRequest',
        'X-CSRF-Token': form.querySelector('input[name="csrf_token"]').value,
        'Content-Type': 'application/x-www-form-urlencoded'
      },
      body: new URLSearchParams(new FormData(form))
    })
      .then(function (r) { return r.json().catch(function () { return { success: false, msg: 'Error ' + r.status }; }); })
      .then(function (data) {
        flash(data.msg || (data.success ? 'Done' : 'Failed'), data.success ? 'success' : 'error');
        if (!data.success) return;
        return fetch(url, { credentials: 'same-origin', cache: 'no-store' })
          .then(function (r) { if (!r.ok) throw new Error(r.status); return r.text(); })
          .then(function (html) {
            var fresh = new DOMParser().parseFromString(html, 'text/html').querySelector('[data-guest-live]');
            var cur = root.querySelector('[data-guest-live]');
            if (fresh && cur) cur.replaceWith(document.importNode(fresh, true));
          });
      })
      .catch(function () { flash('Network error', 'error'); })
      .then(function () { if (button.isConnected) button.disabled = false; });
  }
})();
