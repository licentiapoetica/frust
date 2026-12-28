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
            if (card) {
              node.open = card.open;
              var was = card.querySelector('[data-banners]');
              var now = node.querySelector('[data-banners]');
              if (was && now) now.open = was.open;
              card.remove();
            }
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

  function post(form, body) {
    return fetch(form.getAttribute('action'), {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'Accept': 'application/json', 'X-Requested-With': 'XMLHttpRequest', 'X-CSRF-Token': form.querySelector('input[name="csrf_token"]').value },
      body: body
    }).then(function (r) { return r.json().catch(function () { return { success: false, msg: 'Error ' + r.status }; }); });
  }

  // Banners: every picked picture on its own, so one that is refused doesn't stop the others. Only the
  // board's banner part comes again: what is typed in its form stays.
  function refreshBanners(id) {
    return fetch('/admin/boards', { credentials: 'same-origin', cache: 'no-store' })
      .then(function (r) { if (!r.ok) throw new Error(r.status); return r.text(); })
      .then(function (html) {
        var sel = '#board-' + id + ' [data-banners]';
        var fresh = new DOMParser().parseFromString(html, 'text/html').querySelector(sel);
        var old = root.querySelector(sel);
        if (!fresh || !old) return;
        fresh = document.importNode(fresh, true);
        fresh.open = old.open;
        old.replaceWith(fresh);
      });
  }

  function sendBanners(form) {
    var id = form.querySelector('input[name="id"]').value;
    var button = form.querySelector('button[type="submit"]');
    button.disabled = true;
    var jobs;
    if (form.matches('[data-banner-add]')) {
      jobs = Array.from(form.querySelector('input[type="file"]').files).map(function (file) {
        var d = new FormData();
        d.append('id', id);
        d.append('file', file);
        return { body: d, name: file.name };
      });
    } else {
      jobs = [{ body: new URLSearchParams(new FormData(form)) }];
    }
    var done = 0;
    var last = '';
    var problems = [];
    jobs.reduce(function (before, job) {
      return before.then(function () { return post(form, job.body); }).then(function (data) {
        if (data.success) { done++; last = data.msg; } else problems.push((job.name ? job.name + ': ' : '') + (data.msg || 'Failed'));
      });
    }, Promise.resolve())
      .catch(function () { problems.push('Network error'); })
      .then(function () {
        if (done) flash(done > 1 ? done + ' banners added.' : last, 'success');
        if (problems.length) flash(problems.join(' '), 'error');
        return done ? refreshBanners(id) : null;
      })
      .catch(function () { flash('Network error', 'error'); })
      .then(function () { if (button.isConnected) button.disabled = false; });
  }

  root.addEventListener('submit', function (e) {
    var banners = e.target.closest('form[data-banner-add], form[data-banner-delete]');
    if (banners) {
      e.preventDefault();
      sendBanners(banners);
      return;
    }
    var form = e.target.closest('form[data-board-form], form[data-board-delete], form[data-board-leftovers]');
    if (!form) return;
    e.preventDefault();
    var field = form.querySelector('input[name="id"]');
    var id = field ? field.value : '';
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
