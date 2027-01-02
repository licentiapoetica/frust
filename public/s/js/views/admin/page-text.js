// The Markdown editor of /about, /rules and /terms (views/admin/page-text.html): formatting buttons
// and keys, a live preview drawn by the pages' own renderer (page-markdown.js), saving in place.
// Changes that aren't saved are kept in this browser (localStorage) and are there again on the next
// visit. Every edit goes through the browser's own editing, so undo (Ctrl+Z) covers the buttons too.
(function () {
  'use strict';
  var root = document.getElementById('adm-page-text');
  if (!root) return;
  var page = root.dataset.page;
  function part(name) { return root.querySelector('[data-pt-' + name + ']'); }
  var form = part('form');
  var ta = part('text');
  var panes = part('panes');
  var preview = part('preview');
  var content = part('content');
  var count = part('count');
  var status = part('status');
  var draftBar = part('draft');
  var sizeField = part('size-own');
  var picBar = part('pic');
  var picField = part('pic-own');
  var saveBtn = form.querySelector('button[type="submit"]');
  var DRAFT = 'f0ck_page_text_draft_' + page;
  var MODE = 'f0ck_page_text_mode';
  // (defaultValue: the server's text, also when the browser filled in an older one)
  var saved = ta.defaultValue;
  var asGuest = false;
  var timer = null;
  var saving = false;

  function store(key, value) {
    try {
      if (value === null) localStorage.removeItem(key); else localStorage.setItem(key, value);
    } catch (e) { /* storage off or full */ }
  }
  function stored(key) {
    try { return localStorage.getItem(key); } catch (e) { return null; }
  }

  // ── Status, preview ──
  function say(text, kind) {
    status.textContent = text;
    status.className = 'adm-pt-status' + (kind ? ' is-' + kind : '');
  }
  function draw() {
    timer = null;
    if (panes.dataset.mode === 'write') return;
    var html = ta.value.trim() ? window.f0ckPageMarkdown(ta.value, { page: page, vars: asGuest ? Object.assign({}, window.f0ckPageVars, { user: '', display_name: '' }) : null }) : '';
    if (html) {
      content.innerHTML = html;
      // links open beside the editor
      content.querySelectorAll('a[href]').forEach(function (a) { a.target = '_blank'; a.rel = 'noopener'; });
    } else {
      content.textContent = '';
      var p = document.createElement('p');
      p.className = 'adm-pt-empty';
      p.textContent = html === null ? 'The preview could not be loaded.' : 'Nothing to preview yet.';
      content.appendChild(p);
    }
    follow(ta, preview);
  }
  function changed() {
    var text = ta.value;
    var words = (text.match(/\S+/g) || []).length;
    count.textContent = words + (words === 1 ? ' word, ' : ' words, ') + text.length + ' characters';
    if (text === saved) {
      store(DRAFT, null);
      draftBar.hidden = true;
      say('');
    } else {
      store(DRAFT, JSON.stringify({ text: text, base: saved, at: Date.now() }));
      say('Unsaved changes', 'dirty');
    }
    if (!timer) timer = setTimeout(draw, 80);
  }

  // ── Both sides scroll together: the one being used leads ──
  var leader = ta;
  function follow(from, to) {
    if (leader !== from || panes.dataset.mode !== 'split') return;
    var room = from.scrollHeight - from.clientHeight;
    to.scrollTop = room > 0 ? from.scrollTop / room * (to.scrollHeight - to.clientHeight) : 0;
  }
  [[ta, preview], [preview, ta]].forEach(function (pair) {
    ['pointerenter', 'pointerdown', 'focusin', 'wheel', 'touchstart', 'keydown'].forEach(function (t) {
      pair[0].addEventListener(t, function () { leader = pair[0]; }, { passive: true });
    });
    pair[0].addEventListener('scroll', function () { follow(pair[0], pair[1]); }, { passive: true });
  });

  function setMode(mode) {
    panes.dataset.mode = mode;
    root.querySelectorAll('[data-pt-mode]').forEach(function (b) { b.setAttribute('aria-pressed', String(b.dataset.ptMode === mode)); });
    root.querySelectorAll('[data-pt-tools] button').forEach(function (b) { b.disabled = mode === 'preview'; });
    leader = ta;
    draw();
  }

  // ── Editing ──
  // Puts `text` in place of start..end and selects from..to (positions in the new text)
  function replace(start, end, text, from, to) {
    ta.focus();
    ta.setSelectionRange(start, end);
    if (ta.value.slice(start, end) !== text) {
      var done = false;
      try { done = document.execCommand(text ? 'insertText' : 'delete', false, text); } catch (e) { /* below */ }
      if (!done) {
        ta.setRangeText(text, start, end, 'end');
        changed();
      }
    }
    ta.setSelectionRange(from, to);
    showPic();
  }

  // Marks around the selection, or gone if they are there. Several lines: around each one's text.
  function has(text, before, after, mark) {
    if (mark[0] !== '*') return before.endsWith(mark) && after.startsWith(mark);
    // * and ** share their sign: *** is both
    var n = Math.min(/\**$/.exec(before)[0].length, /^\**/.exec(after)[0].length);
    return mark === '**' ? n >= 2 : n % 2 === 1;
  }
  function wrap(mark) {
    var s = ta.selectionStart, e = ta.selectionEnd, v = ta.value, n = mark.length;
    while (s < e && /\s/.test(v[s])) s++;
    while (e > s && /\s/.test(v[e - 1])) e--;
    var text = v.slice(s, e);
    if (text.indexOf('\n') < 0) {
      if (has(text, v.slice(0, s), v.slice(e), mark)) {
        replace(s - n, e + n, text, s - n, e - n);
        return;
      }
      // the marks are part of the selection
      var inner = text.slice(n, -n);
      if (text.length > 2 * n && text.startsWith(mark) && text.endsWith(mark) &&
          has(inner, /^\**/.exec(text)[0] || mark, /\**$/.exec(text)[0] || mark, mark)) {
        replace(s, e, inner, s, e - 2 * n);
        return;
      }
      replace(s, e, mark + text + mark, s + n, e + n);
      return;
    }
    var parts = eachLine(text);
    var on = parts.every(function (m) { return !m[2] || (m[2].length > 2 * n && m[2].startsWith(mark) && m[2].endsWith(mark)); });
    putParts(s, e, parts, function (t) { return on ? t.slice(n, -n) : mark + t + mark; });
  }
  // Several lines, each as [all, list/quote/heading sign, text, spaces]
  function eachLine(text) {
    return text.split('\n').map(function (l) { return /^(\s*(?:(?:(?:[-*+]|\d+[.)]|#{1,6})\s+|>\s*))*)(.*?)(\s*)$/.exec(l); });
  }
  function putParts(s, e, parts, change) {
    var out = parts.map(function (m) { return m[2] ? m[1] + change(m[2]) + m[3] : m[0]; }).join('\n');
    replace(s, e, out, s, s + out.length);
  }

  // [color=…]text[/color] or [size=…]text[/size] around the selection; in the place of the one it
  // has, also with other marks between ([size=150]**text**[/size]). value '': none
  function tag(name, value) {
    var s = ta.selectionStart, e = ta.selectionEnd, v = ta.value;
    while (s < e && /\s/.test(v[s])) s++;
    while (e > s && /\s/.test(v[e - 1])) e--;
    var open = value ? '[' + name + '=' + value + ']' : '', close = value ? '[/' + name + ']' : '';
    var own = new RegExp('\\[' + name + '=[^\\]\\n]*\\]|\\[/' + name + '\\]', 'gi');
    function bare(t) { return t.replace(own, ''); }
    var text = v.slice(s, e);
    if (text.indexOf('\n') >= 0) {
      putParts(s, e, eachLine(text), function (t) { return open + bare(t) + close; });
      return;
    }
    var before = /(?:\[(?:color|size)=[^\]\n]*\]|[*~])*$/i.exec(v.slice(0, s))[0];
    var after = /^(?:\[\/(?:color|size)\]|[*~])*/i.exec(v.slice(e))[0];
    if (bare(before) === before || bare(after) === after) before = after = '';
    if (!value && !before && bare(text) === text) return;
    text = bare(text);
    var lead = bare(before) + open;
    var from = s - before.length;
    replace(from, e + after.length, lead + text + close + bare(after), from + lead.length, from + lead.length + text.length);
  }
  function ownSize() {
    var n = Math.round(Number(sizeField.value));
    if (!n) return;
    n = Math.min(400, Math.max(50, n));
    sizeField.value = n;
    tag('size', n === 100 ? '' : String(n));
  }
  // {{user:guest}}: with the text for visitors who aren't logged in selected, to type over
  function variable(name) {
    var s = ta.selectionStart, other = name === 'user' || name === 'display_name' ? 'guest' : '';
    var out = '{{' + name + (other ? ':' + other : '') + '}}';
    var at = s + (other ? name.length + 3 : out.length);
    replace(s, ta.selectionEnd, out, at, at + other.length);
  }
  // [members]...[/members] around the selection, or gone if it has them. Several lines: a section of
  // their own, the tags on lines above and below.
  function section(name) {
    var v = ta.value, s = ta.selectionStart, e = ta.selectionEnd;
    var open = '[' + name + ']', close = '[/' + name + ']';
    var before = [open + '\n', open].find(function (t) { return v.slice(0, s).endsWith(t); });
    var after = ['\n' + close, close].find(function (t) { return v.startsWith(t, e); });
    if (before && after) {
      replace(s - before.length, e + after.length, v.slice(s, e), s - before.length, e - before.length);
      return;
    }
    if (v.slice(s, e).indexOf('\n') >= 0) {
      var l = lines();
      s = l.start;
      e = l.end;
      open += '\n';
      close = '\n' + close;
    }
    replace(s, e, open + v.slice(s, e) + close, s + open.length, e + open.length);
  }
  // The rows of colours, sizes and placeholders under the buttons: one at a time
  function toggleRow(name) {
    ['colors', 'sizes', 'vars'].forEach(function (n) {
      var row = part(n);
      row.hidden = n !== name || !row.hidden;
      root.querySelector('[data-pt-cmd="' + n + '"]').setAttribute('aria-expanded', String(!row.hidden));
    });
  }

  // ── The picture at the cursor: its size and place, kept as its title (f0ckPagePicture) ──
  function pictures() {
    var re = /!\[((?:[^\[\]\\\n]|\\.)*)\]\(\s*(<[^>\n]*>|(?:[^\s()]|\([^\s()]*\))+)(?:\s+("[^"\n]*"|'[^'\n]*'))?\s*\)/g, out = [], m;
    while ((m = re.exec(ta.value))) {
      var title = m[3] ? m[3].slice(1, -1) : '';
      out.push({ start: m.index, end: re.lastIndex, head: '![' + m[1] + '](' + m[2], src: m[2].replace(/^<|>$/g, ''), look: window.f0ckPagePicture(title) || { place: '', size: '' } });
    }
    return out;
  }
  function picture() {
    return pictures().find(function (p) { return p.start <= ta.selectionStart && ta.selectionEnd <= p.end; });
  }
  function showPic() {
    var pic = picture();
    picBar.hidden = !pic;
    if (!pic) return;
    picBar.querySelectorAll('[data-pt-place]').forEach(function (b) { b.setAttribute('aria-pressed', String(b.dataset.ptPlace === pic.look.place)); });
    picBar.querySelectorAll('[data-pt-width]').forEach(function (b) { b.setAttribute('aria-pressed', String(b.dataset.ptWidth === pic.look.size)); });
    if (document.activeElement !== picField) picField.value = pic.look.size;
  }
  function setPic(key, value) {
    var pic = picture();
    if (!pic) return;
    pic.look[key] = value;
    var look = [pic.look.place, pic.look.size].filter(Boolean).join(' ');
    var out = pic.head + (look ? ' "' + look + '"' : '') + ')';
    replace(pic.start, pic.end, out, pic.start, pic.start + out.length);
  }
  function ownWidth() {
    var look = window.f0ckPagePicture(picField.value);
    if (look && look.size) setPic('size', look.size);
    else showPic();
  }
  // A click on a picture in the preview selects it in the text
  content.addEventListener('click', function (e) {
    var img = e.target.closest('img');
    if (!img || panes.dataset.mode === 'preview') return;
    var src = img.getAttribute('src');
    var nth = Array.from(content.querySelectorAll('img')).filter(function (i) { return i.getAttribute('src') === src; }).indexOf(img);
    var pic = pictures().filter(function (p) { return p.src === src; })[nth];
    if (!pic) return;
    e.preventDefault();
    ta.focus();
    ta.setSelectionRange(pic.start, pic.end);
    showPic();
  });
  ['input', 'keyup', 'click', 'select', 'focus'].forEach(function (name) { ta.addEventListener(name, showPic); });

  // The whole lines the selection touches
  function lines() {
    var v = ta.value, s = ta.selectionStart, e = ta.selectionEnd;
    if (e > s && v[e - 1] === '\n') e--;
    var start = v.lastIndexOf('\n', s - 1) + 1;
    var end = v.indexOf('\n', e);
    if (end < 0) end = v.length;
    return { start: start, end: end, list: v.slice(start, end).split('\n') };
  }
  function putLines(l, out) {
    var text = out.join('\n');
    var end = l.start + text.length;
    // one line: the cursor goes to its end; several: they stay selected
    replace(l.start, l.end, text, out.length > 1 ? l.start : end, end);
  }
  // `is`: a line that has the mark, `other`: what it takes the place of, `put(n)`: the mark
  function prefix(is, other, put) {
    var l = lines();
    var filled = l.list.filter(function (t) { return t.trim(); });
    var on = filled.length > 0 && filled.every(function (t) { return is.test(t); });
    var n = 0;
    putLines(l, l.list.map(function (t) {
      if (!t.trim() && l.list.length > 1) return t;
      if (on) return t.replace(is, '$1');
      var m = /^(\s*)([\s\S]*)$/.exec(t.replace(other, '$1'));
      return m[1] + put(++n) + m[2];
    }));
  }
  function heading(level) {
    var mark = '#'.repeat(level) + ' ';
    prefix(new RegExp('^(\\s*)#{' + level + '}\\s+'), /^(\s*)#{1,6}\s+/, function () { return mark; });
  }
  var ANY_LIST = /^(\s*)(?:[-*+]|\d+[.)])\s+/;

  // A block of its own, with an empty line before and after it; `from`/`to`: what is selected in it
  function block(text, from, to) {
    var v = ta.value, s = ta.selectionStart, e = ta.selectionEnd;
    var before = v.slice(0, s), after = v.slice(e);
    var lead = !before || /\n\n$/.test(before) ? '' : /\n$/.test(before) ? '\n' : '\n\n';
    var tail = /^\n\n/.test(after) ? '' : /^\n/.test(after) ? '\n' : '\n\n';
    var at = s + lead.length;
    replace(s, e, lead + text + tail, at + from, at + to);
  }
  function isUrl(t) { return /^(https?:\/\/|mailto:|\/)\S+$/i.test(t); }
  function link() {
    var s = ta.selectionStart, e = ta.selectionEnd, text = ta.value.slice(s, e);
    var url = isUrl(text) ? text : 'https://';
    var label = isUrl(text) ? '' : text;
    var out = '[' + label + '](' + url + ')';
    var at = s + 1;
    // next to fill in: the text, once it is there the address
    if (label) replace(s, e, out, at + label.length + 2, at + label.length + 2 + url.length);
    else replace(s, e, out, at, at);
  }
  var TABLE = '| Column | Column |\n| --- | --- |\n| Text | Text |\n| Text | Text |';

  var commands = {
    h1: function () { heading(1); },
    h2: function () { heading(2); },
    h3: function () { heading(3); },
    bold: function () { wrap('**'); },
    italic: function () { wrap('*'); },
    strike: function () { wrap('~~'); },
    code: function () { wrap('`'); },
    ul: function () { prefix(/^(\s*)[-*+]\s+/, ANY_LIST, function () { return '- '; }); },
    ol: function () { prefix(/^(\s*)\d+[.)]\s+/, ANY_LIST, function (n) { return n + '. '; }); },
    quote: function () { prefix(/^(\s*)>\s?/, /^(\s*)/, function () { return '>'; }); },
    link: link,
    colors: function () { toggleRow('colors'); },
    sizes: function () { toggleRow('sizes'); },
    ownsize: ownSize,
    vars: function () { toggleRow('vars'); },
    ownwidth: ownWidth,
    asguest: function () {
      asGuest = !asGuest;
      root.querySelector('[data-pt-cmd="asguest"]').setAttribute('aria-pressed', String(asGuest));
      draw();
    },
    image: openPick,
    closepick: function () { pick.close(); },
    table: function () { block(TABLE, 2, 8); },
    codeblock: function () {
      var text = ta.value.slice(ta.selectionStart, ta.selectionEnd).replace(/\n$/, '');
      block('```\n' + text + '\n```', 4, 4 + text.length);
    },
    hr: function () { block('---', 3, 3); },
    undo: function () { ta.focus(); document.execCommand('undo'); },
    redo: function () { ta.focus(); document.execCommand('redo'); },
    discard: function () { replace(0, ta.value.length, saved, 0, 0); },
    clear: async function () {
      if (!await window.f0ckAsk('Clear the ' + root.dataset.title + ' page? Visitors no longer see its text.', { yes: 'Clear' })) return;
      if (!root.isConnected) return;
      // (written first, so undo brings the text back)
      if (panes.dataset.mode === 'preview') setMode('write');
      replace(0, ta.value.length, '', 0, 0);
      save();
    },
  };

  // ── Pictures (/admin/files): uploaded or picked in the dialog, dropped or pasted into the text ──
  var pick = part('pick');
  var pickList = part('pick-list');
  var pickFile = part('pick-file');
  var pickProblem = part('pick-problem');
  function csrf() { return (window.f0ckSession && window.f0ckSession.csrf_token) || form.querySelector('input[name="csrf_token"]').value; }
  function insertPictures(urls) {
    var s = ta.selectionStart, e = ta.selectionEnd, text = ta.value.slice(s, e);
    // the selected text says what is on it
    var alt = /[\n\[\]]/.test(text) ? '' : text.trim();
    if (text && !alt) s = e;
    var out = urls.map(function (u) { return '![' + alt + '](' + u + ')'; }).join('\n');
    replace(s, e, out, s + out.length, s + out.length);
  }
  // Puts them on the server; the answer: their addresses
  async function upload(files) {
    var body = new FormData();
    files.forEach(function (f) { body.append('file', f, f.name || 'picture'); });
    var res = await fetch('/admin/files/upload', { method: 'POST', headers: { Accept: 'application/json', 'X-Requested-With': 'XMLHttpRequest', 'X-CSRF-Token': csrf() }, body: body });
    var data = await res.json().catch(function () { return {}; });
    if (!res.ok || !data.success) throw new Error(data.msg || 'The server answered ' + res.status);
    return data.files.map(function (f) { return f.url; });
  }
  async function takeFiles(files) {
    say('Uploading…');
    try {
      var urls = await upload(files);
      if (!root.isConnected) return;
      say(ta.value === saved ? '' : 'Unsaved changes', 'dirty');
      insertPictures(urls);
    } catch (err) {
      say('Not uploaded: ' + err.message, 'error');
    }
  }
  function problem(text) {
    pickProblem.textContent = text;
    pickProblem.hidden = !text;
  }
  async function openPick() {
    problem('');
    pickList.textContent = '';
    pick.showModal();
    try {
      var res = await fetch('/admin/files/list', { headers: { Accept: 'application/json' }, cache: 'no-store' });
      var data = await res.json();
      if (!data.success) throw new Error(data.msg || 'The server answered ' + res.status);
      data.files.forEach(function (f) {
        var b = document.createElement('button');
        var img = document.createElement('img');
        b.type = 'button';
        b.className = 'adm-pt-pick-item';
        b.title = f.name;
        b.dataset.url = f.url;
        img.src = f.url;
        img.alt = f.name;
        img.loading = 'lazy';
        b.appendChild(img);
        pickList.appendChild(b);
      });
    } catch (err) {
      problem('Could not load the files: ' + err.message);
    }
  }
  function picked(urls) {
    pick.close();
    insertPictures(urls);
  }
  pickFile.addEventListener('change', async function () {
    var files = Array.from(pickFile.files);
    if (!files.length) return;
    problem('');
    pick.classList.add('is-busy');
    try {
      picked(await upload(files));
    } catch (err) {
      problem('Not uploaded: ' + err.message);
    }
    pickFile.value = '';
    pick.classList.remove('is-busy');
  });
  pickList.addEventListener('click', function (e) {
    var b = e.target.closest('[data-url]');
    if (b) picked([b.dataset.url]);
  });
  part('pick-url').addEventListener('submit', function (e) {
    e.preventDefault();
    var input = e.target.querySelector('input');
    var url = input.value.trim().replace(/\s/g, '%20').replace(/\(/g, '%28').replace(/\)/g, '%29');
    input.value = '';
    if (url) picked([url]);
  });
  // The site's own keys (r, u, arrows, ...) and its paste upload stay out of the dialog
  ['keydown', 'paste'].forEach(function (t) { pick.addEventListener(t, function (e) { e.stopPropagation(); }); });
  // (elsewhere on the page a dropped file is an upload to the site)
  var over = 0;
  ['dragenter', 'dragover', 'dragleave', 'drop'].forEach(function (type) {
    panes.addEventListener(type, function (e) {
      if (Array.from((e.dataTransfer && e.dataTransfer.types) || []).indexOf('Files') < 0) return;
      e.preventDefault();
      e.stopPropagation();
      if (type === 'dragenter') over++;
      if (type === 'dragleave') over--;
      if (type === 'drop') over = 0;
      panes.classList.toggle('is-drop', over > 0);
      if (type === 'drop') takeFiles(Array.from(e.dataTransfer.files));
    });
  });

  // Enter in a list or quote: the next line is one too; on an empty point it ends the list
  function enter() {
    var s = ta.selectionStart, v = ta.value;
    if (s !== ta.selectionEnd) return false;
    var start = v.lastIndexOf('\n', s - 1) + 1;
    var m = /^(\s*)(?:([-*+])|(\d+)([.)])|(>))(\s*)(\[[ xX]\]\s+)?/.exec(v.slice(start, s));
    if (!m || !(m[5] || m[6])) return false;
    var end = v.indexOf('\n', s);
    if (end < 0) end = v.length;
    if (!v.slice(start + m[0].length, end).trim()) {
      replace(start, end, '', start, start);
      return true;
    }
    var next = '\n' + m[1] + (m[2] || m[5] || (Number(m[3]) + 1) + m[4]) + m[6] + (m[7] ? '[ ] ' : '');
    replace(s, s, next, s + next.length, s + next.length);
    return true;
  }
  // Tab moves list points (or several selected lines) in and out; elsewhere it leaves the field
  function indent(out) {
    var l = lines();
    if (l.list.length < 2 && !ANY_LIST.test(l.list[0])) return false;
    var s = ta.selectionStart;
    var moved = l.list.map(function (t) { return out ? t.replace(/^( {1,4}|\t)/, '') : t.trim() ? '    ' + t : t; });
    if (moved.length > 1) {
      putLines(l, moved);
    } else {
      var at = Math.max(l.start, s + moved[0].length - l.list[0].length);
      replace(l.start, l.end, moved[0], at, at);
    }
    return true;
  }

  // ── Saving ──
  async function save() {
    if (saving) return;
    saving = true;
    saveBtn.disabled = true;
    var text = ta.value;
    say('Saving…');
    try {
      var body = new URLSearchParams();
      body.set(ta.name, text);
      body.set('csrf_token', form.querySelector('input[name="csrf_token"]').value);
      var res = await fetch(form.getAttribute('action'), {
        method: 'POST',
        headers: {
          'X-Requested-With': 'XMLHttpRequest',
          'Content-Type': 'application/x-www-form-urlencoded',
          'X-CSRF-Token': csrf(),
        },
        body: body,
      });
      var data = await res.json().catch(function () { return {}; });
      if (!res.ok || !data.success) throw new Error(data.msg || 'The server answered ' + res.status);
      saved = text;
      // {{lastedited}} in the preview
      if (data.edited) window.f0ckPageVars.edited = Object.assign({}, window.f0ckPageVars.edited, { [page]: data.edited });
      draftBar.hidden = true;
      // (typed on while it was saving: that part is unsaved)
      changed();
      if (ta.value === saved) say('Saved', 'ok');
    } catch (err) {
      say('Not saved: ' + err.message, 'error');
    }
    saving = false;
    saveBtn.disabled = false;
  }

  // ── Events ──
  form.addEventListener('submit', function (e) { e.preventDefault(); save(); });
  // The field keeps the cursor when a button is clicked
  form.addEventListener('mousedown', function (e) { if (e.target.closest('button')) e.preventDefault(); });
  root.addEventListener('click', function (e) {
    var b = e.target.closest('[data-pt-cmd], [data-pt-mode], [data-pt-color], [data-pt-size], [data-pt-var], [data-pt-section], [data-pt-place], [data-pt-width]');
    if (!b) return;
    if (b.dataset.ptColor !== undefined) {
      tag('color', b.dataset.ptColor);
      return;
    }
    if (b.dataset.ptSize !== undefined) {
      tag('size', b.dataset.ptSize);
      return;
    }
    if (b.dataset.ptPlace !== undefined) {
      setPic('place', b.dataset.ptPlace);
      return;
    }
    if (b.dataset.ptWidth !== undefined) {
      setPic('size', b.dataset.ptWidth);
      return;
    }
    if (b.dataset.ptSection) {
      section(b.dataset.ptSection);
      return;
    }
    if (b.dataset.ptVar) {
      variable(b.dataset.ptVar);
      return;
    }
    if (b.dataset.ptMode) {
      setMode(b.dataset.ptMode);
      store(MODE, b.dataset.ptMode);
    } else {
      commands[b.dataset.ptCmd]();
    }
  });
  ta.addEventListener('input', changed);
  // (once it is chosen, not for every shade on the way there)
  part('color-own').addEventListener('change', function (e) { tag('color', e.target.value); });
  // (Enter in a field would save the page)
  [[sizeField, ownSize], [picField, ownWidth]].forEach(function (pair) {
    pair[0].addEventListener('keydown', function (e) {
      if (e.key !== 'Enter') return;
      e.preventDefault();
      pair[1]();
    });
  });
  root.addEventListener('keydown', function (e) {
    if ((e.ctrlKey || e.metaKey) && !e.altKey && !e.shiftKey) {
      var key = e.key.toLowerCase();
      if (key === 's') {
        e.preventDefault();
        e.stopPropagation();
        save();
        return;
      }
      var cmd = { b: 'bold', i: 'italic', k: 'link' }[key];
      if (!cmd || e.target !== ta) return;
      e.preventDefault();
      e.stopPropagation();
      commands[cmd]();
      return;
    }
    if (e.target !== ta || e.isComposing || e.ctrlKey || e.metaKey || e.altKey) return;
    if ((e.key === 'Enter' && !e.shiftKey && enter()) || (e.key === 'Tab' && indent(e.shiftKey))) e.preventDefault();
  });
  // Pasted pictures are uploaded; an address pasted onto selected text makes it a link
  ta.addEventListener('paste', function (e) {
    var files = Array.from((e.clipboardData && e.clipboardData.files) || []);
    if (files.length && !e.clipboardData.getData('text/plain')) {
      e.preventDefault();
      e.stopPropagation();
      takeFiles(files);
      return;
    }
    var url = (e.clipboardData ? e.clipboardData.getData('text/plain') : '').trim();
    var s = ta.selectionStart, end = ta.selectionEnd, text = ta.value.slice(s, end);
    if (!text.trim() || /[\n\]]/.test(text) || isUrl(text) || !/^https?:\/\/\S+$/i.test(url)) return;
    e.preventDefault();
    var out = '[' + text + '](' + url + ')';
    replace(s, end, out, s + out.length, s + out.length);
  });

  // ── Start ──
  ta.value = saved;
  var draft = null;
  try { draft = JSON.parse(stored(DRAFT)); } catch (e) { /* none */ }
  if (draft && typeof draft.text === 'string' && draft.text !== saved) {
    ta.value = draft.text;
    part('draft-text').textContent = 'Your unsaved changes from ' + new Date(draft.at).toLocaleString() + ' are back.' +
      (draft.base !== saved ? ' The page was changed by someone since: saving replaces that.' : '');
    draftBar.hidden = false;
  }
  var mode = stored(MODE);
  if (['write', 'split', 'preview'].indexOf(mode) < 0) mode = window.matchMedia('(max-width: 900px)').matches ? 'write' : 'split';
  setMode(mode);
  changed();
  // (marked.min.js is deferred: on a full page load it comes after this)
  if (typeof marked === 'undefined') document.addEventListener('DOMContentLoaded', draw, { once: true });
})();
