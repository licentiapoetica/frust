/*
 * braille-art.js: braille art in comments, for the comment renderers that run in the browser
 * (comments.js, user_comments.js, sidebar-activity.js, scroller.js). The server's copy, with the same
 * rules, is braille_art() in server/src/comment_render.rs; the look is .braille-art in comment-fx.css.
 *
 * Lines of nothing but braille characters (and spaces), two rows or more, become a block that keeps
 * every row whole and the rows close together. Art pasted as one line with its rows separated by
 * spaces (chat copypasta, made for a box exactly one row wide) is split into its rows again; spaces
 * inside a row become blank braille cells, which are as wide as the others.
 *
 * f0ckBrailleArt(text, render): render(text) with the art taken out, then the art put back.
 * Loaded by snippets/f0ck-core-script.html and scroller.html.
 */
(function () {
    'use strict';
    if (window.f0ckBrailleArt) return;

    var ROW = 8; // art pasted as one line: rows are at least this many characters wide
    var ART_LINE = /^[\u2800-\u28FF \t]*[\u2800-\u28FF][\u2800-\u28FF \t]*$/;
    // a private-use character around the block's number: no renderer touches it
    var MARK = /\uE0B0(\d*)(\uE0B1)?/g;

    function esc(s) {
        return s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
    }

    function artRows(line) {
        line = line.replace(/\s+$/, '');
        if (!ART_LINE.test(line)) return null;
        var words = line.split(/[ \t]+/).filter(Boolean);
        var widths = words.map(function (w) { return Array.from(w).length; });
        var narrow = Math.min.apply(null, widths), wide = Math.max.apply(null, widths);
        if (words.length >= 2 && narrow >= ROW && wide - narrow <= 2) return words;
        return [line.replace(/[ \t]/g, '\u2800')];
    }

    window.f0ckBrailleArt = function (text, render) {
        if (typeof text !== 'string' || !/[\u2800-\u28FF]/.test(text)) return render(text);
        var blocks = [];
        var lines = text.split('\n');
        var out = [];
        for (var i = 0; i < lines.length;) {
            var rows = [], end = i, r;
            while (end < lines.length && (r = artRows(lines[end]))) {
                rows = rows.concat(r);
                end++;
            }
            if (rows.length >= 2) {
                blocks.push('<span class="braille-art">' + esc(rows.join('\n')) + '</span>');
                out.push('\uE0B0' + (blocks.length - 1) + '\uE0B1');
                i = end;
            } else {
                out.push(lines[i]);
                i++;
            }
        }
        var html = render(blocks.length ? out.join('\n') : text);
        if (!blocks.length || typeof html !== 'string') return html;
        // a mark cut short (a comment shown shortened) is left out
        return html.replace(MARK, function (m, n, end) { return (end && blocks[n]) || ''; });
    };
})();
