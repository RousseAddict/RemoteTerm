// LEGACY(ios12): the whole file. Polyfills for the oldest WebKit the page supports: iOS 12.2+ (Safari 12.1), i.e. the iPhone 5s
// app (ios/). Each one is skipped when the browser has the feature, so modern browsers pay nothing.
// Syntax is ES2017 at most, like everything served (checked by safari12-check.mjs).
'use strict';
(function () {
  function define(proto, name, fn) {
    if (!(name in proto)) Object.defineProperty(proto, name, { value: fn, writable: true, configurable: true });
  }

  // xterm.js 6's DOM renderer redraws every row with it (Safari 14).
  define(Element.prototype, 'replaceChildren', function () {
    while (this.lastChild) this.removeChild(this.lastChild);
    this.append.apply(this, arguments);
  });

  // MediaQueryList became an EventTarget in Safari 14; before, only addListener existed.
  const mql = Object.getPrototypeOf(window.matchMedia('all'));
  define(mql, 'addEventListener', function (type, fn) { if (type === 'change') this.addListener(fn); });
  define(mql, 'removeEventListener', function (type, fn) { if (type === 'change') this.removeListener(fn); });

  // xterm.js keeps a cache of window objects in WeakRefs (Safari 14.1). A strong reference is
  // enough: the page has one window and never lets it go.
  if (typeof window.WeakRef !== 'function') {
    window.WeakRef = function WeakRef(target) { this._target = target; };
    window.WeakRef.prototype.deref = function () { return this._target; };
  }

  // Safari 13.
  if (!Promise.allSettled) {
    Promise.allSettled = function (items) {
      return Promise.all(Array.from(items, function (p) {
        return Promise.resolve(p).then(
          function (value) { return { status: 'fulfilled', value: value }; },
          function (reason) { return { status: 'rejected', reason: reason }; });
      }));
    };
  }
  define(String.prototype, 'matchAll', function (re) {
    const r = new RegExp(re.source, re.flags.indexOf('g') < 0 ? re.flags + 'g' : re.flags);
    const s = String(this);
    const found = [];
    let m;
    while ((m = r.exec(s)) !== null) {
      found.push(m);
      if (m[0] === '') r.lastIndex++;
    }
    return found[Symbol.iterator]();
  });

  // Flexbox `gap` arrived in Safari 14.1 (grid gap is older, so @supports can't tell). Without it
  // every button row is glued together: rebuild the spacing with margins, from the page's own
  // rules. The generated sheet goes *before* the page's CSS, so an authored margin on a child
  // (e.g. `margin-left: auto` to push it right) still wins a tie.
  function flexGapWorks() {
    const box = document.createElement('div');
    box.style.cssText = 'display:flex;flex-direction:column;row-gap:1px;position:absolute;visibility:hidden';
    box.appendChild(document.createElement('div'));
    box.appendChild(document.createElement('div'));
    document.documentElement.appendChild(box);
    const works = box.scrollHeight === 1;
    box.parentNode.removeChild(box);
    return works;
  }
  function gapRules(rules, out) {
    for (let i = 0; i < rules.length; i++) {
      const r = rules[i];
      if (r.cssRules && r.media) {
        const inner = [];
        gapRules(r.cssRules, inner);
        if (inner.length) out.push('@media ' + r.media.mediaText + '{' + inner.join('') + '}');
        continue;
      }
      const st = r.style;
      if (!st || (st.display !== 'flex' && st.display !== 'inline-flex')) continue;
      const col = st.columnGap && st.columnGap !== 'normal' ? st.columnGap : '';
      const row = st.rowGap && st.rowGap !== 'normal' ? st.rowGap : '';
      if (!col && !row) continue;
      const column = st.flexDirection === 'column' || st.flexDirection === 'column-reverse';
      const wrap = st.flexWrap === 'wrap';
      const decl = wrap ? 'margin-right:' + (col || '0') + ';margin-bottom:' + (row || '0')
        : column ? 'margin-top:' + (row || '0') : 'margin-left:' + (col || '0');
      const sel = r.selectorText.split(',').map(function (s) { return s.trim() + (wrap ? '>*' : '>*+*'); });
      out.push(sel.join(',') + '{' + decl + '}');
    }
  }
  if (!flexGapWorks()) {
    const out = [];
    for (let i = 0; i < document.styleSheets.length; i++) {
      try { gapRules(document.styleSheets[i].cssRules, out); } catch (e) { /* not readable */ }
    }
    const style = document.createElement('style');
    style.textContent = out.join('\n');
    const first = document.querySelector('link[rel=stylesheet], style');
    document.head.insertBefore(style, first);
  }
})();
