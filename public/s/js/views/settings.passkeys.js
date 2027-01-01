      (function() {
        let hasPasskeys = false;
        async function loadPasskeys() {
          const container = document.getElementById('settings-passkey-list');
          if (!container) return;
          try {
            const res = await fetch('/api/v2/settings/passkeys');
            const data = await res.json();
            const passkeys = data.passkeys || [];
            // A new API key can be confirmed with a passkey once there is one (settings.js)
            const apiKeyBtn = document.getElementById('btn-regen-api-key-passkey');
            if (apiKeyBtn && data.success) apiKeyBtn.classList.toggle('settings-hidden', passkeys.length === 0);
            // A new passkey is confirmed with one that is there; the password is for the first one, or
            // when none of them is at hand
            const pwField = document.getElementById('settings-passkey-current-password');
            const usePw = document.getElementById('settings-passkey-use-password');
            if (pwField && data.success) {
              pwField.value = '';
              pwField.classList.toggle('settings-hidden', passkeys.length > 0);
              if (usePw) usePw.classList.toggle('settings-hidden', passkeys.length === 0 || data.password_confirms === false);
            }
            hasPasskeys = !!data.success && passkeys.length > 0;
            if (passkeys.length === 0) {
              container.innerHTML = '<p class="settings-muted settings-small-note">No passkeys registered yet.</p>';
              return;
            }
            container.classList.add('pk-list');
            container.innerHTML = passkeys.map(function(pk) {
              return window.f0ckPasskeyCard(pk, {
                actions: '<button class="button button-danger" title="Remove this passkey" data-on="click:settingsPasskeyDelete" data-args="' + escHtml(JSON.stringify([pk.credential_id])) + '"><i class="fa-solid fa-trash"></i></button>'
              });
            }).join('');
          } catch (e) {
            container.innerHTML = '<p class="settings-pk-error settings-small-note">Failed to load passkeys.</p>';
          }
        }

        function escHtml(s) { return String(s).replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/>/g,'&gt;').replace(/"/g,'&quot;'); }

        window.settingsPasskeyAdd = async function() {
          var status = document.getElementById('settings-passkey-status');
          var btn = document.getElementById('settings-passkey-add-btn');
          if (!window.f0ckPasskeyManager) { alert('Passkey manager not loaded.'); return; }
          if (!window.PublicKeyCredential) { alert((window.f0ckPasskeyUnsupported && window.f0ckPasskeyUnsupported()) || 'Passkeys are not supported in this browser.'); return; }
          var name = prompt('Name this passkey (e.g. "Bitwarden", "iPhone"):', 'Passkey') || 'Passkey';
          if (btn) btn.disabled = true;
          if (status) status.style.display = 'none';
          try {
            var pw = document.getElementById('settings-passkey-current-password');
            if (hasPasskeys && !(pw && pw.value) && status) {
              status.style.display = 'block';
              status.style.color = '';
              status.textContent = 'First confirm with a passkey you already have, then use the new one.';
            }
            await window.f0ckPasskeyManager.addPasskey(name, pw ? pw.value : '');
            if (pw) pw.value = '';
            if (status) { status.style.display = 'block'; status.style.color = '#98c379'; status.textContent = 'Passkey added!'; }
            await loadPasskeys();
          } catch (err) {
            console.warn('[SETTINGS_PASSKEY] Add passkey error:', err);
            if (status) {
              status.style.display = 'block';
              status.style.color = '#e06c75';
              if (err && err.name === 'NotAllowedError') {
                status.textContent = 'Passkey creation was cancelled or blocked. If Bitwarden or another password manager is locked, please unlock it.';
              } else {
                status.textContent = 'Error: ' + ((err && err.message) || 'Unknown error');
              }
            }
          } finally {
            if (btn) btn.disabled = false;
          }
        };

        window.settingsPasskeyDelete = async function(credentialId) {
          var words = document.getElementById('settings-passkey-list').dataset;
          if (!await window.f0ckAsk(words.askRemove, { yes: words.remove, no: words.cancel })) return;
          var status = document.getElementById('settings-passkey-status');
          // confirmed with a passkey of the account, or the password when it was typed
          var pw = document.getElementById('settings-passkey-current-password');
          try {
            if (!(pw && pw.value) && status) {
              status.style.display = 'block';
              status.style.color = '';
              status.textContent = 'Confirm with one of your passkeys.';
            }
            await window.f0ckPasskeyManager.deletePasskey(credentialId, pw ? pw.value : '');
            if (status) { status.style.display = 'block'; status.style.color = '#98c379'; status.textContent = 'Passkey removed.'; }
            await loadPasskeys();
          } catch (err) {
            if (status) { status.style.display = 'block'; status.style.color = '#e06c75'; status.textContent = err.name === 'NotAllowedError' ? 'Not confirmed, the passkey is still there.' + (pw ? ' No passkey at hand? Use "Confirm with password instead", then remove it again.' : '') : 'Error: ' + err.message; }
          }
        };

        F0ckActions.define({
          settingsPasskeyUsePassword: (el) => {
            var pw = document.getElementById('settings-passkey-current-password');
            if (!pw) return;
            el.classList.add('settings-hidden');
            pw.classList.remove('settings-hidden');
            pw.focus();
          },
          settingsPasskeyAdd: () => { window.settingsPasskeyAdd(); },
          settingsPasskeyDelete: (el, e, credentialId) => { window.settingsPasskeyDelete(credentialId); },
        });

        loadPasskeys();
      })();
