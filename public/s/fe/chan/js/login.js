// chan log-in page: passkey login. The WebAuthn round trip is f0ckPasskeyLogin (f0ck-core.js).
(() => {
  const btn = document.querySelector('.ch-passkey');
  const err = document.querySelector('.ch-passkey-error');
  if (!btn || !err) return;
  btn.addEventListener('click', async () => {
    const label = btn.textContent;
    err.hidden = true;
    btn.disabled = true;
    btn.textContent = 'Waiting for your passkey...';
    try {
      await window.f0ckPasskeyLogin();
      location.href = '/';
    } catch (e) {
      err.textContent = (e && e.message) || 'Logging in with the passkey failed';
      err.hidden = false;
      btn.disabled = false;
      btn.textContent = label;
    }
  });
})();
