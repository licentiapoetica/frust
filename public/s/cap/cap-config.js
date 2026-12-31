/*
 * The captcha widgets: <cap-widget>, Cap (https://trycap.dev), self-hosted, and <cap-letters>, the moving
 * letters (human.js). Which one a place has: Site settings → Captcha. Load this before cap.min.js: the
 * widget reads these globals when it starts. Both post to /api/cap/ and put their single-use token in
 * the surrounding form as `cap-token`.
 */
(() => {
  if (window.f0ckCapReset) return; // already loaded (e.g. by cap-gate.js)
  // Self-hosted solver (the widget would otherwise fetch it from cdn.jsdelivr.net)
  window.CAP_CUSTOM_WASM_URL = '/s/cap/cap_wasm_bg.wasm';
  // No tracking parameters on the credits link (in case it ever shows)
  window.CAP_DISABLE_WIDGET_REF = true;
  // No vibration on phones
  window.CAP_DISABLE_HAPTICS = true;

  // Remove the widget's "Cap" credits link. The widget puts it back with !important inline styles
  // when it starts and on every solve, so each widget's shadow root is watched and the link dropped
  // whenever it reappears (before it is painted). Cap is credited in public/s/cap/LICENSE and the README.
  const dropCredits = (root) => root.querySelectorAll('a.credits').forEach((a) => a.remove());
  const watchWidget = (w) => {
    if (w.localName !== 'cap-widget' || !w.shadowRoot || w._f0ckCreditsWatched) return;
    w._f0ckCreditsWatched = true;
    dropCredits(w.shadowRoot);
    new MutationObserver(() => dropCredits(w.shadowRoot)).observe(w.shadowRoot, { childList: true, subtree: true });
  };
  window.customElements.whenDefined('cap-widget').then(() => {
    document.querySelectorAll('cap-widget').forEach(watchWidget);
  });
  const WIDGETS = 'cap-widget, cap-letters';

  // For widgets added later: gets the script of this kind of widget (data-cap-widget-src) if the page
  // hasn't it yet. Resolves once the widget runs.
  const loads = new Map(); // tag -> promise
  window.f0ckCapLoad = (w) => {
    const tag = w.localName;
    if (!loads.has(tag)) {
      loads.set(tag, new Promise((resolve, reject) => {
        window.customElements.whenDefined(tag).then(resolve);
        const src = w.dataset.capWidgetSrc;
        if (window.customElements.get(tag) || [...document.scripts].some((s) => s.getAttribute('src') === src)) return;
        const s = document.createElement('script');
        s.src = src;
        s.onerror = () => { loads.delete(tag); s.remove(); reject(new Error('Failed to load ' + src)); };
        document.head.appendChild(s);
      }));
    }
    return loads.get(tag).then(() => watchWidget(w));
  };

  // Reset every widget inside `root`: tokens are single-use, so a failed submit needs a new one.
  window.f0ckCapReset = (root) => {
    (root || document).querySelectorAll(WIDGETS).forEach((w) => { try { w.reset(); } catch {} });
  };

  // Captcha the server asked for after a failed submit (login after repeated failures): reset the
  // widget inside `form`, or put it in from the form's <template class="cap-on-demand"> first.
  window.f0ckCapShow = (form) => {
    if (!form) return;
    if (form.querySelector(WIDGETS)) return window.f0ckCapReset(form);
    const tpl = form.querySelector('template.cap-on-demand');
    if (!tpl) return;
    const widget = document.importNode(tpl.content.firstElementChild, true);
    tpl.replaceWith(widget);
    window.f0ckCapLoad(widget).catch((err) => console.error('[captcha]', err));
  };

  // Current token of the widget inside `root` ('' when unsolved).
  window.f0ckCapToken = (root) => (root || document).querySelector(':is(cap-widget, cap-letters) input[name="cap-token"]')?.value || '';

  // Square corners everywhere; dark look for puzzles with class "cap-dark" (the letters follow the theme)
  const style = document.createElement('style');
  style.textContent = `cap-widget, cap-letters { --cap-border-radius: 0px; --cap-checkbox-border-radius: 0px; }
  cap-widget::part(troubleshoot) { border-radius: 0; box-shadow: none; }
  cap-widget.cap-dark {
    --cap-background: #1b1b1b; --cap-border-color: #3a3a3a; --cap-color: #e0e0e0;
    --cap-checkbox-background: #262626; --cap-checkbox-border: 1px solid #555;
    --cap-spinner-background-color: #333; --cap-spinner-color: #fff; --cap-troubleshoot-color: #6ab0ff;
  }`;
  document.head.appendChild(style);
})();
