(function () {
  'use strict';
  // ADR 0011 section 4, "Injections": runs at the start of every new document, so a violation on a page
  // that is then navigated away from is still reported (through the binding, to the harness).
  var report = globalThis.__wlReport;
  var stringify = JSON.stringify;
  var apply = Reflect.apply;
  var G = globalThis;
  function emit(o) {
    try { apply(report, G, [stringify(o)]); } catch (err) { /* nothing left to tell */ }
  }

  // A CSP violation. The listener is on `window` in the capture phase and is registered first, at document
  // start: the event path runs window, then document, then the target, so a page's capture listener on
  // `window` or `document` is registered after this one and cannot stop the event before it is seen.
  G.addEventListener('securitypolicyviolation', function (e) {
    emit({ k: 'csp', d: String(e.violatedDirective), u: String(e.blockedURI) });
  }, true);

  // Speculative network that interception, the CSP and the WebSocket log do not see: a link that asks the
  // browser to connect to or fetch from another origin (preconnect, dns-prefetch, prefetch, preload,
  // modulepreload, prerender). Any such link whose target is outside the page's own origin is reported,
  // however it gets into the document: parsed from markup, created by script, or changed afterwards.
  var RELS = ['preconnect', 'dns-prefetch', 'prefetch', 'preload', 'modulepreload', 'prerender'];
  var URLCtor = G.URL;
  var getAttribute = Element.prototype.getAttribute;
  var querySelectorAll = Document.prototype.querySelectorAll;
  var seen = [];

  function isSpace(c) { return c === ' ' || c === '\t' || c === '\n' || c === '\r' || c === '\f'; }
  function relTokens(rel) {
    var out = [];
    var cur = '';
    for (var i = 0; i < rel.length; i++) {
      if (isSpace(rel[i])) { if (cur !== '') { out[out.length] = cur.toLowerCase(); cur = ''; } } else { cur += rel[i]; }
    }
    if (cur !== '') { out[out.length] = cur.toLowerCase(); }
    return out;
  }
  function speculative(rel) {
    var t = relTokens(rel);
    for (var i = 0; i < t.length; i++) {
      for (var j = 0; j < RELS.length; j++) { if (t[i] === RELS[j]) { return RELS[j]; } }
    }
    return null;
  }
  function own(href) {
    try {
      var u = new URLCtor(href, document.baseURI);
      return u.origin === G.origin;
    } catch (err) { return false; }
  }
  function check(el) {
    if (!el || el.localName !== 'link') { return; }
    var rel = apply(getAttribute, el, ['rel']);
    var href = apply(getAttribute, el, ['href']);
    if (typeof rel !== 'string' || typeof href !== 'string') { return; }
    var which = speculative(rel);
    if (which === null || own(href)) { return; }
    var key = which + ' ' + href;
    for (var i = 0; i < seen.length; i++) { if (seen[i] === key) { return; } }
    seen[seen.length] = key;
    emit({ k: 'link', r: which, u: href });
  }
  function scan(node) {
    if (!node || node.nodeType !== 1) { return; }
    check(node);
    var all = apply(querySelectorAll, node.ownerDocument || document, ['link']);
    for (var i = 0; i < all.length; i++) { check(all[i]); }
  }
  function scanAll() {
    var all = apply(querySelectorAll, document, ['link']);
    for (var i = 0; i < all.length; i++) { check(all[i]); }
  }

  // Started at document start: sees parser-inserted links as they arrive and every later insertion and
  // `rel`/`href` change (a setter, `setAttribute`, `relList.add` all end as an attribute change).
  try {
    new MutationObserver(function (records) {
      for (var i = 0; i < records.length; i++) {
        var r = records[i];
        if (r.type === 'attributes') { check(r.target); }
        for (var j = 0; j < r.addedNodes.length; j++) { scan(r.addedNodes[j]); }
      }
      scanAll();
    }).observe(document, { childList: true, subtree: true, attributes: true, attributeFilter: ['rel', 'href'] });
  } catch (err) { emit({ k: 'link', r: 'observer', u: String(err) }); }

  // The wrapped setters check at the moment of the assignment, before the next microtask, for a link that
  // is already in the document.
  function wrap(name) {
    var d = Object.getOwnPropertyDescriptor(HTMLLinkElement.prototype, name);
    if (!d || typeof d.set !== 'function') { return; }
    var orig = d.set;
    Object.defineProperty(HTMLLinkElement.prototype, name, {
      get: d.get, enumerable: d.enumerable, configurable: true,
      set: function (v) { apply(orig, this, [v]); if (this.isConnected) { check(this); } }
    });
  }
  wrap('rel');
  wrap('href');

  // A second look when the document has been parsed, and when it has loaded.
  document.addEventListener('DOMContentLoaded', scanAll, true);
  G.addEventListener('load', scanAll, true);
})();
