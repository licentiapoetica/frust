// Renders the admin-edited Markdown of /terms, /rules and /about (page-markdown.js, loaded before
// this) over the server's rendering of it (server/src/page_markdown.rs), which is there without JavaScript. The page name comes from the script tag's data-page (ids: <page>-raw-data,
// <page>-dynamic-content); data-heading-shift: see page-markdown.js.
(function() {
  var script = document.currentScript;
  var page = script.dataset.page;
  var shift = script.dataset.headingShift;
  var raw = document.getElementById(page + '-raw-data');
  var el  = document.getElementById(page + '-dynamic-content');
  function render() {
    if (!raw || !el) return;
    var bytes = Uint8Array.from(atob(raw.textContent.trim()), function(c) { return c.charCodeAt(0); });
    var html = window.f0ckPageMarkdown(new TextDecoder('utf-8').decode(bytes), { headingShift: shift, page: page });
    if (html === null) return;
    el.innerHTML = html;
    el.classList.add('is-rendered');
  }
  if (typeof marked !== 'undefined') {
    render();
  } else {
    document.addEventListener('DOMContentLoaded', render);
  }
})();
