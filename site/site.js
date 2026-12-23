// The page works without this file: it adds the copy button and the "t" theme shortcut.
(() => {
  document.documentElement.classList.remove('no-js');

  document.addEventListener('keydown', e => {
    if (e.key !== 't' || e.ctrlKey || e.metaKey || e.altKey) return;
    const all = [...document.querySelectorAll('input[name="theme"]')];
    const next = all[(all.findIndex(i => i.checked) + 1) % all.length];
    if (next) next.checked = true;
  });

  document.addEventListener('click', async e => {
    const btn = e.target.closest('#copy');
    if (!btn) return;
    const cmd = document.getElementById('cmd');
    try {
      await navigator.clipboard.writeText(cmd.textContent.trim());
      btn.textContent = 'Copied';
    } catch {
      // No clipboard access: select the commands so Ctrl+C works.
      getSelection().selectAllChildren(cmd);
      btn.textContent = 'Selected';
    }
    setTimeout(() => { btn.textContent = 'Copy'; }, 1600);
  });
})();
