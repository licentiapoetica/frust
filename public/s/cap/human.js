/*
 * <cap-letters>: the moving letters (Site settings → Captcha), where they are chosen in place of Cap's
 * puzzles (<cap-widget>, cap.min.js). To the pages both work the same: a single-use token in a hidden `cap-token` input,
 * a `solve` event with the token, reset(). The picture and the check: server/src/cap_image.rs.
 * The look is /s/cap/human.css in a shadow root. It follows the page: the text's colour and font around
 * it, or the frontend's --cap-background, --cap-border-color, --cap-color. The picture is asked for in
 * the same colours, and again when the theme changes.
 */
(() => {
  if (customElements.get('cap-letters')) return;
  const make = (tag, props = {}) => Object.assign(document.createElement(tag), props);

  // a computed colour as [r, g, b, alpha]; null: another notation
  const rgba = (c) => {
    const n = (c.match(/-?[\d.]+(?:e-?\d+)?/g) || []).map(Number);
    if (/^rgba?\(/.test(c)) return [n[0], n[1], n[2], n[3] ?? 1];
    if (/^color\(srgb /.test(c)) return [n[0] * 255, n[1] * 255, n[2] * 255, n[3] ?? 1];
    return null;
  };
  const over = (top, under, alpha = top[3]) => under.slice(0, 3).map((v, i) => v + (top[i] - v) * alpha);
  const hex = (c) => c.map((v) => Math.round(Math.min(255, Math.max(0, v))).toString(16).padStart(2, '0')).join('');

  // what the picture stands on and the text's colour there, for the server ("" for its own greys)
  const colors = (el) => {
    const layers = [];
    for (let e = el; e; e = e.assignedSlot || e.parentElement || e.getRootNode().host) {
      const c = rgba(getComputedStyle(e).backgroundColor);
      if (!c) return '';
      if (c[3] > 0) layers.push(c);
      if (c[3] >= 1) break;
    }
    const text = rgba(getComputedStyle(el).color);
    if (!text) return '';
    const ground = layers.reduceRight((under, c) => over(c, under), [255, 255, 255]);
    // not the full contrast: easier on the eyes
    const dots = over(text, ground, .85 * text[3]);
    const light = (c) => .3 * c[0] + .59 * c[1] + .11 * c[2];
    return Math.abs(light(dots) - light(ground)) < 90 ? '' : hex(ground) + hex(dots);
  };

  class CapLetters extends HTMLElement {
    #built = false;
    #id = '';
    #length = 0;
    #busy = false;
    #colors = '';
    #styled = null;
    #timer = 0;

    connectedCallback() {
      if (this.#built) return;
      this.#built = true;
      const text = (name, fallback) => this.getAttribute(`data-cap-i18n-${name}`) || fallback;
      const root = this.attachShadow({ mode: 'open' });
      this.token = null;
      this.field = make('input', { type: 'hidden', name: 'cap-token' });
      this.box = make('div', { className: 'box' });
      this.img = make('img', { width: 340, height: 100, alt: text('letters-alt', 'Moving letters and digits to type in') });
      this.fresh = make('button', { type: 'button', className: 'new', textContent: '↻', title: text('letters-new', 'New letters') });
      this.fresh.setAttribute('aria-label', this.fresh.title);
      this.hint = text('letters', 'Type the moving letters');
      this.wrong = text('letters-wrong', 'Not quite. Try these.');
      this.input = make('input', { type: 'text', autocomplete: 'off', spellcheck: false, placeholder: this.hint });
      this.input.setAttribute('aria-label', this.hint);
      this.input.setAttribute('autocapitalize', 'characters');
      this.waiting = text('letters-wait', 'Too many wrong answers. New characters in');
      this.note = make('p', { className: 'note' });
      this.note.setAttribute('role', 'status');
      const picture = make('div', { className: 'picture' });
      picture.append(this.img, this.fresh);
      this.done = make('p', { className: 'done', textContent: `✓ ${text('solved-label', 'You\'re human')}` });
      // The field itself stays in the page (shown through the slot): the pages' keyboard shortcuts look
      // at what is typed in, and would take the letters if all they saw was this element
      this.box.append(picture, make('slot'), this.note, this.done);
      const css = make('link', { rel: 'stylesheet', href: '/s/cap/human.css?v=4' });
      this.#styled = new Promise((done) => { css.onload = css.onerror = done; });
      root.append(css, this.box);
      this.append(this.field, this.input);
      this.fresh.addEventListener('click', () => { this.load(); this.input.focus(); });
      // checked by itself with the last letter: no button to find
      this.input.addEventListener('input', () => { if (this.#typed().length >= this.#length) this.solve(); });
      this.input.addEventListener('keydown', (e) => {
        if (e.key === 'Enter') { e.preventDefault(); this.solve(); }
      });
      // a page may hold several widgets in closed dialogs: the picture comes when this one shows
      new IntersectionObserver((seen, watch) => {
        if (!seen.some((s) => s.isIntersecting)) return;
        watch.disconnect();
        this.load();
      }).observe(this);
      // another theme (or light / dark): the same letters in its colours
      const themed = new MutationObserver(() => {
        if (!this.isConnected) { themed.disconnect(); return; }
        setTimeout(() => { if (this.#id && !this.token && colors(this.box) !== this.#colors) this.#draw(); }, 300);
      });
      themed.observe(document.documentElement, { attributes: true, attributeFilter: ['theme', 'class', 'data-scheme'] });
    }

    #draw() {
      this.#colors = colors(this.box);
      this.img.src = `/api/cap/image/${this.#id}${this.#colors && `?c=${this.#colors}`}`;
    }

    #typed() { return this.input.value.replace(/\s/g, ''); }

    async load(note = '') {
      clearInterval(this.#timer);
      this.#id = '';
      this.token = null;
      this.field.value = '';
      this.input.value = '';
      this.box.classList.remove('solved', 'waiting');
      this.note.textContent = note;
      const data = await fetch('/api/cap/human', { credentials: 'same-origin', cache: 'no-store' }).then((r) => r.json()).catch(() => null);
      if (data?.wait) { this.#wait(data.wait); return; }
      if (!data?.success) { this.#fail(data?.error || 'Network error, please try again.'); return; }
      this.#id = data.id;
      this.#length = data.length;
      this.img.height = data.rows * 100;
      this.img.classList.toggle('two-rows', data.rows === 2);
      await this.#styled;
      this.#draw();
    }

    // too many wrong answers in a row (server/src/cap_wait.rs): counts down, then asks again
    #wait(seconds) {
      const end = Date.now() + seconds * 1000;
      // (not read out every second)
      const clock = make('span');
      clock.setAttribute('aria-hidden', 'true');
      const tick = () => {
        const left = Math.ceil((end - Date.now()) / 1000);
        if (left <= 0 || !this.isConnected) clearInterval(this.#timer);
        if (left <= 0 && this.isConnected) { this.load(); return; }
        clock.textContent = `${Math.floor(left / 60)}:${String(left % 60).padStart(2, '0')}`;
      };
      clearInterval(this.#timer);
      tick();
      this.note.replaceChildren(`${this.waiting} `, clock);
      this.box.classList.add('waiting');
      this.#timer = setInterval(tick, 1000);
    }

    #fail(message) {
      this.note.textContent = message;
      this.dispatchEvent(new CustomEvent('error', { bubbles: true, composed: true, detail: { message } }));
    }

    async solve() {
      const answer = this.#typed();
      if (this.#busy || !this.#id || !answer) return;
      this.#busy = true;
      const body = JSON.stringify({ id: this.#id, answer });
      const data = await fetch('/api/cap/human', { method: 'POST', credentials: 'same-origin', headers: { 'Content-Type': 'application/json' }, body }).then((r) => r.json()).catch(() => null);
      this.#busy = false;
      if (!data) { this.#fail('Network error, please try again.'); return; }
      if (!data.success) { this.load(data.error === 'wrong' ? this.wrong : data.error); return; }
      this.token = data.token;
      this.field.value = data.token;
      this.note.textContent = '';
      this.box.classList.add('solved');
      this.dispatchEvent(new CustomEvent('solve', { bubbles: true, composed: true, detail: { token: data.token } }));
      return { success: true, token: data.token };
    }

    // the token was used (or the form refused): a new picture
    reset() { if (this.#built) this.load(); }
  }
  customElements.define('cap-letters', CapLetters);
})();
