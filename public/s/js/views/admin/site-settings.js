// Site settings (views/admin/site-settings.html). Without JavaScript each section is a plain form
// with a Save button (crate::nojs). Here:
// - a change is saved the moment it is made (switches, choices at once; numbers, texts and lists
//   when the field is left), the section's form sent with fetch; a value that doesn't fit is
//   named and its field marked;
// - the "changed from the default" marks and the section counts follow (from the page as the
//   server has it now);
// - the Cloudflare gate page's preview shows what is typed, before it is saved, and a preset loads
//   in place (views/snippets/gate-editor.html);
// - the search box shows only the settings whose name, description or key match.
(function () {
  'use strict';
  var root = document.getElementById('adm-site');
  if (!root) return;

  function flash(msg, type) {
    if (typeof window.flashMessage === 'function') window.flashMessage(msg, 3000, type || 'info');
  }

  function csrf(form) {
    return (typeof window.getCsrfToken === 'function' && window.getCsrfToken()) ||
      (form.querySelector('input[name="csrf_token"]') || {}).value || '';
  }

  // The marks and counts as the server has them now (the fields stay as they are)
  function refreshMarks() {
    return fetch(location.pathname, { credentials: 'same-origin', cache: 'no-store' })
      .then(function (r) { if (!r.ok) throw new Error(r.status); return r.text(); })
      .then(function (html) {
        var doc = new DOMParser().parseFromString(html, 'text/html');
        root.querySelectorAll('.adm-site-row[data-key]').forEach(function (row) {
          var fresh = doc.querySelector('.adm-site-row[data-key="' + row.dataset.key + '"]');
          if (fresh) row.classList.toggle('adm-feature-changed', fresh.classList.contains('adm-feature-changed'));
        });
        var nav = root.querySelector('[data-site-live="nav"]');
        var freshNav = doc.querySelector('[data-site-live="nav"]');
        if (nav && freshNav) nav.innerHTML = freshNav.innerHTML;
      })
      .catch(function () { /* the marks catch up on the next load */ });
  }

  function save(form, field) {
    var row = field && field.closest('.adm-site-row');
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
        root.querySelectorAll('.adm-site-row-error').forEach(function (el) { el.classList.remove('adm-site-row-error'); });
        if (!data.success) {
          flash(data.msg || 'Saving failed', 'error');
          var bad = data.field && root.querySelector('.adm-site-row[data-key="' + data.field + '"]');
          if (bad) {
            bad.classList.add('adm-site-row-error');
            var input = bad.querySelector('input:not([type="hidden"]), select, textarea');
            if (input) input.focus();
          }
          return;
        }
        if (data.msg !== 'Nothing changed.') flash(data.msg || 'Saved', 'success');
        return refreshMarks();
      })
      .catch(function () {
        flash('Network error: not saved', 'error');
        if (row) row.classList.add('adm-site-row-error');
      });
  }

  // An image setting: upload the picked file (or go back to the default) with its own form, and
  // show the new image
  function sendImage(form, id) {
    var data = new FormData(form);
    var file = form.id.slice(-3) === '-up' ? document.getElementById(id) : null;
    if (file) {
      if (!file.files.length) return;
      data.set('file', file.files[0]);
    }
    fetch(form.getAttribute('action'), {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'Accept': 'application/json', 'X-Requested-With': 'XMLHttpRequest', 'X-CSRF-Token': csrf(form) },
      body: file ? data : new URLSearchParams(data)
    })
      .then(function (r) { return r.json().catch(function () { return { success: false, msg: 'Error ' + r.status }; }); })
      .then(function (res) {
        if (file) file.value = '';
        flash(res.msg || (res.success ? 'Saved' : 'Failed'), res.success ? 'success' : 'error');
        if (!res.success) return;
        var preview = document.getElementById(id + '-preview');
        if (preview && res.url) {
          preview.src = res.url;
          preview.hidden = false;
        }
        // "Use the default" only while an image of our own is set
        var reset = document.getElementById(id + '-reset-btn');
        if (reset) reset.hidden = !file;
        return refreshMarks();
      })
      .catch(function () { flash('Network error: not saved', 'error'); });
  }

  // the image forms sit outside the sections (their fields are tied to them with form="")
  root.addEventListener('submit', function (e) {
    var form = e.target.closest('form.adm-site-image-form');
    if (!form) return;
    e.preventDefault();
    sendImage(form, form.dataset.siteImageForm);
  });

  root.addEventListener('change', function (e) {
    if (e.target.matches('input[type="file"][data-site-image]')) {
      var up = document.getElementById(e.target.dataset.siteImage + '-up');
      if (up) sendImage(up, e.target.dataset.siteImage);
      return;
    }
    var form = e.target.closest('form.adm-site-form');
    if (!form || e.target.type === 'hidden') return;
    // a number that the browser itself finds out of range: say so, don't send it
    if (e.target.validity && !e.target.validity.valid) {
      e.target.reportValidity();
      return;
    }
    save(form, e.target);
  });
  // Enter in a field saves like leaving it (no page load)
  root.addEventListener('submit', function (e) {
    var form = e.target.closest('form.adm-site-form');
    if (e.submitter && e.submitter.form && e.submitter.form !== form) return;
    if (!form) return;
    e.preventDefault();
    save(form, document.activeElement);
  });

  // ── the Cloudflare gate page's editor ──
  function gateForm() { return root.querySelector('#gate form.adm-site-form'); }

  function gateNote(msg) {
    var note = document.getElementById('adm-gate-note');
    if (note) note.textContent = msg || '';
  }

  // The preview's page part for the fields as they are now. Only that part is swapped (no reload of
  // the frame, so nothing flickers); the frame has the page's CSS from its first load.
  var gateSeq = 0;
  function gatePreview() {
    var form = gateForm();
    var frame = document.getElementById('adm-gate-preview');
    if (!form || !frame) return;
    var mine = ++gateSeq;
    fetch('/api/v2/admin/settings/gate-preview', {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'X-Requested-With': 'XMLHttpRequest', 'X-CSRF-Token': csrf(form), 'Content-Type': 'application/x-www-form-urlencoded' },
      body: new URLSearchParams(new FormData(form))
    })
      .then(function (r) {
        if (!r.ok) throw new Error(r.status);
        return (r.headers.get('content-type') || '').indexOf('text/html') === 0 ? r.text() : r.json();
      })
      .then(function (page) {
        if (mine !== gateSeq) return;
        if (typeof page !== 'string') { gateNote(page.msg); return; }
        gateNote('');
        var doc = frame.contentDocument;
        var cur = doc && doc.getElementById('cf-wrapper');
        var next = new DOMParser().parseFromString(page, 'text/html').getElementById('cf-wrapper');
        if (!cur || !next) return;
        next = doc.importNode(next, true);
        // the page's script shows "Your IP" on load
        var ip = next.querySelector('#cf-footer-item-ip');
        if (ip) ip.classList.remove('hidden');
        cur.replaceWith(next);
      })
      .catch(function () { if (mine === gateSeq) gateNote('The preview could not be loaded.'); });
  }
  var gateTimer = null;
  root.addEventListener('input', function (e) {
    if (!gateForm() || !gateForm().contains(e.target)) return;
    clearTimeout(gateTimer);
    gateTimer = setTimeout(gatePreview, 250);
  });

  // A preset: saved by the server, then the fields as the server has them now
  root.addEventListener('submit', function (e) {
    var presets = e.target.closest('#adm-gate-presets');
    if (!presets) return;
    e.preventDefault();
    if (root.querySelector('#gate .adm-feature-changed') &&
      !confirm('Load this preset? It replaces what the gate page says now.')) return;
    fetch(presets.getAttribute('action'), {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'Accept': 'application/json', 'X-Requested-With': 'XMLHttpRequest', 'X-CSRF-Token': csrf(presets), 'Content-Type': 'application/x-www-form-urlencoded' },
      body: new URLSearchParams(new FormData(presets))
    })
      .then(function (r) { return r.json().catch(function () { return { success: false, msg: 'Error ' + r.status }; }); })
      .then(function (data) {
        if (!data.success) { flash(data.msg || 'Loading failed', 'error'); return; }
        return fetch(location.pathname, { credentials: 'same-origin', cache: 'no-store' })
          .then(function (r) { if (!r.ok) throw new Error(r.status); return r.text(); })
          .then(function (html) {
            var fresh = new DOMParser().parseFromString(html, 'text/html').querySelector('#gate form.adm-site-form');
            var form = gateForm();
            if (!fresh || !form) return;
            form.replaceWith(document.importNode(fresh, true));
            gatePreview();
            flash('Preset loaded', 'success');
            return refreshMarks();
          });
      })
      .catch(function () { flash('Network error', 'error'); });
  });

  // Find a setting: only matching rows (and their section and group headings) stay
  var search = document.getElementById('adm-site-search');
  var none = document.getElementById('adm-site-none');
  if (search) {
    search.addEventListener('input', function () {
      var q = search.value.trim().toLowerCase();
      var any = false;
      root.querySelectorAll('.adm-site-section').forEach(function (sec) {
        var shown = 0;
        sec.querySelectorAll('.adm-site-row').forEach(function (row) {
          var hit = !q || row.dataset.search.indexOf(q) !== -1;
          row.hidden = !hit;
          if (hit) shown++;
        });
        sec.querySelectorAll('.adm-site-group').forEach(function (h) {
          var group = h.textContent.trim();
          var rows = sec.querySelectorAll('.adm-site-row[data-group="' + CSS.escape(group) + '"]');
          h.hidden = !Array.prototype.some.call(rows, function (r) { return !r.hidden; });
        });
        sec.hidden = shown === 0;
        if (shown) any = true;
      });
      if (none) none.hidden = any;
    });
  }
})();
