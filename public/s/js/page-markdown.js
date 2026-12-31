// The Markdown of the text pages (/about, /rules, /terms) as HTML: one renderer for the pages
// themselves (views/dynamic-page.js), the rules and terms before registering (tos-consent.js) and the
// preview of their editor (views/admin/page-text.js), so the preview shows what visitors get.
//   f0ckPageMarkdown(text, { headingShift: 3 })   # becomes <h4>, ## <h5>, ... (w0bm)
// null while marked.min.js isn't loaded.
window.f0ckPageMarkdown = function (text, opts) {
  'use strict';
  if (typeof marked === 'undefined') return null;
  var shift = (opts && +opts.headingShift) || 0;

  function escapeHtml(str) {
    return str.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;').replace(/'/g, '&#39;');
  }
  var renderer = new marked.Renderer();
  renderer.code = function (code, lang) {
    var escaped = escapeHtml(typeof code === 'object' ? (code.text || '') : code);
    var langAttr = (typeof code === 'object' ? code.lang : lang) || '';
    return '<pre><code' + (langAttr ? ' class="language-' + escapeHtml(langAttr) + '"' : '') + '>' + escaped + '</code></pre>';
  };
  renderer.codespan = function (code) {
    return '<code>' + escapeHtml(typeof code === 'object' ? (code.text || '') : code) + '</code>';
  };

  // Cleaned in a document of its own: nothing in it loads or runs before it is clean
  var body = new DOMParser().parseFromString(marked.parse(text, { gfm: true, breaks: true, renderer: renderer }), 'text/html').body;
  body.querySelectorAll('script,iframe,object,embed,form,button,select,textarea,meta,link,base,style,input:not([type="checkbox"][disabled])').forEach(function (el) { el.remove(); });
  body.querySelectorAll('*').forEach(function (node) {
    Array.from(node.attributes).forEach(function (attr) {
      // (browsers skip spaces and control characters inside "javascript:")
      var scripted = /^(xlink:)?(href|src|action)$/i.test(attr.name) && /^(javascript|vbscript):/i.test(attr.value.replace(/[\u0000-\u0020]/g, ''));
      if (scripted || /^on/i.test(attr.name) || /^data-(on|args?)$/i.test(attr.name)) node.removeAttribute(attr.name);
    });
  });
  if (shift) {
    body.querySelectorAll('h1,h2,h3,h4,h5,h6').forEach(function (h) {
      var n = document.createElement('h' + Math.min(6, +h.tagName.slice(1) + shift));
      Array.from(h.attributes).forEach(function (a) { n.setAttribute(a.name, a.value); });
      while (h.firstChild) n.appendChild(h.firstChild);
      h.replaceWith(n);
    });
  }
  return body.innerHTML;
};
