// The converter of /encoding (views/encoding.html). Without JavaScript its form loads
// the page again with the answer. Here: the answer follows what is typed (#enc-answer of the freshly
// fetched page is put in place), and a picked video fills in length, picture size, file size and its name.
// The file is only opened by the browser; neither it nor its name is sent.
(function () {
  'use strict';
  var form = document.getElementById('enc-fit');
  if (!form) return;
  var file = form.querySelector('[data-enc-file]');
  var note = form.querySelector('[data-enc-note]');
  var timer = 0;
  var running = null;
  var name = '';

  function field(n) { return form.elements.namedItem(n); }

  // Only a name that is safe inside double quotes in every shell; else the user puts it in
  function safeName(n) { return /^[\p{L}\p{N}_][\p{L}\p{N} ._()\[\]-]*$/u.test(n) ? n : ''; }

  function putName(root) {
    if (!name) return;
    root.querySelectorAll('.pv-code').forEach(function (pre) {
      // (a function, so that nothing in the name counts as a replacement pattern)
      pre.textContent = pre.textContent
        .replace(/"output\.mp4"/g, function () { return name === 'output.mp4' ? '"output-small.mp4"' : '"output.mp4"'; })
        .replace(/"input\.mp4"/g, function () { return '"' + name + '"'; });
    });
  }

  function update() {
    clearTimeout(timer);
    if (running) running.abort();
    var mine = running = new AbortController();
    var query = new URLSearchParams();
    new FormData(form).forEach(function (v, k) { if (typeof v === 'string') query.append(k, v); });
    fetch(form.getAttribute('action').split('#')[0] + '?' + query, { credentials: 'same-origin', signal: mine.signal })
      .then(function (r) { if (!r.ok) throw new Error(r.status); return r.text(); })
      .then(function (html) {
        var fresh = new DOMParser().parseFromString(html, 'text/html').getElementById('enc-answer');
        var old = document.getElementById('enc-answer');
        if (mine.signal.aborted || !fresh || !old) return;
        fresh = document.importNode(fresh, true);
        putName(fresh);
        old.replaceWith(fresh);
      })
      .catch(function (err) { if (err.name !== 'AbortError') note.textContent = 'Could not work out the command. Try again.'; });
  }

  function clock(s) {
    s = Math.ceil(s);
    var two = function (n) { return String(n).padStart(2, '0'); };
    var h = Math.floor(s / 3600);
    return (h ? h + ':' + two(Math.floor(s / 60) % 60) : Math.floor(s / 60)) + ':' + two(s % 60);
  }

  function read(f) {
    var video = document.createElement('video');
    var url = URL.createObjectURL(f);
    name = safeName(f.name);
    note.textContent = name ? '' : 'Put the name of your file in place of input.mp4.';
    field('w').value = field('h').value = '';
    // (WebM's codecs need fewer bits than H.264: its size is no measure)
    field('have').value = /\.webm$/i.test(f.name) ? '' : f.size;
    function done() { URL.revokeObjectURL(url); video.removeAttribute('src'); update(); }
    video.preload = 'metadata';
    video.onloadedmetadata = function () {
      if (file.files[0] !== f) return URL.revokeObjectURL(url);
      if (isFinite(video.duration) && video.duration > 0) field('len').value = clock(video.duration);
      else note.textContent = 'Your browser can\'t tell how long this video is: type its length.';
      field('w').value = video.videoWidth || '';
      field('h').value = video.videoHeight || '';
      done();
    };
    video.onerror = function () {
      if (file.files[0] !== f) return URL.revokeObjectURL(url);
      field('len').value = '';
      note.textContent = 'Your browser can\'t open this video: type its length.';
      done();
    };
    video.src = url;
  }

  form.addEventListener('submit', function (e) { e.preventDefault(); update(); });
  form.addEventListener('input', function (e) {
    if (e.target === file) return;
    note.textContent = '';
    clearTimeout(timer);
    timer = setTimeout(update, 300);
  });
  file.addEventListener('change', function () { if (file.files[0]) read(file.files[0]); });
})();
