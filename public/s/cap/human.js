/*
 * <cap-letters>: the moving letters (Site settings → Captcha), where they are chosen in place of Cap's
 * puzzles (<cap-widget>, cap.min.js). To the pages both work the same: a single-use token in a hidden `cap-token` input,
 * a `solve` event with the token, reset(). The picture and the check: server/src/cap_image.rs.
 * The look is /s/cap/human.css in a shadow root, coloured by the same --cap-* properties.
 */
(() => {
  if (customElements.get('cap-letters')) return;
  const make = (tag, props = {}) => Object.assign(document.createElement(tag), props);

  class CapLetters extends HTMLElement {
    #built = false;
    #id = '';
    #length = 0;
    #busy = false;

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
      this.note = make('p', { className: 'note' });
      this.note.setAttribute('role', 'status');
      const picture = make('div', { className: 'picture' });
      picture.append(this.img, this.fresh);
      this.done = make('p', { className: 'done', textContent: `✓ ${text('solved-label', 'You\'re human')}` });
      // The field itself stays in the page (shown through the slot): the pages' keyboard shortcuts look
      // at what is typed in, and would take the letters if all they saw was this element
      this.box.append(picture, make('slot'), this.note, this.done);
      root.append(make('link', { rel: 'stylesheet', href: '/s/cap/human.css' }), this.box);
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
    }

    #typed() { return this.input.value.replace(/\s/g, ''); }

    async load(note = '') {
      this.#id = '';
      this.token = null;
      this.field.value = '';
      this.input.value = '';
      this.box.classList.remove('solved');
      this.note.textContent = note;
      const data = await fetch('/api/cap/human', { credentials: 'same-origin', cache: 'no-store' }).then((r) => r.json()).catch(() => null);
      if (!data?.success) { this.#fail(data?.error || 'Network error, please try again.'); return; }
      this.#id = data.id;
      this.#length = data.length;
      this.img.src = `/api/cap/image/${data.id}`;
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
