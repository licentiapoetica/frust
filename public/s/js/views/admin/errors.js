// Server errors admin page (views/admin/errors.html). Without JavaScript everything is plain links
// and forms (tabs, filters, chips; the clear forms post and come back, crate::nojs). Here:
// - the tabs, the filter form and the chips ([data-errs-nav]) load the page in place (history
//   entry, back/forward work) and swap its live parts and the filter form;
// - the clear forms are sent with fetch;
// - the live parts ([data-errs-live]) refresh every 30 s, keeping the filter form as it is typed.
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

  // Swaps the live parts (and with `withForm` the filter form) for the server's fresh ones
  function refresh(withForm) {
    if (busy && !withForm) return Promise.resolve();
    busy = true;
    return fetch(location.pathname + location.search, { credentials: 'same-origin', cache: 'no-store' })
      .then(function (r) { if (!r.ok) throw new Error(r.status); return r.text(); })
      .then(function (html) {
        var doc = new DOMParser().parseFromString(html, 'text/html');
        root.querySelectorAll('[data-errs-live]').forEach(function (el) {
          var fresh = doc.querySelector('[data-errs-live="' + el.getAttribute('data-errs-live') + '"]');
          if (!fresh) return;
          // keep opened "Latest message" boxes open
          var open = Array.prototype.map.call(el.querySelectorAll('details[open]'), function (d) { return (d.closest('.adm-err') || {}).id; });
          var node = document.importNode(fresh, true);
          open.forEach(function (id) { var d = id && node.querySelector('#' + id + ' details'); if (d) d.open = true; });
          el.replaceWith(node);
        });
        if (withForm) {
          var form = document.getElementById('errs-filters');
          var freshForm = doc.getElementById('errs-filters');
          if (form && freshForm) form.replaceWith(document.importNode(freshForm, true));
        }
      })
      .catch(function () { /* server restarting: next time */ })
      .then(function () { busy = false; });
  }

  // Another tab, filter or chip: in place, with a history entry
  function go(url) {
    history.pushState({ errs: 1 }, '', url);
    refresh(true);
  }
  // This runs again on every visit (pages change without reloading): what hangs on window goes once
  // the page it belongs to is gone
  function left() {
    if (root.isConnected) return false;
    window.removeEventListener('popstate', onPop);
    clearInterval(timer);
    return true;
  }
  function onPop() { if (!left()) refresh(true); }
  window.addEventListener('popstate', onPop);

  root.addEventListener('click', function (e) {
    var a = e.target.closest('a[data-errs-nav]');
    if (!a || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    e.preventDefault();
    go(a.getAttribute('href'));
  });

  root.addEventListener('submit', function (e) {
    var filters = e.target.closest('form#errs-filters');
    if (filters) {
      e.preventDefault();
      var params = new URLSearchParams();
      new FormData(filters).forEach(function (v, k) { if (String(v).trim()) params.append(k, v); });
      var qs = params.toString();
      go(filters.getAttribute('action') + (qs ? '?' + qs : ''));
      return;
    }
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
        if (data.success) return refresh(true);
      })
      .catch(function () { flash('Network error', 'error'); })
      .then(function () { if (button && button.isConnected) button.disabled = false; });
  });

  var timer = setInterval(function () { if (!left() && !document.hidden) refresh(false); }, 30000);
})();
