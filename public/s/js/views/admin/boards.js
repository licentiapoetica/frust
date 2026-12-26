// Boards admin page (views/admin/boards.html). Its forms work without JavaScript; here they are sent
// with fetch and the page's parts come again from a fresh render. A board's card is only swapped when
// it was the one saved, so what is typed in another one stays.
(function () {
  'use strict';
  var root = document.getElementById('adm-boards');
  if (!root || root.dataset.wired) return;
  root.dataset.wired = '1';

  function flash(msg, type) {
    if (typeof window.flashMessage === 'function') window.flashMessage(msg, 4000, type || 'info');
  }

  function refresh(id, made) {
    return fetch('/admin/boards', { credentials: 'same-origin', cache: 'no-store' })
      .then(function (r) { if (!r.ok) throw new Error(r.status); return r.text(); })
      .then(function (html) {
        var doc = new DOMParser().parseFromString(html, 'text/html');
        root.querySelectorAll('[data-boards-live]').forEach(function (el) {
          var name = el.getAttribute('data-boards-live');
          var fresh = doc.querySelector('[data-boards-live="' + name + '"]');
          if (fresh && (name !== 'new' || made)) el.replaceWith(document.importNode(fresh, true));
        });
        var list = root.querySelector('[data-boards-list]');
        var old = {};
        list.querySelectorAll('[data-board]').forEach(function (c) { old[c.dataset.board] = c; });
        doc.querySelectorAll('[data-boards-list] > [data-board]').forEach(function (fresh) {
          var key = fresh.dataset.board;
          var card = old[key];
          if (!card || key === id) {
            var node = document.importNode(fresh, true);
            if (card) { node.open = card.open; card.remove(); }
            card = node;
          }
          delete old[key];
          list.appendChild(card);
        });
        Object.keys(old).forEach(function (key) { old[key].remove(); });
        var cats = document.getElementById('board-categories');
        var freshCats = doc.getElementById('board-categories');
        if (cats && freshCats) cats.replaceWith(document.importNode(freshCats, true));
      });
  }

  root.addEventListener('submit', function (e) {
    var form = e.target.closest('form[data-board-form], form[data-board-delete]');
    if (!form) return;
    e.preventDefault();
    var id = form.querySelector('input[name="id"]').value;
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
        if (data.success) return refresh(id, id === '0');
      })
      .catch(function () { flash('Network error', 'error'); })
      .then(function () { if (button.isConnected) button.disabled = false; });
  });
})();
