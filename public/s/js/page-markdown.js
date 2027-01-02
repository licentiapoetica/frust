// The Markdown of the text pages (/about, /rules, /terms) as HTML: one renderer for the pages
// themselves (views/dynamic-page.js), the rules and terms before registering (tos-consent.js) and the
// preview of their editor (views/admin/page-text.js), so the preview shows what visitors get.
//   f0ckPageMarkdown(text, { headingShift: 3 })   # becomes <h4>, ## <h5>, ... (w0bm)
//   f0ckPageMarkdown(text, { page: 'rules' })     which page it is, for {{lastedited}}
//   f0ckPageMarkdown(text, { vars: {...} })       other values for the placeholders ({{user}}, ...)
// The placeholders' values for this visitor come with the script tag (data-vars, server/src/page_vars.rs).
// Without JavaScript the server renders the pages: server/src/page_markdown.rs, change both.
// null while marked.min.js isn't loaded.
window.f0ckPageVars = JSON.parse((document.currentScript && document.currentScript.dataset.vars) || 'null') || window.f0ckPageVars || {};
// A picture's size and place, written as its title: ![cat](/cat.png "right 100"), "center", "50%".
// null when the title is anything else (then it is one).
window.f0ckPagePicture = function (title) {
  var out = { place: '', size: '' };
  var words = (title || '').trim().toLowerCase().split(/\s+/);
  return words.every(function (w) {
    var m = /^(\d{1,4})(px|%)?$/.exec(w);
    if (m && !out.size && +m[1]) out.size = m[2] === '%' ? Math.min(100, +m[1]) + '%' : String(Math.min(4000, +m[1]));
    else if (/^(left|right|center|centre)$/.test(w) && !out.place) out.place = w === 'centre' ? 'center' : w;
    else return false;
    return true;
  }) ? out : null;
};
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

  // [color=red]text[/color], [color=#ff8800]..., [size=150]text[/size] (percent, 50 to 400): within a
  // line, not in `code`. A tag without its partner stays as written.
  function tags(line) {
    var codes = [];
    line = line.replace(/(`+)(?!`).*?[^`]\1(?!`)/g, function (c) { codes.push(c); return '\u0001' + (codes.length - 1) + '\u0001'; });
    var color = /\[color=(#[0-9a-f]{3,8}|[a-z]{3,30})\]((?:(?!\[\/?color\b).)*)\[\/color\]/gi;
    var size = /\[size=(\d{1,4})%?\]((?:(?!\[\/?size\b).)*)\[\/size\]/gi;
    // (inner ones first)
    for (var before = null; before !== line;) {
      before = line;
      line = line.replace(color, '<span style="color: $1">$2</span>').replace(size, function (m, n, text) {
        return '<span style="font-size: ' + Math.min(400, Math.max(50, +n)) + '%; line-height: 1.3">' + text + '</span>';
      });
    }
    return line.replace(/\u0001(\d+)\u0001/g, function (m, n) { return codes[n]; });
  }

  // [members]...[/members], [guests]...[/guests]: the server has taken out what isn't for the visitor
  // (`visible` in server/src/page_vars.rs: change both); here for the editor's preview.
  function sections(src, member) {
    var re = /\\?\[(\/?)(members|guests)\]/gi, out = '', pos = 0, open = { members: 0, guests: 0 }, trim = false, m;
    if (!re.test(src)) return src;
    re.lastIndex = 0;
    src = src.replace(/\r\n/g, '\n');
    function push(part) {
      if (open[member ? 'guests' : 'members']) {
        trim = true;
        return;
      }
      while (trim && part[0] === '\n' && (!out || /\n\n$/.test(out))) part = part.slice(1);
      trim = trim && !part;
      out += part;
    }
    while ((m = re.exec(src))) {
      var kind = m[2].toLowerCase(), start = m.index, end = re.lastIndex;
      if (m[0][0] === '\\' || (m[1] && !open[kind])) continue;
      var line = src.lastIndexOf('\n', start - 1) + 1, next = src.indexOf('\n', end) + 1 || src.length;
      if (!start) line = 0;
      if (line >= pos && !src.slice(line, start).trim() && !src.slice(end, next).trim()) {
        start = line;
        end = next;
      }
      push(src.slice(pos, start));
      open[kind] += m[1] ? -1 : 1;
      pos = end;
    }
    push(src.slice(pos));
    return out;
  }

  // Lines with > are greentext as on 4chan: green, the > stays, each line on its own (no quote box).
  // Not in code blocks. The empty line keeps such a line out of a list, table or heading beside it.
  function ownMarks(src) {
    var fence = null, green = false, out = [];
    var empty = 0;
    src.replace(/\r\n?/g, '\n').split('\n').forEach(function (line) {
      // Empty lines after the first one: as much space on the page (Markdown drops them). Not before an
      // indented line, which may belong to the list item above.
      if (!fence && !line.trim()) {
        empty++;
      } else {
        for (var i = 1; i < empty && empty < out.length && !/^\s/.test(line); i++) out.push('<br>', '');
        empty = 0;
      }
      var last = out.length ? out[out.length - 1] : '';
      var f = /^ {0,3}(`{3,}|~{3,})(.*)$/.exec(line);
      if (fence) {
        if (f && f[1][0] === fence[0] && f[1].length >= fence.length && !f[2].trim()) fence = null;
      } else if (f && !(f[1][0] === '`' && f[2].indexOf('`') >= 0)) {
        fence = f[1];
      } else {
        var m = /^ {0,3}>(.*)$/.exec(line);
        if (m) {
          if (!green && /^\s*([-*+]|\d+[.)])\s|^\s+\S|^\s*\|/.test(last)) out.push('');
          green = true;
          out.push('<span class="greentext">&gt;' + tags(m[1]) + '</span>');
          return;
        }
        if (green && /^\s*(=+|-+)\s*$/.test(line)) out.push('');
        line = tags(line);
      }
      green = false;
      out.push(line);
    });
    return out.join('\n');
  }

  // {{user}}, {{commit:unknown}}: the value, else the text after the colon. In texts (code too) as
  // plain text, in addresses encoded (Markdown has written { } as %7B %7D there).
  var vars = (opts && opts.vars) || window.f0ckPageVars;
  function fill(str, address) {
    return str.replace(/(?:\{|%7B){2}(?:\s|%20)*(user|display_name|commit|domain|last_?edited)(?:\s|%20)*(?::((?:(?!%7B|%7D)[^{}\n])*))?(?:\}|%7D){2}/gi, function (m, name, other) {
      name = name.toLowerCase();
      var value = (/^last/.test(name) ? (vars.edited || {})[opts && opts.page] : vars[name]) || '';
      if (!address) return value || (other || '').trim();
      if (value) return encodeURIComponent(value);
      try { return encodeURIComponent(decodeURIComponent(other || '').trim()); } catch (e) { return ''; }
    });
  }

  // Cleaned in a document of its own: nothing in it loads or runs before it is clean
  var body = new DOMParser().parseFromString(marked.parse(ownMarks(sections(text, !!vars.user)), { gfm: true, breaks: true, renderer: renderer }), 'text/html').body;
  // (before the cleaning, so that sees the addresses as they will be)
  var texts = document.createTreeWalker(body, NodeFilter.SHOW_TEXT);
  while (texts.nextNode()) texts.currentNode.data = fill(texts.currentNode.data);
  body.querySelectorAll('[href], [src], [title], [alt]').forEach(function (el) {
    ['href', 'src', 'title', 'alt'].forEach(function (a) {
      if (el.hasAttribute(a)) el.setAttribute(a, fill(el.getAttribute(a), a === 'href' || a === 'src'));
    });
  });
  // (the looks: comment-fx.css)
  body.querySelectorAll('img[title]').forEach(function (img) {
    var pic = window.f0ckPagePicture(img.title);
    if (!pic) return;
    img.removeAttribute('title');
    if (pic.size) img.setAttribute('width', pic.size);
    img.classList.add('page-img');
    if (pic.place) img.classList.add('page-img-' + pic.place);
  });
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
