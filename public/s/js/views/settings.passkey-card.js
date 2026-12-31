      F0ckActions.define({
        chooseAvatarFile: () => { document.getElementById('avatar-file-input').click(); },
      });
      (function() {
        if (window.f0ckPasskeyCard) return;
        function esc(s) { return String(s).replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/>/g,'&gt;').replace(/"/g,'&quot;'); }
        // the texts and the language, both the site's (settings.html, #passkey-card-data)
        var T = {}, lang, rtf = null;
        function setup() {
          var data = document.getElementById('passkey-card-data');
          if (data) T = JSON.parse(data.textContent);
          lang = T.lang === 'zange' ? 'de' : T.lang || undefined;
          try { rtf = new Intl.RelativeTimeFormat(lang, { numeric: 'auto' }); } catch (e) { lang = undefined; rtf = null; }
        }
        function chip(cls, title, icon, text) {
          return '<span class="pk-chip' + cls + '" title="' + esc(title) + '">' + (icon ? '<i class="fa-solid fa-' + icon + '"></i> ' : '') + esc(text) + '</span>';
        }
        function rel(d) {
          var t = new Date(d).getTime();
          if (!t) return '—';
          var diff = (t - Date.now()) / 1000, a = Math.abs(diff);
          if (!rtf) return new Date(t).toLocaleDateString(lang);
          if (a < 60) return rtf.format(Math.round(diff), 'second');
          if (a < 3600) return rtf.format(Math.round(diff / 60), 'minute');
          if (a < 86400) return rtf.format(Math.round(diff / 3600), 'hour');
          if (a < 86400 * 30) return rtf.format(Math.round(diff / 86400), 'day');
          if (a < 86400 * 365) return rtf.format(Math.round(diff / (86400 * 30)), 'month');
          return rtf.format(Math.round(diff / (86400 * 365)), 'year');
        }
        function full(d) { var t = new Date(d); return isNaN(t) ? '' : t.toLocaleString(lang); }
        function shortId(id) { id = String(id || ''); return id.length > 14 ? id.slice(0, 6) + '…' + id.slice(-6) : id; }

        // opts.actions: extra HTML at the end of the card (e.g. a delete button)
        window.f0ckPasskeyCard = function(pk, opts) {
          opts = opts || {};
          setup();
          var provider = pk.provider && pk.provider !== 'Undisclosed'
            ? chip('', T.stored_in, 'vault', pk.provider)
            : chip('', T.unknown_hint, '', T.unknown);
          var primary = pk.primary ? chip(' is-primary', T.identity_hint, '', T.identity) : '';
          if (pk.synced === true) provider += chip('', T.synced_hint, 'cloud', T.synced);
          if (pk.synced === false) provider += chip('', T.hardware_hint, 'microchip', T.hardware);
          if (pk.current) primary += chip(' is-current', T.current_hint, 'circle', T.current);
          return '<div class="pk-card">' +
            '<i class="fa-solid fa-key pk-icon"></i>' +
            '<div class="pk-main">' +
              '<div class="pk-title">' + esc(pk.name || 'Passkey') + provider + primary + '</div>' +
              '<div class="pk-meta">' +
                '<span title="' + esc(T.credential_id) + ': ' + esc(pk.credential_id || '') + '"><i class="fa-solid fa-hashtag"></i><code>' + esc(shortId(pk.credential_id)) + '</code></span>' +
                '<span title="' + esc(full(pk.created_at)) + '"><i class="fa-solid fa-calendar-plus"></i> ' + esc(T.added.replace('{t}', rel(pk.created_at))) + '</span>' +
                '<span title="' + esc(full(pk.last_used)) + '"><i class="fa-solid fa-clock-rotate-left"></i> ' + esc(T.last_used.replace('{t}', rel(pk.last_used))) + '</span>' +
              '</div>' +
            '</div>' +
            // The passkey this session runs on can't be removed (the server refuses it too)
            (pk.current
              ? '<span class="pk-locked" title="' + esc(T.in_use) + '"><i class="fa-solid fa-lock"></i></span>'
              : (opts.actions || '')) +
          '</div>';
        };
      })();
