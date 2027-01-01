// f0ckv2 frontend: player, keybindings, wheel/swipe paging, image zoom, visualizer, themes, and
// pages changing without reloading (<navigation> at the end).
// Port of f0ckv2's f0ck.js + theme.js to the f0ckm server (no inline styles: classes in f0ckv2.css).
// The page setup runs for every page shown (v2Page.onPage, early.js): listeners on document /
// window go through on() and are removed when the page is left.

window.requestAnimFrame = (function(){
  return window.requestAnimationFrame
          || window.webkitRequestAnimationFrame
          || window.mozRequestAnimationFrame
          || function(callback) { window.setTimeout(callback, 1000 / 60);};
})();

const Cookie = {
  get: name => {
    const c = document.cookie.match(`(?:(?:^|.*; *)${name} *= *([^;]*).*$)|^.*$`)[1];
    if(c) return decodeURIComponent(c);
  },
  set: (name, value, opts = {}) => {
    if(opts.days) {
      opts['max-age'] = opts.days * 60 * 60 * 24;
      delete opts.days;
    }
    opts.SameSite = 'Lax';
    opts = Object.entries(opts).reduce((accumulatedStr, [k, v]) => `${accumulatedStr}; ${k}=${v}`, '');
    document.cookie = name + '=' + encodeURIComponent(value) + opts;
  }
};

const isTyping = e => ["INPUT", "TEXTAREA", "SELECT"].includes(e.target.tagName) || e.target.isContentEditable;

// a listener for as long as the page is shown
const v2On = (target, type, fn, opts) => target.addEventListener(type, fn,
  Object.assign(typeof opts === 'boolean' ? { capture: opts } : { ...(opts || {}) }, { signal: window.v2Page.signal }));

