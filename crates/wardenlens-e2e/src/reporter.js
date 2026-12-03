(function () {
  'use strict';
  // ADR 0011 section 4, "Injections": runs at the start of every new document (and, by `runImmediately`, in
  // the first document of a target that is paused with one), so a violation on a page that is then navigated
  // away from is still reported (through the binding, to the harness).
  //
  // The page is hostile: it can replace Object.prototype.toJSON, JSON.stringify, String.prototype methods,
  // and the getters of events, nodes and URLs. So everything this script uses is captured **now**, before
  // any page script runs, and every payload is built by hand from strings, never by serialising an object
  // that inherits from Object.prototype. If anything fails, a fixed fallback payload is sent: a report that
  // could not be made is itself a violation, never silence.
  var G = globalThis;
  var report = G.__wlReport;
  var apply = Reflect.apply;
  var gopd = Object.getOwnPropertyDescriptor;
  var Str = String;
  var quote = JSON.stringify;           // only ever called with a string primitive: no toJSON lookup
  var lowerCase = String.prototype.toLowerCase;
  var URLCtor = G.URL;
  var MutationObserverCtor = G.MutationObserver;
  var getAttribute = Element.prototype.getAttribute;
  var querySelectorAll = Document.prototype.querySelectorAll;
  var defineProperty = Object.defineProperty;
  var create = Object.create;
  var pageOrigin = Str(G.origin);       // the page's own origin, captured at document start

  function getter(proto, name) {
    var d = gopd(proto, name);
    return d && d.get;
  }
  function read(g, obj) { return apply(g, obj, []); }
  var gViolated = getter(SecurityPolicyViolationEvent.prototype, 'violatedDirective');
  var gBlocked = getter(SecurityPolicyViolationEvent.prototype, 'blockedURI');
  var gLocalName = getter(Element.prototype, 'localName');
  var gNodeType = getter(Node.prototype, 'nodeType');
  var gOwnerDocument = getter(Node.prototype, 'ownerDocument');
  var gBaseURI = getter(Node.prototype, 'baseURI');
  var gOrigin = getter(URLCtor.prototype, 'origin');
  var gType = getter(MutationRecord.prototype, 'type');
  var gTarget = getter(MutationRecord.prototype, 'target');
  var gAdded = getter(MutationRecord.prototype, 'addedNodes');
  var gAttrName = getter(MutationRecord.prototype, 'attributeName');
  var gOldValue = getter(MutationRecord.prototype, 'oldValue');
  var gListLength = getter(NodeList.prototype, 'length');

  function lower(s) { return apply(lowerCase, s, []); }
  function emitRaw(payload) {
    try { apply(report, G, [payload]); } catch (err) { /* the binding is gone: nothing left to tell */ }
  }
  var FALLBACK = '{"k":"report-failed"}';
  // `emitFields(kind, [name, value, ...])` builds {"k":kind,"name":value,...} from strings only.
  function emitFields(kind, pairs) {
    var out;
    try {
      out = '{"k":' + quote(kind);
      for (var i = 0; i < pairs.length; i += 2) {
        out += ',' + quote(pairs[i]) + ':' + quote(Str(pairs[i + 1]));
      }
      out += '}';
    } catch (err) {
      out = FALLBACK;
    }
    emitRaw(out);
  }
  function listAt(list, i) { return list[i]; }

  // A CSP violation. The listener is on `window` in the capture phase and is registered first, at document
  // start: a page's capture listener on `window` or `document` is registered after this one and cannot stop
  // the event before it is seen. The values come from the intrinsic getters, which the page cannot replace
  // for this script; the CDP side (`Audits`) reports the same violations independently of this script.
  try {
    G.addEventListener('securitypolicyviolation', function (e) {
      var d;
      var u;
      try { d = read(gViolated, e); u = read(gBlocked, e); } catch (err) { emitRaw(FALLBACK); return; }
      emitFields('csp', ['d', d, 'u', u]);
    }, true);
  } catch (err) { emitRaw(FALLBACK); }

  // Speculative network that interception, the CSP and the WebSocket log do not see: a link that asks the
  // browser to connect to or fetch from another origin (preconnect, dns-prefetch, prefetch, preload,
  // modulepreload, prerender). Any such link whose target is outside the page's own origin is reported,
  // however it gets into the document. Best effort: the control is the profile's network prediction
  // preference (ADR 0011 M34); this is the signal that fails the test.
  var RELS = ['preconnect', 'dns-prefetch', 'prefetch', 'preload', 'modulepreload', 'prerender'];
  // Arrays this script fills are filled with `defineProperty`, never by assignment: a page can put an index
  // accessor on Array.prototype (a setter that swallows the assignment, a getter that answers for it).
  // Every descriptor is null-prototyped: an object literal would inherit a page-defined
  // `Object.prototype.get` (or `set`) and `defineProperty` would throw.
  function desc(value, writable, enumerable, configurable) {
    var d = create(null);
    d.value = value; d.writable = writable; d.enumerable = enumerable; d.configurable = configurable;
    return d;
  }
  function accessor(get, set, enumerable) {
    var d = create(null);
    d.get = get; d.set = set; d.enumerable = enumerable; d.configurable = true;
    return d;
  }
  function setp(a, k, v) {
    defineProperty(a, k, desc(v, true, true, true));
  }
  var seen = [];

  function isSpace(c) { return c === ' ' || c === '\t' || c === '\n' || c === '\r' || c === '\f'; }
  function speculative(rel) {
    var cur = '';
    var n = rel.length;
    for (var i = 0; i <= n; i++) {
      if (i === n || isSpace(rel[i])) {
        if (cur !== '') {
          var t = lower(cur);
          for (var j = 0; j < RELS.length; j++) { if (t === RELS[j]) { return RELS[j]; } }
          cur = '';
        }
      } else { cur += rel[i]; }
    }
    return null;
  }
  function own(el, href) {
    try {
      var u = new URLCtor(href, read(gBaseURI, el));
      return Str(read(gOrigin, u)) === pageOrigin;
    } catch (err) { return false; }
  }
  // `rel` and `href` as they are now or as they were (an old value the page has since changed).
  function checkValues(el, rel, href) {
    if (typeof rel !== 'string' || typeof href !== 'string') { return; }
    var which = speculative(rel);
    if (which === null || own(el, href)) { return; }
    var key = which + ' ' + href;
    for (var i = 0; i < seen.length; i++) { if (seen[i] === key) { return; } }
    setp(seen, seen.length, key);
    emitFields('link', ['r', which, 'u', href]);
  }
  function isLink(el) {
    try { return read(gNodeType, el) === 1 && read(gLocalName, el) === 'link'; } catch (err) { emitRaw(FALLBACK); return false; }
  }
  function check(el) {
    if (!isLink(el)) { return; }
    checkValues(el, apply(getAttribute, el, ['rel']), apply(getAttribute, el, ['href']));
  }
  function scanAll() {
    try {
      var all = apply(querySelectorAll, G.document, ['link']);
      var n = read(gListLength, all);
      for (var i = 0; i < n; i++) { check(listAt(all, i)); }
    } catch (err) { emitRaw(FALLBACK); }
  }
  function scanSubtree(node) {
    try {
      if (read(gNodeType, node) !== 1) { return; }
      check(node);
      var doc = read(gOwnerDocument, node);
      var all = apply(querySelectorAll, doc, ['link']);
      var n = read(gListLength, all);
      for (var i = 0; i < n; i++) { check(listAt(all, i)); }
    } catch (err) { emitRaw(FALLBACK); }
  }

  // Started at document start: sees parser-inserted links as they arrive and every later insertion and
  // `rel`/`href` change. `attributeOldValue` gives the value a change replaced, so a link that is inserted
  // as a preconnect and flipped to something harmless in the same task is still seen as the preconnect it
  // was; both the old and the new value of the changed attribute are checked with the other attribute as
  // it is now.
  try {
    new MutationObserverCtor(function (records) {
      try {
        // Walk the batch **backwards**, undoing each change with its old value, so every state a link
        // passed through in this task is checked: a link inserted as a preconnect and flipped to a
        // stylesheet in the same task is seen as the preconnect it was. `els`, `rels` and `hrefs` hold,
        // per link, its attributes as they are after the records undone so far.
        var els = [];
        var rels = [];
        var hrefs = [];
        for (var i = records.length - 1; i >= 0; i--) {
          var r = records[i];
          if (read(gType, r) !== 'attributes') { continue; }
          var el = read(gTarget, r);
          if (!isLink(el)) { continue; }
          var k = -1;
          for (var m = 0; m < els.length; m++) { if (els[m] === el) { k = m; break; } }
          if (k < 0) {
            k = els.length;
            setp(els, k, el);
            setp(rels, k, apply(getAttribute, el, ['rel']));
            setp(hrefs, k, apply(getAttribute, el, ['href']));
            checkValues(el, rels[k], hrefs[k]);
          }
          var name = read(gAttrName, r);
          var old = read(gOldValue, r);
          if (name === 'rel') { setp(rels, k, old); } else if (name === 'href') { setp(hrefs, k, old); }
          checkValues(el, rels[k], hrefs[k]);
        }
        for (var i2 = 0; i2 < records.length; i2++) {
          var r2 = records[i2];
          if (read(gType, r2) === 'attributes') { continue; }
          var added = read(gAdded, r2);
          var n = read(gListLength, added);
          for (var j = 0; j < n; j++) { scanSubtree(listAt(added, j)); }
        }
        scanAll();
      } catch (err) { emitRaw(FALLBACK); }
    }).observe(G.document, { childList: true, subtree: true, attributes: true, attributeOldValue: true, attributeFilter: ['rel', 'href'] });
  } catch (err) { emitRaw(FALLBACK); }

  // The wrapped setters check at the moment of the assignment, for a link that is already in the document.
  function wrap(name) {
    var d = gopd(HTMLLinkElement.prototype, name);
    if (!d || typeof d.set !== 'function') { return; }
    var orig = d.set;
    var connected = getter(Node.prototype, 'isConnected');
    defineProperty(HTMLLinkElement.prototype, name, accessor(d.get, function (v) {
      apply(orig, this, [v]);
      if (read(connected, this)) { check(this); }
    }, d.enumerable));
  }
  try { wrap('rel'); wrap('href'); } catch (err) { emitRaw(FALLBACK); }

  // A second look when the document has been parsed, and when it has loaded.
  try {
    G.document.addEventListener('DOMContentLoaded', scanAll, true);
    G.addEventListener('load', scanAll, true);
  } catch (err) { emitRaw(FALLBACK); }

  // APIs that open network the other layers cannot see and the UI never uses: WebTransport is QUIC over UDP,
  // not a `Fetch` request and not a WebSocket (measured: a QUIC Initial reached another loopback port; no
  // Chrome switch removes it, ADR 0011 M37). The constructor is replaced in every frame (this script runs in
  // each) by one that reports and throws; the CDP side (`Network.webTransportCreated`) is the second signal.
  var TypeErr = TypeError;
  function deny(name) {
    try {
      var orig = G[name];
      if (typeof orig !== 'function') { return; }
      var denied = function () {
        emitFields('api', ['m', name]);
        throw new TypeErr('wl: ' + name + ' is not allowed in a test');
      };
      defineProperty(denied, 'name', desc(name, false, false, true));
      defineProperty(G, name, desc(denied, true, false, true));
    } catch (err) { emitRaw(FALLBACK); }
  }
  deny('WebTransport');
  // `fetchLater` hands a deferred request to the browser process, which sends it later (on unload, or
  // after a delay), when no session answers: the UI never uses it, so it is denied like WebTransport.
  deny('fetchLater');

  // Workers are refused targets (ADR 0011 section 3 item 7 (d)), but a worker that is created and
  // terminated in the same task (its iframe removed at once) may never be announced to the harness: then no
  // target is ever recorded. So the constructors are **watched**: every call is reported (the test fails)
  // and then goes through to the original, so what happens next (the announce, the refusal, the kill) is
  // unchanged.
  var construct = Reflect.construct;
  function watch(name) {
    try {
      var orig = G[name];
      if (typeof orig !== 'function') { return; }
      var watched = function () {
        emitFields('api', ['m', name]);
        if (new.target === undefined) { return apply(orig, this, arguments); }
        return construct(orig, arguments, new.target === watched ? orig : new.target);
      };
      defineProperty(watched, 'name', desc(name, false, false, true));
      defineProperty(watched, 'prototype', desc(orig.prototype, false, false, false));
      defineProperty(orig.prototype, 'constructor', desc(watched, true, false, true));
      defineProperty(G, name, desc(watched, true, false, true));
    } catch (err) { emitRaw(FALLBACK); }
  }
  watch('Worker');
  watch('SharedWorker');
})();
