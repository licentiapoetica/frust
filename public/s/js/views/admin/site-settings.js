// Site settings (views/admin/site-settings.html). Without JavaScript each section is a plain form
// with a Save button (crate::nojs). Here:
// - a change is saved the moment it is made (switches, choices at once; numbers, texts and lists
//   when the field is left), the section's form sent with fetch; a value that doesn't fit is
//   named and its field marked;
// - the "changed from the default" marks, the section counts and what chan greys out follow (from the page as the
//   server has it now);
// - the Cloudflare gate page's preview shows what is typed, before it is saved, and a preset loads
//   in place (views/snippets/gate-editor.html);
// - the search box shows only the settings whose name, description or key match;
// - the button under the note about config.yaml's ignored lines removes them in place.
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
          if (!fresh) return;
          row.classList.toggle('adm-feature-changed', fresh.classList.contains('adm-feature-changed'));
          // greyed out or not (another frontend picked): the row's text says so, its field stays
          if (row.classList.contains('is-unused') !== fresh.classList.contains('is-unused')) {
            row.classList.toggle('is-unused');
            row.querySelector('.adm-row-text').innerHTML = fresh.querySelector('.adm-row-text').innerHTML;
          }
        });
        var nav = root.querySelector('[data-site-live="nav"]');
        var freshNav = doc.querySelector('[data-site-live="nav"]');
        if (nav && freshNav) nav.innerHTML = freshNav.innerHTML;
        var note = root.querySelector('[data-site-live="unused-note"]');
        var freshNote = doc.querySelector('[data-site-live="unused-note"]');
        if (note && freshNote) note.hidden = freshNote.hidden;
        var heads = root.querySelector('[data-site-live="koepfe"]');
        var freshHeads = doc.querySelector('[data-site-live="koepfe"]');
        if (heads && freshHeads && heads.innerHTML !== freshHeads.innerHTML) heads.innerHTML = freshHeads.innerHTML;
        syncTor(doc);
        syncPreset(doc);
      })
      .catch(function () { /* the marks catch up on the next load */ });
  }

  // Tor: what is going on now, and the .onion address when the server filled it in
  function syncTor(doc) {
    var box = root.querySelector('[data-site-live="tor"]');
    var fresh = doc.querySelector('[data-site-live="tor"]');
    if (!box || !fresh) return;
    if (box.innerHTML !== fresh.innerHTML) box.innerHTML = fresh.innerHTML;
    var field = document.getElementById('set-main-onion');
    var now = doc.getElementById('set-main-onion');
    if (field && now && field !== document.activeElement && field.value === field.defaultValue) {
      field.value = field.defaultValue = now.defaultValue;
    }
  }

  // A switch or choice shows what is saved: `saved` remembers the new state, otherwise (refused, or
  // the admin confirmation was cancelled) it goes back to the last saved one.
  function settle(field, sent, saved) {
    if (!field || (field.type === 'checkbox' ? field.checked : field.value) !== sent) return; // changed again meanwhile
    if (field.type === 'checkbox') {
      if (saved) field.defaultChecked = sent;
      else field.checked = field.defaultChecked;
    } else if (field.tagName === 'SELECT') {
      var was = Array.prototype.filter.call(field.options, function (o) { return o.defaultSelected; })[0] || field.options[0];
      if (!saved) field.value = was.value;
      else Array.prototype.forEach.call(field.options, function (o) { o.defaultSelected = o.value === sent; });
    }
  }

  function save(form, field) {
    var row = field && field.closest('.adm-site-row');
    var state = field && (field.type === 'checkbox' ? field.checked : field.value);
    var sent = new URLSearchParams(new FormData(form));
    fetch(form.getAttribute('action'), {
      method: 'POST',
      credentials: 'same-origin',
      headers: {
        'Accept': 'application/json',
        'X-Requested-With': 'XMLHttpRequest',
        'X-CSRF-Token': csrf(form),
        'Content-Type': 'application/x-www-form-urlencoded'
      },
      body: sent
    })
      .then(function (r) { return r.json().catch(function () { return { success: false, msg: 'Error ' + r.status }; }); })
      .then(function (data) {
        root.querySelectorAll('.adm-site-row-error').forEach(function (el) { el.classList.remove('adm-site-row-error'); });
        settle(field, state, data.success);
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
        if (data.msg !== 'Nothing changed.') {
          flash(data.msg || 'Saved', 'success');
          if (form.closest('#gate')) gateOwn = sent;
          if (form.closest('#tor')) {
            var onion = document.getElementById('set-main-onion');
            if (onion && sent.get('set:main.onion') === onion.value) onion.defaultValue = onion.value;
            // (the port opens and closes a moment later)
            setTimeout(function () { if (root.isConnected) refreshMarks(); }, 3000);
          }
        }
        return refreshMarks();
      })
      .catch(function () {
        settle(field, state, false);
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
        if (preview) {
          if (res.url) preview.src = res.url;
          preview.hidden = !res.url; // (a default can be "none")
        }
        // "Use the default" only while an image of our own is set
        var reset = document.getElementById(id + '-reset-btn');
        if (reset) reset.hidden = !file;
        return refreshMarks();
      })
      .catch(function () { flash('Network error: not saved', 'error'); });
  }

  // Köpfe: the picked pictures go up one after the other, a deleted one is asked about first; the
  // list then shows what the server has
  function sendKoepfe(form, body) {
    return fetch(form.getAttribute('action'), {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'Accept': 'application/json', 'X-Requested-With': 'XMLHttpRequest', 'X-CSRF-Token': csrf(form) },
      body: body
    })
      .then(function (r) { return r.json().catch(function () { return { success: false, msg: 'Error ' + r.status }; }); })
      .catch(function () { return { success: false, msg: 'Network error' }; });
  }

  function uploadKoepfe(input) {
    var form = document.getElementById('koepfe-up');
    var files = Array.prototype.slice.call(input.files);
    if (!form || !files.length) return;
    var done = 0;
    var problem = '';
    input.disabled = true;
    files.reduce(function (before, file) {
      return before.then(function () {
        var body = new FormData();
        body.append('file', file);
        return sendKoepfe(form, body).then(function (res) {
          if (res.success) done++;
          else if (!problem) problem = res.msg || 'Upload failed';
        });
      });
    }, Promise.resolve()).then(function () {
      input.disabled = false;
      input.value = '';
      var said = done === 1 ? 'Picture uploaded' : done + ' pictures uploaded';
      if (problem) flash(done ? said + '. ' + problem : problem, 'error');
      else flash(said, 'success');
      if (done) refreshMarks();
    });
  }

  root.addEventListener('submit', function (e) {
    if (e.target.id === 'koepfe-up') {
      e.preventDefault();
      return;
    }
    if (e.target.id !== 'koepfe-delete' || !e.submitter) return;
    e.preventDefault();
    var form = e.target;
    var body = new URLSearchParams({ filename: e.submitter.value });
    window.f0ckAsk('Delete this picture?', { yes: 'Delete' }).then(function (yes) {
      if (!yes) return;
      sendKoepfe(form, body).then(function (res) {
        flash(res.msg || (res.success ? 'Picture deleted' : 'Deleting failed'), res.success ? 'success' : 'error');
        if (res.success) refreshMarks();
      });
    });
  });

  // the image forms sit outside the sections (their fields are tied to them with form="")
  root.addEventListener('submit', function (e) {
    var form = e.target.closest('form[data-site-image-form]');
    if (!form) return;
    e.preventDefault();
    sendImage(form, form.dataset.siteImageForm);
  });

  root.addEventListener('change', function (e) {
    if (e.target.matches('input[type="file"][data-koepfe-file]')) {
      uploadKoepfe(e.target);
      return;
    }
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

  // config.yaml's lines that no longer do anything: removed, then the note as the server has it
  // now (gone, or the keys that are left, e.g. ones an environment variable sets)
  root.addEventListener('submit', function (e) {
    var form = e.target.closest('form.adm-config-cleanup');
    if (!form) return;
    e.preventDefault();
    var btn = form.querySelector('button[type="submit"]');
    var msg = form.querySelector('.adm-config-cleanup-msg');
    var say = function (text) {
      if (btn) btn.disabled = false;
      if (msg) { msg.textContent = text; msg.classList.add('is-error'); }
    };
    if (btn) btn.disabled = true;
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
        // a refusal stays next to the button: it names the lines to delete by hand
        if (!data.success) return say(data.msg || 'Not removed');
        flash(data.msg || 'Removed', 'success');
        return fetch(location.pathname, { credentials: 'same-origin', cache: 'no-store' })
          .then(function (r) { if (!r.ok) throw new Error(r.status); return r.text(); })
          .then(function (html) {
            var box = document.getElementById('adm-config-ignored');
            var fresh = new DOMParser().parseFromString(html, 'text/html').getElementById('adm-config-ignored');
            if (!box) return;
            if (fresh) box.replaceWith(document.importNode(fresh, true));
            else box.remove();
          })
          .catch(function () {
            var box = document.getElementById('adm-config-ignored');
            if (box) box.remove();
          });
      })
      .catch(function () { say('Network error: nothing removed'); });
  });

  // ── the Cloudflare gate page's editor ──
  // The YouTube account's cookies: saved or removed in place, never shown
  root.addEventListener('submit', function (e) {
    var form = e.target.closest('form.adm-youtube-form');
    if (!form) return;
    e.preventDefault();
    var data = new URLSearchParams(new FormData(form));
    if (e.submitter && e.submitter.name) data.set(e.submitter.name, e.submitter.value);
    fetch(form.getAttribute('action'), {
      method: 'POST',
      credentials: 'same-origin',
      headers: {
        'Accept': 'application/json',
        'X-Requested-With': 'XMLHttpRequest',
        'X-CSRF-Token': csrf(form),
        'Content-Type': 'application/x-www-form-urlencoded'
      },
      body: data
    })
      .then(function (r) { return r.json().catch(function () { return { success: false, msg: 'Error ' + r.status }; }); })
      .then(function (res) {
        flash(res.msg || (res.success ? 'Saved' : 'Saving failed'), res.success ? 'success' : 'error');
        if (!res.success) return form.elements.cookies.focus();
        return fetch(location.pathname, { credentials: 'same-origin', cache: 'no-store' })
          .then(function (r) { return r.text(); })
          .then(function (html) {
            var fresh = new DOMParser().parseFromString(html, 'text/html').querySelector('form.adm-youtube-form');
            if (fresh) form.innerHTML = fresh.innerHTML;
          });
      })
      .catch(function () { flash('Network error: not saved', 'error'); });
  });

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

  // What was last written by hand, so "Your own" can be picked again after trying a preset
  var gateOwn = null;
  var gateLoads = 0;

  // The preset box as the server has it now: the loaded preset, or "Your own" after a change by
  // hand. Changed in place, so it keeps the focus.
  function syncPreset(doc) {
    var cur = document.getElementById('adm-gate-preset');
    var fresh = doc.getElementById('adm-gate-preset');
    if (!cur || !fresh || gateLoads) return;
    cur.innerHTML = fresh.innerHTML;
    if (gateOwn && !cur.querySelector('option[value=""]')) cur.add(new Option('Your own', ''), 0);
    cur.dataset.current = fresh.dataset.current;
    cur.value = fresh.dataset.current;
  }

  // A preset (or "Your own" again), loaded when it is picked: saved by the server, then the fields
  // as it has them now. One after the other; of several picked quickly, only the last one counts.
  var gateQueue = Promise.resolve();
  function loadPreset(presets) {
    var select = presets.querySelector('select');
    var own = !select.value;
    if (own && !gateOwn) return;
    var url = own ? gateForm().getAttribute('action') : presets.getAttribute('action');
    var body = own ? gateOwn : new URLSearchParams(new FormData(presets));
    gateLoads++;
    gateQueue = gateQueue.then(function () {
      if (gateLoads > 1) { gateLoads--; return; }
      return fetch(url, {
        method: 'POST',
        credentials: 'same-origin',
        headers: { 'Accept': 'application/json', 'X-Requested-With': 'XMLHttpRequest', 'X-CSRF-Token': csrf(presets), 'Content-Type': 'application/x-www-form-urlencoded' },
        body: body
      })
        .then(function (r) { return r.json().catch(function () { return { success: false, msg: 'Error ' + r.status }; }); })
        .then(function (data) {
          if (!data.success) throw new Error(data.msg || 'Loading failed');
          return fetch(location.pathname, { credentials: 'same-origin', cache: 'no-store' });
        })
        .then(function (r) { if (!r.ok) throw new Error('Error ' + r.status); return r.text(); })
        .then(function (html) {
          gateLoads--;
          var fresh = new DOMParser().parseFromString(html, 'text/html').querySelector('#gate form.adm-site-form');
          var form = gateForm();
          if (!fresh || !form) return;
          form.replaceWith(document.importNode(fresh, true));
          gatePreview();
          return refreshMarks();
        })
        .catch(function (e) {
          gateLoads--;
          if (!gateLoads) select.value = select.dataset.current;
          flash(e instanceof TypeError ? 'Network error' : e.message, 'error');
        });
    });
  }
  (function () {
    var select = document.getElementById('adm-gate-preset');
    if (select && !select.dataset.current && gateForm()) gateOwn = new URLSearchParams(new FormData(gateForm()));
  })();
  root.addEventListener('change', function (e) {
    if (e.target.id === 'adm-gate-preset') loadPreset(e.target.form);
  });
  root.addEventListener('submit', function (e) {
    if (e.target.id !== 'adm-gate-presets') return;
    e.preventDefault();
    loadPreset(e.target);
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