// <thumbs> grid thumbnails are a CSS background (--thumb on each tile): a missing one gets the
// f0ckv2 placeholder (.v2-thumb-missing, f0ckv2.css). Same URL as the background, so the browser
// loads it once.
const v2CheckThumb = a => {
  const m = a.style.getPropertyValue('--thumb').match(/url\(\s*(['"]?)(.*?)\1\s*\)/);
  if(!m || !m[2]) return;
  const img = new Image();
  img.onerror = () => a.classList.add('v2-thumb-missing');
  img.src = m[2];
};
// </thumbs>

// f0cks on a full grid page (<infinite>), remembered for when the last page is opened directly
let v2PageSize = 0;
try { v2PageSize = parseInt(localStorage.getItem('v2PageSize'), 10) || 0; } catch { /* ignore */ }
const v2SetPageSize = n => {
  if(n === v2PageSize) return;
  v2PageSize = n;
  try { localStorage.setItem('v2PageSize', n); } catch { /* ignore */ }
};

// <navbar dropdowns> with JavaScript a click opens one (.v2-open) and the next click closes it; the
// links they are (/settings, the profile, ...) stand in the menus too and are followed without
// JavaScript, where the menus open on hover. Other scripts: v2Dropdown.close(), and the event
// v2:dropdown before one opens.
window.v2Dropdown = (() => {
  const TOGGLE = '.navbar .nav-item.dropdown > [data-toggle="dropdown"]';
  const opened = () => document.querySelector('.navbar .nav-item.v2-open');
  const set = (li, open) => {
    li.classList.toggle('v2-open', open);
    li.querySelector('[data-toggle="dropdown"]').setAttribute('aria-expanded', open);
  };
  const close = () => { const li = opened(); if(li) set(li, false); };
  document.addEventListener('click', e => {
    if(e.button !== 0 || e.ctrlKey || e.metaKey || e.shiftKey || e.altKey) return;
    const li = e.target.closest(TOGGLE)?.parentElement;
    const was = opened();
    if(li) {
      e.preventDefault();
      close();
      if(li === was) return;
      document.dispatchEvent(new CustomEvent('v2:dropdown', { detail: li }));
      set(li, true);
      return;
    }
    // elsewhere, or a link of the menu (the themes stay, to try them out; the bell's panel: notifs.js)
    const inside = was?.contains(e.target);
    if(!inside || (e.target.closest('a[href]:not([data-theme])') && !e.target.closest('.v2-npanel'))) close();
  });
  document.addEventListener('keydown', e => {
    const li = e.key === 'Escape' && opened();
    if(!li) return;
    close();
    li.querySelector('[data-toggle="dropdown"]').focus();
  });
  return { close };
})();
// </navbar dropdowns>

window.v2Page.onPage(() => {
  document.querySelectorAll('div.posts > a').forEach(v2CheckThumb);
  // the item's view, for every page shown (f0ck-core.js; the first one counts there by itself)
  if(window.f0ckCountViewFromPage) window.f0ckCountViewFromPage();

  // Onara viewer: the item over its grid page (index.html), closed by a link to that page
  const onara = document.getElementById('v2-onara');
  let video;
  let elem = document.querySelector("#my-video");
  if(elem) {
    video = new v0ck(elem);
    v2On(document, "keydown", e => {
      if(e.key === " " && !isTyping(e)) {
        e.preventDefault();
        video[video.paused ? 'play' : 'pause']();
        document.querySelector('.v0ck_overlay').classList[video.paused ? 'remove' : 'add']('v0ck_hidden');
      }
    });

    if(localStorage.getItem('background') == undefined)
      localStorage.setItem('background', 'true');

    let background = localStorage.getItem('background') === 'true';
    const canvas = document.getElementById('bg');
    const context = canvas ? canvas.getContext('2d') : null;
    const cw = canvas ? (canvas.width = canvas.clientWidth | 0) : 0;
    const ch = canvas ? (canvas.height = canvas.clientHeight | 0) : 0;

    const animationLoop = () => {
      if(!context || elem.tagName !== "VIDEO" || video.paused || video.ended || !background)
        return;
      context.drawImage(video, 0, 0, cw, ch);
      window.requestAnimFrame(animationLoop);
    };

    // The player's settings menu (f0ckm's v0ck) has the background and autonext switches; it calls
    // these when they exist (f0ckm.js has its own). State in localStorage, as before.
    const syncSwitches = () => {
      document.querySelectorAll('#togglebg').forEach(el => el.classList.toggle('active', background));
      const autonext = localStorage.getItem('autoplay') === 'true';
      document.querySelectorAll('#toggleautoplay').forEach(el => el.classList.toggle('active', autonext));
    };
    window.toggleBackground = () => {
      background = !background;
      localStorage.setItem('background', background.toString());
      if(canvas) {
        canvas.classList.toggle('fader-in', background);
        canvas.classList.toggle('fader-out', !background);
      }
      syncSwitches();
      animationLoop();
    };
    window.toggleAutoplay = () => {
      localStorage.setItem('autoplay', (localStorage.getItem('autoplay') !== 'true').toString());
      syncSwitches();
    };
    syncSwitches();

    elem.addEventListener('play', animationLoop);
  }

  let tt = false;
  const stimeout = 500;
  const changePage = (e, pbwork = true) => {
    pbwork && document.querySelector("nav.navbar").classList.add("pbwork");
    !tt && (tt = setTimeout(() => e.click(), stimeout));
  };

  // <themes>
  const themelinks = [...document.querySelectorAll("nav li#themes a[data-theme]")];
  const themes = themelinks.map(t => t.dataset.theme);
  // Switch in place: every theme is in the loaded f0ck.css (html[theme=...]). The cookie is the one
  // /theme/<name> sets, so the server renders the next page in it (and saves it for the user).
  const setTheme = t => {
    if(!t) return;
    document.documentElement.setAttribute("theme", t);
    document.cookie = `theme=${encodeURIComponent(t)}; Path=/; Max-Age=31536000; SameSite=Lax${window.isSecureContext ? "; Secure" : ""}`;
    themelinks.forEach(a => a.classList.toggle("active", a.dataset.theme === t));
    document.querySelectorAll('a.v2-chip[href^="/theme/"]').forEach(a => a.classList.toggle("active", a.getAttribute("href") === "/theme/" + t));
  };
  // The /theme/<name> links stay the no-JS fallback
  v2On(document, "click", e => {
    const a = e.target.closest('a[href^="/theme/"]:not([data-toggle])');
    if(!a || e.button !== 0 || e.ctrlKey || e.metaKey || e.shiftKey) return;
    e.preventDefault();
    setTheme(a.dataset.theme || decodeURIComponent(a.getAttribute("href").slice(7)));
    if(document.activeElement && document.activeElement.blur) document.activeElement.blur();
  });
  // </themes>

  // <keybindings>
  const clickOnElementBinding = selector => () => { const el = document.querySelector(selector); if(el) el.click(); };
  const keybindings = {
    "ArrowLeft": clickOnElementBinding("#prev"),
    "a": clickOnElementBinding("#prev"),
    "ArrowRight": clickOnElementBinding("#next"),
    "d": clickOnElementBinding("#next"),
    "r": clickOnElementBinding("#random"),
    " ": clickOnElementBinding("#f0ck-image"),
    "t": () => {
      if(!themes.length) return;
      let i = themes.indexOf(document.documentElement.getAttribute("theme"));
      if(++i >= themes.length) i = 0;
      setTheme(themes[i]);
    }
  };
  v2On(document, "keydown", e => {
    if(e.key in keybindings && !isTyping(e)) {
      if(e.shiftKey || e.ctrlKey || e.metaKey || e.altKey)
        return;
      if(e.key === " " && !document.querySelector("#f0ck-image"))
        return;
      e.preventDefault();
      keybindings[e.key]();
    }
  });
  // </keybindings>

  // <fullscreen>
  const tfull = document.querySelector('#a_tfull');
  if(tfull) {
    tfull.addEventListener('click', e => {
      e.preventDefault();
      const full = document.documentElement.getAttribute('res') === 'fullscreen';
      Cookie.set('fullscreen', full ? 0 : 1, { path: '/', days: 360 });
      document.documentElement.setAttribute('res', full ? '' : 'fullscreen');
      const use = tfull.querySelector('use');
      if(use) use.setAttribute('href', use.getAttribute('href').replace(/#.*$/, '#window-' + (full ? 'maximize' : 'minimize')));
    });
  }
  // </fullscreen>

  // <image-responsive>
  const imgSize = e => new Promise(res => {
    const i = new Image();
    i.addEventListener('load', function() {
      res({ width: this.width, height: this.height });
    });
    i.src = e.src;
  });

  // <wheeler>
  // Same rules as f0ckm (f0ckm.js <wheeler>): Shift+wheel anywhere, the wheel over the prev/next
  // arrows, or over the media only with "Scroll wheel navigation on items" on in the settings
  // (localStorage wheelNavEnabled, shared with f0ckm).
  const wheelNavOn = () => { try { return localStorage.getItem('wheelNavEnabled') === 'true'; } catch(e) { return false; } };
  let lastWheelNav = 0;
  const wheelEventListener = function(event) {
    if(event.target.closest('input, textarea, [contenteditable="true"], .album-strip')) return;
    const shift = event.shiftKey && !event.ctrlKey && !event.altKey && !event.metaKey;
    const onArrow = !!event.target.closest('a#next, a#prev');
    const onMedia = !!event.target.closest('.media-object');
    if(!shift && !onArrow && !(onMedia && wheelNavOn())) return;
    const delta = Math.abs(event.deltaY) >= Math.abs(event.deltaX) ? event.deltaY : event.deltaX;
    const el = document.getElementById(delta < 0 ? 'prev' : 'next');
    if(delta === 0 || !el || el.getAttribute('href') === '#') return;
    event.preventDefault();
    const now = Date.now();
    if(now - lastWheelNav < 250) return;
    lastWheelNav = now;
    el.click();
  };
  v2On(window, 'wheel', wheelEventListener, { passive: false });
  // </wheeler>

  const f0ckimage = document.querySelector("img#f0ck-image");
  if(f0ckimage) {
    const f0ckimagescroll = document.querySelector("#image-scroll");
    let isImageExpanded = false;

    f0ckimage.addEventListener("click", async e => {
      e.preventDefault();
      const img = await imgSize(f0ckimage);
      if(isImageExpanded) {
        isImageExpanded = false;
        f0ckimagescroll.classList.remove("v2-scroll");
        f0ckimage.classList.remove("v2-expanded");
        v2On(window, 'wheel', wheelEventListener, { passive: false });
      }
      else {
        if(img.width > img.height) return;
        isImageExpanded = true;
        window.removeEventListener('wheel', wheelEventListener);
        f0ckimagescroll.classList.add("v2-scroll");
        f0ckimage.classList.add("v2-expanded");
      }
    });
  }
  // </image-responsive>

  // <infinite> grid pages (main page, tag, user, hall) load on endlessly: when the end of the grid
  // comes near, the next page is fetched and its tiles appended, until the last page; opened on a later
  // page, the ones before it are put above it the same way, until the first. Like f0ckm, the
  // address and the page links follow the page in view (each fetched page's first tile marks
  // where it starts; its address and page links are kept with it). Without JavaScript the page links
  // are the way through.
  let infinite = false;
  const infGrid = document.querySelector('.index-container > div.posts');
  const infEnd = document.getElementById('footbar');
  const firstNext = document.querySelector('.pagination > a.next:not(.disabled)');
  const firstPrev = document.querySelector('.pagination > a.prev:not(.disabled)');
  if(infGrid && infEnd && infGrid.firstElementChild && (firstNext || firstPrev) && !onara && 'IntersectionObserver' in window) {
    infinite = true;
    let nextUrl = firstNext ? firstNext.href : null;
    let prevUrl = firstPrev ? firstPrev.href : null;
    let busy = false;
    let busyUp = false;
    const seen = new Set([...infGrid.children].map(a => a.getAttribute('href')));
    // where each loaded page starts in the grid, with its address and page links
    const pagerBox = document.querySelector('.pagination-wrapper');
    const pages = [{ el: infGrid.firstElementChild, url: location.href, pager: pagerBox ? pagerBox.innerHTML : '' }];
    let shownPage = pages[0];
    // Every tile stands in its column from the start: a page rarely fills whole rows, so the tiles
    // would shift sideways with each page put above them. Empty cells before the first tile stand
    // for the pages still missing there.
    const gaps = [];
    const columns = () => getComputedStyle(infGrid).gridTemplateColumns.split(' ').length;
    const setGaps = n => {
      while(gaps.length > n) gaps.pop().remove();
      while(gaps.length < n) { const g = document.createElement('i'); gaps.push(g); infGrid.prepend(g); }
    };
    // f0cks on a full page (the last one has fewer: as many as on the grid page seen before it)
    if(firstNext) v2SetPageSize(infGrid.children.length);
    const alignPage = () => {
      const box = document.createElement('div');
      box.innerHTML = pages[0].pager;
      const no = parseInt(box.querySelector('.pagination > span.btn')?.textContent, 10) || 1;
      setGaps(prevUrl ? ((no - 1) * v2PageSize) % columns() : 0);
    };
    // back / forward to this grid: everything it had loaded, as it was left (<navigation> keeps it),
    // so the same spot is there again. The page just fetched shows whether that still holds: tiles
    // gone from its middle (deleted, another filter) mean it doesn't, ones gone from its end were
    // only pushed on by new uploads.
    const kept = window.v2Nav?.takeGrid();
    const keptHolds = () => {
      const fresh = new Map([...infGrid.children].map(a => [a.getAttribute('href'), a]));
      const old = [];
      const after = kept.pages[kept.pages.indexOf(kept.shown) + 1]?.el;
      for(let a = kept.shown.el; a && a !== after; a = a.nextElementSibling) old.push(a);
      const there = old.filter(a => fresh.has(a.getAttribute('href')));
      if(there.length < old.length / 2 || there.some((a, i) => a !== old[i])) return false;
      // marks that changed meanwhile (new comments seen)
      for(const a of there) {
        const now = fresh.get(a.getAttribute('href'));
        if(a.innerHTML !== now.innerHTML) a.replaceChildren(...now.childNodes);
      }
      return true;
    };
    if(kept && keptHolds()) {
      infGrid.replaceChildren(...kept.nodes);
      seen.clear();
      infGrid.querySelectorAll(':scope > a').forEach(a => seen.add(a.getAttribute('href')));
      pages.splice(0, 1, ...kept.pages);
      gaps.push(...kept.gaps);
      shownPage = kept.shown;
      nextUrl = kept.nextUrl;
      prevUrl = kept.prevUrl;
      window.v2Nav.gridBack();
    }
    else alignPage();
    let cols = columns();
    if(kept && kept.cols !== cols) alignPage(); // another window size meanwhile
    v2On(window, 'resize', () => { if(columns() !== cols) { cols = columns(); alignPage(); } });
    const showPage = () => {
      // the page whose tiles reach the upper third of the screen; at the very bottom the last one in view
      const line = window.innerHeight / 3;
      const atBottom = window.innerHeight + window.scrollY >= document.documentElement.scrollHeight - 4;
      let cur = pages[0];
      for(const p of pages) {
        const top = p.el.getBoundingClientRect().top;
        if(top <= line || (atBottom && top < window.innerHeight)) cur = p;
      }
      if(cur === shownPage || onara) return;
      shownPage = cur;
      try { history.replaceState(history.state, '', cur.url); } catch { return; }
      window.v2Nav?.setShown(cur.url);
      const box = document.querySelector('.pagination-wrapper');
      if(box && cur.pager) box.innerHTML = cur.pager;
    };
    let showQueued = false;
    v2On(window, 'scroll', () => {
      if(showQueued) return;
      showQueued = true;
      requestAnimationFrame(() => { showQueued = false; if(infGrid.isConnected) { showPage(); less(); } });
    }, { passive: true });
    // how far down the page in view starts, counted from the grid's start: back / forward opens that
    // page alone, so the kept scroll position is counted from there (<navigation>)
    if(window.v2Page) window.v2Page.gridOffset = () => shownPage.el.getBoundingClientRect().top - infGrid.getBoundingClientRect().top;
    if(window.v2Page) window.v2Page.keepGrid = () => ({ nodes: [...infGrid.childNodes], gaps: [...gaps], pages: [...pages],
      shown: shownPage, nextUrl, prevUrl, cols });
    // a page of the grid: its tiles that aren't there yet, its address and page links
    const loadPage = async url => {
      const res = await fetch(url, { credentials: 'same-origin', headers: { Accept: 'text/html' }, signal: window.v2Page.signal });
      if(!res.ok) throw new Error(res.status);
      const doc = new DOMParser().parseFromString(await res.text(), 'text/html');
      const tiles = document.createDocumentFragment();
      doc.querySelectorAll('.index-container > div.posts > a').forEach(a => {
        const href = a.getAttribute('href');
        if(seen.has(href)) return;
        seen.add(href);
        a.classList.remove('v2-onara-active');
        tiles.appendChild(document.adoptNode(a));
        v2CheckThumb(a);
      });
      const link = dir => {
        const a = doc.querySelector(`.pagination > a.${dir}:not(.disabled)`);
        return a ? new URL(a.getAttribute('href'), url).href : null;
      };
      return { tiles, next: link('next'), prev: link('prev'),
        page: { el: tiles.firstElementChild, url: new URL(url, location.href).href, pager: doc.querySelector('.pagination-wrapper')?.innerHTML || '' } };
    };
    const AHEAD = 800; // px below the screen at which the next page is fetched
    const AHEAD_UP = 1600; // px above it for the previous one: more, the top of the page stops the scrolling
    const near = () => infEnd.getBoundingClientRect().top < window.innerHeight + AHEAD;
    let io = null;
    const more = async () => {
      if(busy || !nextUrl) return;
      busy = true;
      infEnd.classList.add('v2-loading');
      try {
        const got = await loadPage(nextUrl);
        if(!infGrid.isConnected) return; // page left
        infGrid.appendChild(got.tiles);
        if(got.page.el) pages.push(got.page);
        // back to a spot near the end of the page: the rest of the way is only there now
        const below = window.v2Nav?.below() || 0;
        if(below) window.scrollBy({ top: below, behavior: 'instant' });
        nextUrl = got.next;
      } catch(err) {
        if(err && err.name === 'AbortError') return; // page left
        nextUrl = null; // the page links still go on
      } finally {
        busy = false;
        infEnd.classList.remove('v2-loading');
      }
      if(!nextUrl) { io?.disconnect(); infEnd.classList.add('v2-end'); return; }
      // still near the end (tall screen, few tiles): the observer won't fire again by itself
      if(near()) more();
    };
    // the page before the first one loaded, above it; what is on the screen stays where it is
    const less = async () => {
      if(busyUp || !prevUrl || window.scrollY > AHEAD_UP || window.v2Nav?.placing()) return;
      busyUp = true;
      try {
        const got = await loadPage(prevUrl);
        if(!infGrid.isConnected) return; // page left
        if(got.page.el) {
          const keep = pages[0].el;
          const top = keep.getBoundingClientRect().top;
          const from = window.scrollY;
          const n = got.tiles.childElementCount;
          const per = columns();
          infGrid.insertBefore(got.tiles, keep);
          setGaps((((gaps.length - n) % per) + per) % per);
          pages.unshift(got.page);
          // back to a spot where the page started below the screen's top: that part is only there now
          const above = window.scrollY <= 0 ? (window.v2Nav?.above() || 0) : 0;
          // (most browsers did it themselves by now; a needless scrollBy would stop a smooth scroll)
          const by = keep.getBoundingClientRect().top - top - above;
          if(Math.abs(by) >= 1) window.scrollBy({ top: by, behavior: 'instant' });
          window.v2Nav?.moved(window.scrollY - from);
        }
        prevUrl = got.prev;
      } catch(err) {
        if(err && err.name === 'AbortError') return; // page left
        prevUrl = null; // the page links still go on
      } finally {
        busyUp = false;
      }
      less(); // still near the top (few tiles)
    };
    // changed to in place: once <navigation> has set the scroll position; else right away
    v2On(document, 'v2:page', less);
    less();
    if(!nextUrl) infEnd.classList.add('v2-end');
    io = new IntersectionObserver(entries => { if(entries.some(e => e.isIntersecting)) more(); },
      { rootMargin: `0px 0px ${AHEAD}px 0px` });
    io.observe(infEnd);
    window.v2Page.onLeave(() => { io.disconnect(); window.v2Page.gridOffset = window.v2Page.keepGrid = null; });
  }
  // </infinite>

  // <scroller>
  let tts = 0;
  const scroll_treshold = 1;
  const footbar = document.querySelector("div#footbar");
  const navbar = document.querySelector("nav.navbar");
  // Wheel past the bottom / top of a grid turns the page: only with the wheel navigation setting on
  // (see <wheeler>); otherwise the grid scrolls like any page and the page numbers turn it.
  if([...document.querySelectorAll("div.posts")].length === 1 && footbar) {
    v2On(document, "wheel", e => {
      if(!wheelNavOn() || onara) return;
      const main = document.querySelector('#main');
      if(main && Math.ceil(window.innerHeight + window.scrollY) >= main.offsetHeight && e.deltaY > 0) { // down
        // the grid loads on endlessly (<infinite>): no jumping to the next page
        const el = infinite ? null : document.querySelector(".pagination > .next:not(.disabled)");
        if(el) {
          if(tts < scroll_treshold) {
            footbar.classList.add("v2-armed");
            tts++;
          }
          else
            changePage(el);
        }
      }
      else if(window.scrollY <= 0 && e.deltaY < 0) { // up
        const el = infinite ? null : document.querySelector(".pagination > .prev:not(.disabled)");
        if(el) {
          if(tts < scroll_treshold) {
            navbar.classList.add("v2-armed");
            tts++;
          }
          else
            changePage(el);
        }
      }
      else {
        tts = 0;
        footbar.classList.remove("v2-armed");
        navbar.classList.remove("v2-armed");
      }
    });
  }
  // </scroller>

  // <swipe>
  const swipeRT = { xDown: null, yDown: null, xDiff: null, yDiff: null, timeDown: null, startEl: null };
  const swipeOpt = { treshold: 20, timeout: 500 };

  v2On(document, 'touchstart', e => {
    swipeRT.startEl = e.target;
    swipeRT.timeDown = Date.now();
    swipeRT.xDown = e.touches[0].clientX;
    swipeRT.yDown = e.touches[0].clientY;
    swipeRT.xDiff = 0;
    swipeRT.yDiff = 0;
  }, false);

  v2On(document, 'touchmove', e => {
    if(!swipeRT.xDown || !swipeRT.yDown)
      return;
    swipeRT.xDiff = swipeRT.xDown - e.touches[0].clientX;
    swipeRT.yDiff = swipeRT.yDown - e.touches[0].clientY;
  }, false);

  v2On(document, 'touchend', e => {
    if(swipeRT.startEl !== e.target)
      return;
    const timeDiff = Date.now() - swipeRT.timeDown;
    let el;
    if(Math.abs(swipeRT.xDiff) > Math.abs(swipeRT.yDiff)) {
      if(Math.abs(swipeRT.xDiff) > swipeOpt.treshold && timeDiff < swipeOpt.timeout) {
        // an item (its own page or the Onara viewer over a grid): on through the items
        if(document.querySelector('a#next, a#prev'))
          el = document.querySelector(swipeRT.xDiff > 0 ? "a#next:not([href='#'])" : "a#prev:not([href='#'])");
        else if(swipeRT.xDiff > 0) // left
          el = document.querySelector(".pagination > .next:not(.disabled)");
        else // right
          el = document.querySelector(".pagination > .prev:not(.disabled)");
      }
    }
    swipeRT.xDown = null;
    swipeRT.yDown = null;
    swipeRT.timeDown = null;
    if(el)
      changePage(el);
  }, false);
  // </swipe>

  // <visualizer>
  const audioElement = document.querySelector("audio#my-video");
  if(audioElement && window.AudioContext) {
    const canvas = document.createElement("canvas");
    const ctx = canvas.getContext("2d");
    canvas.width = 1920;
    canvas.height = 1080;
    canvas.classList.add("v2-visualizer");

    setTimeout(() => {
      const player = document.querySelector(".v0ck");
      if(player) player.insertAdjacentElement("afterbegin", canvas);
    }, 400);

    let audioCtx, analyser, data;
    const draw = data => {
      data = [ ...data ];
      ctx.clearRect(0, 0, canvas.width, canvas.height);
      ctx.fillStyle = getComputedStyle(document.body).getPropertyValue("--accent");
      data.forEach((value, i) => {
        const percent = value / 256;
        const height = (canvas.height * percent / 2) - 40;
        const offset = canvas.height - height - 1;
        const barWidth = canvas.width / analyser.frequencyBinCount;
        ctx.fillRect(i * barWidth, offset, barWidth, height);
      });
    };
    const loopingFunction = () => {
      requestAnimationFrame(loopingFunction);
      analyser.getByteFrequencyData(data);
      draw(data);
    };
    audioElement.addEventListener('play', () => {
      if(!audioCtx) {
        try {
          audioCtx = new AudioContext();
          analyser = audioCtx.createAnalyser();
          analyser.fftSize = 2048;
          const source = audioCtx.createMediaElementSource(audioElement);
          source.connect(analyser);
          source.connect(audioCtx.destination);
          audioElement._mediaElementSource = source;
          window.f0ckEcho?.feed(audioCtx, source);
          data = new Uint8Array(analyser.frequencyBinCount);
          requestAnimationFrame(loopingFunction);
        } catch(err) {
          return;
        }
      }
      audioCtx.resume();
    });
  }
  // </visualizer>

  // <mediakeys>
  if(video && "mediaSession" in navigator) {
    const playpauseEvent = () => {
      video[video.paused ? 'play' : 'pause']();
      document.querySelector('.v0ck_overlay').classList[video.paused ? 'remove' : 'add']('v0ck_hidden');
    };
    navigator.mediaSession.setActionHandler('play', playpauseEvent);
    navigator.mediaSession.setActionHandler('pause', playpauseEvent);
    navigator.mediaSession.setActionHandler('stop', playpauseEvent);
    navigator.mediaSession.setActionHandler('previoustrack', () => {
      const link = document.querySelector("#prev:not([href='#'])");
      if(link) changePage(link);
    });
    navigator.mediaSession.setActionHandler('nexttrack', () => {
      const link = document.querySelector("#next:not([href='#'])");
      if(link) changePage(link);
    });
  }
  // </mediakeys>

  // <flash> SWFs play in f0ckm's sandboxed Ruffle frame (flash-embed.js)
  const ruffle = document.getElementById('ruffle-container');
  if(ruffle && window.customElements && customElements.get('f0ck-flash')) {
    const player = document.createElement('f0ck-flash');
    ruffle.appendChild(player);
    player.addEventListener('loadedmetadata', () => {
      player.volume = +(localStorage.getItem('volume') ?? 0.5);
    });
    player.load({ url: ruffle.dataset.swf, autoplay: true, background: true }).catch(() => {
      ruffle.textContent = 'SWF playback failed';
    });
  }
  // </flash>

  // <report> the box is a :target modal and a real form; with JavaScript it answers in place
  const reportForm = document.getElementById('v2-report-form');
  if(reportForm) {
    const out = reportForm.querySelector('.v2-report-msg');
    reportForm.addEventListener('submit', async e => {
      e.preventDefault();
      const fd = new FormData(reportForm);
      const body = {
        item_id: fd.get('item_id'),
        reason: fd.get('reason') || '',
        categories: fd.getAll('categories[]'),
        proposed_rating: fd.get('proposed_rating') || undefined,
        'cap-token': fd.get('cap-token') || undefined,
        csrf_token: fd.get('csrf_token')
      };
      const csrf = document.querySelector('meta[name="csrf-token"]')?.content || '';
      try {
        const res = await (await fetch('/api/v2/report', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json', 'X-CSRF-Token': csrf },
          body: JSON.stringify(body)
        })).json();
        out.classList.toggle('error', !res.success);
        out.textContent = res.success ? 'thanks, a mod will look at it' : (res.msg || 'could not send report');
        if(res.success) {
          reportForm.reset();
          setTimeout(() => { if(location.hash === '#report') location.hash = '_'; }, 1500);
        }
        else window.f0ckCapReset?.();
      } catch {
        out.classList.add('error');
        out.textContent = 'could not send report';
      }
    });
  }
  // </report>

  // <soft view switch> filter and mode change the listing in place, without reloading the page.
  // Listings load again (<navigation>); on an item page they only refresh prev/next
  // (the player keeps playing).
  // The links stay plain links without JavaScript (/mode/<n> and /mime?<type>=1&back=… redirect).
  const softSwap = (doc, sels) => sels.forEach(sel => {
    const cur = document.querySelector(sel), next = doc.querySelector(sel);
    if(cur && next) cur.replaceWith(next);
  });
  const fetchDoc = async url => {
    const res = await fetch(url, { credentials: 'same-origin' });
    if(!res.ok) throw new Error(res.status);
    return new DOMParser().parseFromString(await res.text(), 'text/html');
  };
  // a listing: the whole page again (<navigation>)
  const isListing = () => !!document.querySelector('.pagewrapper > #main');
  const isItem = () => !!document.querySelector('.container[data-item-id]');
  const softLoad = (url, push) => window.v2Nav.go(url, push ? {} : { replace: true, keepScroll: true });
  // an item page: the new prev / next (and the menu's marks), loaded ahead again
  const softItem = async doc => {
    softSwap(doc, ['#view-settings', 'a#prev', 'a#next']);
    ['#next', '#prev'].forEach(sel => {
      const n = document.querySelector(sel);
      if(n && window.v2Nav.navigable(n)) window.v2Nav.prefetch(n.href);
    });
  };
  v2On(document, 'click', async e => {
    const a = e.target.closest('#view-settings a[href]');
    if(!a || e.button !== 0 || e.ctrlKey || e.metaKey || e.shiftKey || a.dataset.theme) return;
    const href = a.getAttribute('href');
    const isMode = /^\/mode\/\d$/.test(href);
    const isFilter = !isMode && /^\/mime\?/.test(href);
    if(!isMode && !isFilter) return;
    e.preventDefault();
    if(document.activeElement && document.activeElement.blur) document.activeElement.blur();
    try {
      if(isMode) {
        const res = await fetch(href, { credentials: 'same-origin', headers: { 'X-Requested-With': 'XMLHttpRequest', Accept: 'application/json' } });
        const data = await res.json().catch(() => ({}));
        if(!res.ok || data.success === false) { fe.flash?.(data.msg || 'mode not allowed', 'error'); return; }
        // the listings filter by a `ratings` cookie (left by f0ckm's rating buttons) before the mode;
        // the server drops it only for the plain link
        document.cookie = 'ratings=; path=/; max-age=0; SameSite=Lax';
        // pages loaded ahead (a hovered link to this very page, the item's neighbours) show the old mode
        window.v2Nav.forget();
        if(isListing()) await softLoad(location.href, false);
        else await softItem(await fetchDoc(location.href));
      } else {
        // /mime sets the `mime` cookie and redirects back: to the listing's first page, or to this
        // item (an item page keeps playing, only its neighbours change)
        window.v2Nav.forget();
        if(isItem() && !isListing()) await softItem(await fetchDoc(href));
        else await softLoad(href, true);
      }
    } catch(err) {
      location.href = href;
    }
  });
  // </soft view switch>

  // <frontend hooks> for the shared client (f0ck-core.js / f0ck-frontend.js, views/frontends/README.md)
  const fe = window.f0ckFrontend = window.f0ckFrontend || {};
  const itemBox = document.querySelector('.container[data-item-id]');
  if(itemBox) fe.itemId = itemBox.dataset.itemId;
  // toasts in f0ckv2's #flash colours (showFlash / flashMessage of the shared scripts end up here;
  // comments-shared.js passes true / false for success / error)
  fe.flash = (message, type, link) => {
    if(type === true) type = 'success';
    else if(type === false) type = 'error';
    let box = document.getElementById('v2-toasts');
    if(!box) {
      box = document.createElement('div');
      box.id = 'v2-toasts';
      box.className = 'v2-toasts f0ck-shell-chrome';
      document.body.appendChild(box);
    }
    const el = document.createElement('div');
    const kind = ({ success: 'success', error: 'error', warning: 'warn', warn: 'warn' })[type] || 'info';
    el.className = 'v2-toast v2-toast-' + kind;
    window.f0ckFlashText(el, message, link);
    el.addEventListener('click', ev => { if(ev.target.tagName !== 'A') el.remove(); });
    box.appendChild(el);
    requestAnimationFrame(() => el.classList.add('v2-toast-in'));
    setTimeout(() => {
      el.classList.remove('v2-toast-in');
      setTimeout(() => el.remove(), 300);
    }, kind === 'error' ? 6000 : 3500);
  };
  // the MOTD box (item page, between the player and the metadata)
  // (plain text; `[label](#bad-apple)` becomes the link that starts Bad Apple!!, f0ck-core.js)
  fe.motd = (text) => {
    document.querySelectorAll('.v2-motd').forEach(box => {
      const el = box.querySelector('.v2-motd-text');
      el.textContent = text || '';
      window.f0ckMotdLinks?.(el);
      box.hidden = !String(text || '').trim();
    });
  };
  document.querySelectorAll('.v2-motd-text').forEach(el => window.f0ckMotdLinks?.(el));
  // the shared settings page lists every site theme: keep the ones f0ckv2's CSS has
  const themeSelect = document.getElementById('website_theme_select');
  if(themeSelect && themes.length) {
    [...themeSelect.options].forEach(o => { if(!themes.includes(o.value)) o.remove(); });
    themeSelect.value = document.documentElement.getAttribute('theme');
  }
  // </frontend hooks>

  // <halls> the item's halls box (#halls) and a user's halls page (user-halls.html): plain forms
  // (.v2-hall-form; .v2-live-form elsewhere, the item's info box) that work without JavaScript; here they go through fetch and the page's
  // [data-v2-live] parts are swapped in from a fresh copy of it. data-close: the form's box closes
  // after it worked, data-reset: it's emptied, data-done: the message shown, data-added: the tag that
  // is on the item now (its form becomes a mark).
  const v2Live = async () => {
    const res = await fetch(location.href, { credentials: 'same-origin', headers: { Accept: 'text/html' } });
    if(!res.ok) throw new Error(res.status);
    const doc = new DOMParser().parseFromString(await res.text(), 'text/html');
    document.querySelectorAll('[data-v2-live]').forEach(el => {
      const next = doc.querySelector(`[data-v2-live="${CSS.escape(el.dataset.v2Live)}"]`);
      if(next) el.replaceWith(next);
    });
  };
  v2On(document, 'submit', async e => {
    const form = e.target.closest?.('form.v2-hall-form, form.v2-live-form');
    if(!form || e.defaultPrevented) return;
    e.preventDefault();
    if(form.classList.contains('v2-busy')) return;
    let fd;
    try { fd = new FormData(form, e.submitter || undefined); } catch { fd = new FormData(form); }
    fd.delete('back');
    const multipart = /multipart/i.test(form.getAttribute('enctype') || '');
    const csrf = document.querySelector('meta[name="csrf-token"]')?.content || fd.get('csrf_token') || '';
    form.classList.add('v2-busy');
    try {
      let data = {}, ok = false;
      try {
        const res = await fetch(form.getAttribute('action'), {
          method: 'POST',
          credentials: 'same-origin',
          headers: { Accept: 'application/json', 'X-Requested-With': 'XMLHttpRequest', 'X-CSRF-Token': csrf },
          body: multipart ? fd : new URLSearchParams(fd)
        });
        data = await res.json().catch(() => ({}));
        ok = res.ok && data.success !== false;
      } catch {
        data = { msg: 'network error' };
      }
      if(!ok) {
        fe.flash(data.msg || data.message || 'that did not work', 'error');
        return;
      }
      fe.flash(form.dataset.done || data.msg || 'done', 'success');
      if(form.hasAttribute('data-reset')) form.reset();
      if(data.tags) document.dispatchEvent(new CustomEvent('v2:tags', { detail: data.tags }));
      if(form.dataset.added) {
        const mark = document.createElement('span');
        mark.className = 'badge badge-dark';
        mark.textContent = '\u2713 ' + form.dataset.added;
        form.replaceWith(mark);
      }
      if(form.hasAttribute('data-close') && location.hash && location.hash !== '#_') location.replace('#_');
      await v2Live().catch(() => {});
    } finally {
      form.classList.remove('v2-busy');
    }
  });
  // a picked picture uploads right away (the upload button is for visitors without JavaScript)
  v2On(document, 'change', e => {
    const input = e.target.closest?.('input[type="file"][data-v2-autosubmit]');
    if(input && input.files && input.files.length) input.form?.requestSubmit();
  });
  // </halls>

  // <info> tag suggestions (info box → #meta): the server reads the file's metadata for the page's
  // ?meta=1 render (without JavaScript the link loads it); here the box opens at once and is filled
  // from that render. Its contents are swapped, not the box, so it stays :target.
  v2On(document, 'click', async e => {
    const a = e.target.closest?.('a[data-v2-meta]');
    const box = document.querySelector('#meta > .v2-modal-box');
    if(!a || !box || e.button !== 0 || e.ctrlKey || e.metaKey || e.shiftKey || e.altKey) return;
    e.preventDefault();
    location.hash = 'meta';
    try {
      const u = new URL(a.href, location.href);
      u.hash = '';
      // X-Purpose: prefetch: not a view of the upload (routes/index.rs)
      const res = await fetch(u.href, { credentials: 'same-origin', cache: 'no-store', headers: { Accept: 'text/html', 'X-Purpose': 'prefetch' } });
      if(!res.ok) throw new Error(`HTTP ${res.status}`);
      const next = new DOMParser().parseFromString(await res.text(), 'text/html').querySelector('#meta > .v2-modal-box');
      if(next) box.replaceChildren(...next.childNodes);
    } catch(err) {
      fe.flash(`could not read the metadata: ${err.message}`, 'error');
    }
  }, true);
  // Escape closes an open box
  v2On(document, 'keydown', e => {
    if(e.key !== 'Escape' || e.defaultPrevented || !document.querySelector('.v2-modal:target')) return;
    e.preventDefault();
    location.hash = '_';
  });
  // </info>

  // <onara> Escape closes the viewer (an open report / delete box first); the item's thumbnail
  // behind it is scrolled into view
  if(onara) {
    const active = document.querySelector('div.posts > a.v2-onara-active');
    if(active) active.scrollIntoView({ block: 'center' });
    v2On(document, 'keydown', e => {
      if(e.key !== 'Escape' || isTyping(e) || e.defaultPrevented) return;
      if(location.hash && location.hash !== '#_' && document.querySelector(`.v2-modal#${CSS.escape(location.hash.slice(1))}`)) return;
      e.preventDefault();
      window.v2Nav.go(onara.dataset.close || '/');
    });
  }
  // </onara>

  // <timeago> click toggles relative / full date
  document.querySelectorAll("time.timeago[data-full]").forEach(t => {
    t.addEventListener("click", () => {
      const full = t.dataset.full, rel = t.dataset.rel || t.textContent;
      t.dataset.rel = rel;
      t.textContent = t.textContent === rel ? new Date(full).toLocaleString() : rel;
    });
  });
  // </timeago>

  // <comments> the item's comments are the shared part (snippets/comments.html): comments-shared.js
  // (snippets/footer.html) sets them up, for a page swapped in too (after the player above, which
  // danmaku flies over); the danmaku of the page we leave goes with it
  window.f0ckComments?.init();
  window.v2Page.onLeave(() => {
    if(window.danmakuInstance) { window.danmakuInstance.destroy(); window.danmakuInstance = null; }
  });
  // a user's comments page (comments_user.html): texts rendered on the server, custom emojis :name:
  // become pictures here (text nodes only, so links and attributes stay as they are)
  const v2Bodies = [...document.querySelectorAll('.v2-comments-page .v2-comment-html')].filter(b => /:[a-z0-9_-]+:/.test(b.textContent));
  if(v2Bodies.length && window.f0ckLoadEmojis) window.f0ckLoadEmojis().then(map => {
    if(!map) return;
    v2Bodies.forEach(body => {
      const walker = document.createTreeWalker(body, NodeFilter.SHOW_TEXT);
      const nodes = [];
      while(walker.nextNode()) if(/:[a-z0-9_-]+:/.test(walker.currentNode.nodeValue)) nodes.push(walker.currentNode);
      nodes.forEach(node => {
        const parts = node.nodeValue.split(/(:[a-z0-9_-]+:)/);
        if(!parts.some(p => /^:.+:$/.test(p) && map[p.slice(1, -1)])) return;
        node.replaceWith(...parts.map(p => {
          const url = /^:.+:$/.test(p) && map[p.slice(1, -1)];
          if(!url) return p;
          const img = document.createElement('img');
          img.className = 'f0ck-emoji';
          img.src = url;
          img.alt = img.title = p;
          img.loading = 'lazy';
          return img;
        }));
      });
    });
  }).catch(() => {});
  // </comments>

  // item page: the neighbours load in the background, like f0ckm (600 ms after the page shows)
  if(itemBox) {
    const t = setTimeout(() => ['#next', '#prev'].forEach(sel => {
      const a = document.querySelector(sel);
      if(a && window.v2Nav?.navigable(a)) window.v2Nav.prefetch(a.href);
    }), 600);
    window.v2Page.onLeave(() => clearTimeout(t));
  }
});

// <navigation> pages change without reloading, like f0ckm: links and GET forms fetch the page and swap
// the page part of <body> (everything before #footer-data: navbar, content, the page data
// #f0ckv2-data), for f0ckv2's own pages and the shared pages in its shell (settings, messages,
// admin, mod, ...). The page's own scripts run first (libraries like Cap, danmaku, flash-embed once;
// data-v2-page scripts, /s/js/views/* and everything of a shared page every time), then the setups
// of the scripts that stay (v2Page.onPage), then the footer extras of a shared page. Stylesheets of
// <head> follow the page (f0ck-shell.css, f0ckv2-shell.css): F0ckPageSwap, f0ck-core.js.
// A full load instead for: login / logout / register (the session changes), another frontend,
// files, the upload page, a page that isn't f0ckv2's or a failed request.
// Without JavaScript all of this is plain links and forms.
(() => {
  const html = document.documentElement;
  // (and never loaded ahead: /mode/N, /tfull/ and /theme/ change a setting on a plain GET)
  const FULL_LOAD = /^\/(?:logout|login|register|frontend\/|theme\/|mode\/|tfull\/|api\/|ajax\/|s\/|b\/|t\/|c\/|a\/|upload\/?$|mime(?:\/|$))/;
  const pathKey = href => { const u = new URL(href, location.href); return u.pathname + u.search; };
  let shownPath = pathKey(location.href);
  const readData = (doc = document) => {
    try { return JSON.parse(doc.getElementById('f0ckv2-data')?.textContent || 'null'); } catch { return null; }
  };

  const navigable = a => {
    if(!a || !a.href) return false;
    if(a.target && a.target !== '_self') return false;
    if(a.hasAttribute('download') || a.closest('[data-no-ajax]')) return false;
    if(a.matches('.navbar [data-toggle="dropdown"]')) return false; // opens its menu
    const raw = a.getAttribute('href') || '';
    if(!raw || raw.startsWith('#') || /^(javascript|mailto|tel):/i.test(raw)) return false;
    let u;
    try { u = new URL(a.href, location.href); } catch { return false; }
    if(u.origin !== location.origin) return false;
    if(u.hash && pathKey(u.href) === pathKey(location.href)) return false; // a jump within the page
    if(FULL_LOAD.test(u.pathname)) return false;
    if(/\.[a-z0-9]{2,5}$/i.test(u.pathname)) return false; // files
    return true;
  };

  // ── fetched pages, kept briefly (prefetched neighbours, hovered links). Keyed by URL and the page
  // they are asked from (/random picks its context from the Referer); any POST/PUT/DELETE empties it.
  const prefetched = new Map();
  const TTL = 60000;
  const cacheKey = url => new URL(url, location.href).href + ' ' + location.href;
  const fetchPage = (url, { signal, prefetch = false } = {}) => {
    const headers = { Accept: 'text/html' };
    if(prefetch) Object.assign(headers, { 'X-Purpose': 'prefetch', Purpose: 'prefetch' });
    return fetch(url, { credentials: 'same-origin', headers, signal, priority: prefetch ? 'low' : 'high' }).then(async res => {
      if(!/text\/html/i.test(res.headers.get('content-type') || '')) return null;
      return { url: res.url || new URL(url, location.href).href, html: await res.text(), prefetched: prefetch };
    });
  };
  const prefetch = url => {
    const key = cacheKey(url);
    const hit = prefetched.get(key);
    if(hit && Date.now() - hit.at < TTL) return;
    prefetched.set(key, { at: Date.now(), page: fetchPage(url, { prefetch: true }).catch(() => null) });
    if(prefetched.size > 12) prefetched.delete(prefetched.keys().next().value);
  };
  const takePrefetched = url => {
    const key = cacheKey(url);
    const hit = prefetched.get(key);
    prefetched.delete(key);
    // (a stuck one must not hold up the step: null, and the page is asked for again)
    return hit && Date.now() - hit.at < TTL ? Promise.race([hit.page, new Promise(r => { setTimeout(r, 600, null); })]) : null;
  };
  // a change sent to the server makes kept pages stale
  const nativeFetch = window.fetch.bind(window);
  window.fetch = (input, init) => {
    const method = String((init && init.method) || (input instanceof Request ? input.method : 'GET')).toUpperCase();
    if(method !== 'GET' && method !== 'HEAD') prefetched.clear();
    return nativeFetch(input, init);
  };

  // excluded tags changed (f0ck-core.js f0ckSyncExcluded): the kept pages and this item's arrows
  // were picked with the old filter; take fresh ones from the page as the server has it now
  document.addEventListener('f0ck:excludedTags', async () => {
    prefetched.clear();
    grids.clear();
    if(!document.querySelector('#prev, #next')) return;
    const at = location.href;
    const page = await fetchPage(at, { prefetch: true }).catch(() => null);
    if(!page || location.href !== at) return;
    const doc = new DOMParser().parseFromString(page.html, 'text/html');
    ['#prev', '#next'].forEach(sel => {
      const cur = document.querySelector(sel), fresh = doc.querySelector(sel);
      if(!cur || !fresh) return;
      [...cur.attributes].forEach(a => { if(!fresh.hasAttribute(a.name)) cur.removeAttribute(a.name); });
      [...fresh.attributes].forEach(a => cur.setAttribute(a.name, a.value));
      if(navigable(cur)) prefetch(cur.href);
    });
  });

  // hovering a link for a moment loads its page already
  let hoverTimer = null;
  window.addEventListener('mouseover', e => {
    const a = e.target.closest?.('a[href]');
    if(!a || a === e.relatedTarget?.closest?.('a[href]')) return;
    clearTimeout(hoverTimer);
    if(navigable(a)) hoverTimer = setTimeout(() => prefetch(a.href), 120);
  });
  window.addEventListener('mouseout', e => {
    const a = e.target.closest?.('a[href]');
    if(a && !a.contains(e.relatedTarget)) clearTimeout(hoverTimer);
  });
  window.addEventListener('touchstart', e => {
    const a = e.target.closest?.('a[href]');
    if(navigable(a)) prefetch(a.href);
  }, { passive: true });

  // the navbar pulses (.pbwork, f0ck.css) while a page takes a moment
  let barTimer = null;
  const loading = onOff => {
    clearTimeout(barTimer);
    if(onOff) barTimer = setTimeout(() => document.querySelector('nav.navbar')?.classList.add('pbwork'), 150);
    else document.querySelector('nav.navbar')?.classList.remove('pbwork');
  };

  // one of f0ckv2's pages (its own or a shared one in its shell), for the same visitor
  const isOwnPage = doc => {
    const next = readData(doc), cur = readData() || {};
    return !!(next && doc.getElementById('footer-data') && (next.user || '') === (cur.user || ''));
  };

  // the page part of <body>: the nodes before #footer-data
  const swapBody = doc => {
    const anchor = document.getElementById('footer-data');
    const nextAnchor = doc.getElementById('footer-data');
    const old = [];
    for(const n of document.body.childNodes) { if(n === anchor) break; old.push(n); }
    // media of the page we leave stop (and stop downloading)
    old.forEach(n => n.querySelectorAll?.('video, audio').forEach(m => {
      try { m.pause(); m.removeAttribute('src'); m.querySelectorAll('source').forEach(x => x.remove()); m.load(); } catch { /* gone */ }
    }));
    const frag = document.createDocumentFragment();
    for(const n of [...doc.body.childNodes]) { if(n === nextAnchor) break; frag.appendChild(document.adoptNode(n)); }
    const scripts = [...frag.querySelectorAll('script')];
    // its videos and audio tried to load in the fetched document, where they can't (no window:
    // Chromium rejects them, "Media load rejected by URL safety check", without a console error) if
    // that happened before they moved, as while the new page's stylesheets load: they load again here
    const media = [...frag.querySelectorAll('video, audio')];
    old.forEach(n => n.remove());
    anchor.before(frag);
    media.forEach(m => { if(m.getAttribute('src') || m.querySelector('source')) { try { m.load(); } catch { /* gone */ } } });
    [...document.body.attributes].forEach(a => document.body.removeAttribute(a.name));
    [...doc.body.attributes].forEach(a => document.body.setAttribute(a.name, a.value));
    ['v2-onara-open', 'f0ck-shell'].forEach(c => html.classList.toggle(c, doc.documentElement.classList.contains(c)));
    document.title = doc.title;
    const desc = doc.querySelector('meta[name="description"]');
    if(desc) document.querySelector('meta[name="description"]')?.setAttribute('content', desc.getAttribute('content') || '');
    return scripts;
  };

  let seq = 0;
  let abort = null;
  // the go() whose page is shown but whose scroll position isn't set yet (0: none); one overtaken by
  // another page must not scroll that one
  let placing = 0;
  let above = 0; // px of the restored position that lie above the page (the grid's previous page)
  let below = null; // { at, px }: scrolled to `at`, the page's end; the restored position is px further
  // grids left for another page, by the number in their history entry (v2Grid): back / forward puts
  // them back whole (<infinite>). The last few only.
  const grids = new Map();
  let gridBack = false; // the page being shown got its grid back
  let dropable = false; // a page is loading and nothing of it is shown yet (f0ckSkim)
  // opts: replace (no new history entry), pop (back / forward: scroll restored), keepScroll
  const go = async (url, opts = {}) => {
    const swap = window.F0ckPageSwap;
    if(!swap) { location.assign(url); return; }
    const target = new URL(url, location.href);
    const mine = ++seq;
    dropable = !opts.pop && !opts.replace;
    abort?.abort();
    abort = new AbortController();
    loading(true);
    let page = null;
    try {
      page = await (takePrefetched(target.href) || null);
      if(!page) page = await fetchPage(target.href, { signal: abort.signal });
    } catch(err) {
      if(err && err.name === 'AbortError') return;
      page = null;
    }
    if(mine !== seq) return;
    loading(false);
    const doc = page && new DOMParser().parseFromString(page.html, 'text/html');
    if(!doc || !isOwnPage(doc)) { location.assign(page ? page.url : target.href); return; }
    // the new page's stylesheets first (a shared page: f0ck-shell.css, f0ckv2-shell.css)
    const dropStyles = await swap.styles(doc, 'footer-data');
    if(mine !== seq) return;
    dropable = false;

    if(!opts.pop) {
      const grid = window.v2Page.keepGrid?.();
      let gridNo = null;
      if(grid) {
        // (not counted up: after a reload the old entries must not find another grid)
        gridNo = `${Date.now()}-${Math.random()}`;
        grids.set(gridNo, grid);
        if(grids.size > 5) grids.delete(grids.keys().next().value);
      }
      try { history.replaceState({ ...(history.state || {}), v2Grid: gridNo, v2Scroll: window.scrollY - (window.v2Page.gridOffset?.() || 0) }, ''); } catch { /* ignore */ }
    }
    if('scrollRestoration' in history) history.scrollRestoration = 'manual';
    const final = new URL(page.url);
    if(!final.hash && target.hash) final.hash = target.hash;
    window.v2Page.leave();
    const scripts = swapBody(doc);
    dropStyles();
    if(opts.replace) history.replaceState({ v2: 1 }, '', final.href);
    else if(!opts.pop) history.pushState({ v2: 1 }, '', final.href);
    shownPath = pathKey(location.href);
    // the same order as a full load: the page's scripts (flash-embed.js, danmaku.js) first,
    // then the setups of the scripts at the end of the page (f0ck.js starts the player, the Flash frame)
    placing = mine;
    await swap.scripts(scripts);
    if(placing !== mine) return; // another page took its place meanwhile and sets itself up
    gridBack = false;
    window.v2Page.show();
    await swap.tail(doc, 'footer-data');
    swap.shown();
    if(placing !== mine) return;
    // a prefetched item page didn't mark its notifications read (the server skips that for prefetches)
    const data = readData() || {};
    if(page.prefetched && data.itemId && data.loggedIn) {
      fetch(`/api/notifications/item/${data.itemId}/read`, { method: 'POST', credentials: 'same-origin', headers: { 'X-CSRF-Token': document.querySelector('meta[name="csrf-token"]')?.content || '' } })
        .then(() => window.f0ckFrontend?.notify?.()).catch(() => {});
    }
    // (counted from the page in view: a grid that is back whole has the pages before it, too)
    const kept = opts.pop ? history.state?.v2Scroll : null;
    const saved = typeof kept === 'number' && gridBack ? kept + (window.v2Page.gridOffset?.() || 0) : kept;
    const hashEl = final.hash.length > 1 ? document.getElementById(decodeURIComponent(final.hash.slice(1))) : null;
    if(typeof saved === 'number') window.scrollTo(0, saved);
    else if(hashEl) hashEl.scrollIntoView();
    else if(!opts.keepScroll) window.scrollTo(0, 0);
    above = typeof saved === 'number' ? Math.max(0, -saved) : 0;
    below = typeof saved === 'number' && saved - window.scrollY >= 1 ? { at: window.scrollY, px: saved - window.scrollY } : null;
    placing = 0;
    document.dispatchEvent(new CustomEvent('v2:page', { detail: { url: location.href } }));
    window.f0ckSkim?.ready();
  };
  // Skipping fast with next / prev (f0ck-core.js): only the item stopped on is loaded
  window.f0ckSkimHost = {
    busy: () => dropable,
    cancel: () => { seq++; dropable = false; abort?.abort(); loading(false); },
    go: url => go(url),
  };

  window.v2Nav = { go, reload: () => go(location.href, { replace: true, keepScroll: true }), navigable, prefetch, placing: () => placing !== 0,
    above: () => { const px = above; above = 0; return px; },
    // (not when the visitor scrolled on meanwhile)
    below: () => { const b = below; below = null; return b && Math.abs(window.scrollY - b.at) < 2 ? b.px : 0; },
    // a page put above moved the scroll position by px
    moved: px => { if(below) below.at += px; },
    // the grid kept for the history entry shown now, once
    takeGrid: () => { const no = history.state?.v2Grid; const g = no && grids.get(no); grids.delete(no); return g || null; },
    gridBack: () => { gridBack = true; },
    // a setting changed by a plain GET (/mode/N): the kept pages are stale
    forget: () => { prefetched.clear(); grids.clear(); },
    // the address was changed in place (the endless grid shows another page's number): back / forward
    // compare against it
    setShown: href => { shownPath = pathKey(href); } };

  window.addEventListener('click', e => {
    if(e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    const a = e.target.closest?.('a[href]');
    if(!navigable(a)) return;
    e.preventDefault();
    go(a.href);
  });
  window.addEventListener('submit', e => {
    const f = e.target;
    if(e.defaultPrevented || !(f instanceof HTMLFormElement)) return;
    if((f.getAttribute('method') || 'get').toLowerCase() !== 'get' || (f.target && f.target !== '_self')) return;
    const u = new URL(f.action || location.href, location.href);
    if(u.origin !== location.origin || FULL_LOAD.test(u.pathname)) return;
    let fd;
    try { fd = new FormData(f, e.submitter || undefined); } catch { fd = new FormData(f); }
    u.search = new URLSearchParams(fd).toString();
    e.preventDefault();
    go(u.href);
  });
  window.addEventListener('popstate', () => {
    if(pathKey(location.href) === shownPath) return; // only the #hash changed
    if(window.f0ckPageMoves?.(location.pathname)) return; // the messages page changes itself
    go(location.href, { pop: true });
  });
})();
// </navigation>

