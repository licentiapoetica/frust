// Failed logins (views/admin/logins.html). Without JavaScript: a filter form, page links and unlock
// and ban forms. Here they work in place, and the list refreshes every 30 s while no row is open (so
// a reason being typed stays).
(function () {
  'use strict';
  var root = document.getElementById('adm-logins');
  if (!root) return;
  var filters = document.getElementById('login-filters');
  var asked = 0;
  var typing;

  function flash(msg, type) {
    if (typeof window.flashMessage === 'function') window.flashMessage(msg, 3000, type);
  }

  // Swaps the list for the server's fresh one; only the last request counts
  function refresh() {
    var mine = ++asked;
    return fetch(location.pathname + location.search, { credentials: 'same-origin', cache: 'no-store' })
      .then(function (r) { if (!r.ok) throw new Error(r.status); return r.text(); })
      .then(function (html) {
        if (mine !== asked) return;
        var doc = new DOMParser().parseFromString(html, 'text/html');
        root.querySelectorAll('[data-logins-live]').forEach(function (el) {
          var fresh = doc.querySelector('[data-logins-live="' + el.getAttribute('data-logins-live') + '"]');
          if (!fresh) return;
          var node = document.importNode(fresh, true);
          el.querySelectorAll('details[open]').forEach(function (d) {
            var same = node.querySelector('#' + d.id);
            if (same) same.open = true;
          });
          el.replaceWith(node);
        });
      })
      .catch(function () { /* server restarting: next time */ })
      .then(function () { if (mine === asked) filters.classList.remove('is-busy'); });
  }

  function apply() {
    clearTimeout(typing);
    var params = new URLSearchParams();
    new FormData(filters).forEach(function (v, k) { if (v.trim()) params.append(k, v.trim()); });
    var qs = params.toString();
    history.replaceState(history.state, '', filters.getAttribute('action') + (qs ? '?' + qs : ''));
    filters.classList.add('is-busy');
    refresh();
  }

  filters.addEventListener('input', function (e) {
    clearTimeout(typing);
    typing = setTimeout(apply, e.target.name === 'q' ? 300 : 0);
  });

  root.addEventListener('click', function (e) {
    var a = e.target.closest('a[data-logins-nav]');
    if (!a || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    e.preventDefault();
    history.replaceState(history.state, '', a.getAttribute('href'));
    refresh().then(function () { root.scrollIntoView(); });
  });

  root.addEventListener('submit', function (e) {
    e.preventDefault();
    if (e.target === filters) { apply(); return; }
    var form = e.target;
    var button = e.submitter;
    // with the button: it says whether the address or its subnet is banned
    var body = new FormData(form, button);
    if (button) button.disabled = true;
    fetch(form.getAttribute('action'), {
      method: 'POST',
      credentials: 'same-origin',
      headers: {
        'Accept': 'application/json',
        'X-Requested-With': 'XMLHttpRequest',
        'X-CSRF-Token': (window.getCsrfToken && window.getCsrfToken()) || form.elements.csrf_token.value,
        'Content-Type': 'application/x-www-form-urlencoded'
      },
      body: new URLSearchParams(body)
    })
      .then(function (r) { return r.json().catch(function () { return { success: false, msg: 'Error ' + r.status }; }); })
      .then(function (data) {
        flash(data.msg || (data.success && form.getAttribute('data-done')) || 'Failed', data.success ? 'success' : 'error');
        if (data.success) return refresh();
      })
      .catch(function () { flash('Network error', 'error'); })
      .then(function () { if (button) button.disabled = false; });
  });

  // This runs again on every visit: the timer goes with its page
  var timer = setInterval(function () {
    if (!root.isConnected) clearInterval(timer);
    else if (!document.hidden && !root.querySelector('details[open]')) refresh();
  }, 30000);
})();
