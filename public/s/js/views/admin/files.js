// The site's own pictures (views/admin/files.html): the plain forms sent in place, then the list
// swapped for the server's fresh one.
(function () {
  'use strict';
  var root = document.getElementById('adm-files');
  if (!root) return;

  function flash(msg, type) {
    if (typeof window.flashMessage === 'function') window.flashMessage(msg, 3000, type || 'success');
  }
  async function refresh() {
    var res = await fetch('/admin/files', { cache: 'no-store' });
    var fresh = new DOMParser().parseFromString(await res.text(), 'text/html').querySelector('[data-files-list]');
    var old = root.querySelector('[data-files-list]');
    if (fresh && old) old.replaceWith(document.importNode(fresh, true));
  }
  async function send(form, body) {
    var button = form.querySelector('button[type="submit"]');
    button.disabled = true;
    try {
      var res = await fetch(form.getAttribute('action'), {
        method: 'POST',
        headers: { Accept: 'application/json', 'X-Requested-With': 'XMLHttpRequest', 'X-CSRF-Token': form.querySelector('input[name="csrf_token"]').value },
        body: body,
      });
      var data = await res.json().catch(function () { return {}; });
      if (!res.ok || !data.success) throw new Error(data.msg || 'The server answered ' + res.status);
      flash(data.msg);
      form.reset();
      await refresh();
    } catch (err) {
      flash(err.message, 'error');
    }
    button.disabled = false;
  }

  root.addEventListener('submit', async function (e) {
    var form = e.target;
    e.preventDefault();
    if (form.hasAttribute('data-files-upload')) {
      send(form, new FormData(form));
    } else {
      var used = form.dataset.used;
      var text = 'Delete ' + form.dataset.filesDelete + '?' + (used ? ' It is used in: ' + used + '. The picture will be missing there.' : '');
      if (await window.f0ckAsk(text, { yes: 'Delete' })) send(form, new URLSearchParams(new FormData(form)));
    }
  });
  root.addEventListener('click', async function (e) {
    var b = e.target.closest('[data-files-copy]');
    if (!b) return;
    try {
      await navigator.clipboard.writeText(b.dataset.filesCopy);
      flash('Address copied');
    } catch (err) {
      flash('Could not copy: ' + b.dataset.filesCopy, 'error');
    }
  });
})();
