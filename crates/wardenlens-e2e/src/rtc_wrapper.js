(function () {
  'use strict';
  // ADR 0011 section 3 item 8. Registered with Page.addScriptToEvaluateOnNewDocument, separately from the
  // reporter and the clock, so it runs first in every frame. `PORTS` is the allow-list of harness-owned
  // ICE ports (empty by default); the harness replaces the next line.
  var PORTS = /*PORTS*/[]/*END*/;

  var G = globalThis;
  var RC = G.RTCPeerConnection;
  if (typeof RC !== 'function') { return; }

  // Everything the checks use is captured now, before any page script runs: a page that later replaces
  // String.prototype.slice or RegExp.prototype.test must not be able to change what is checked.
  var apply = Reflect.apply;
  var construct = Reflect.construct;
  var defineProperty = Object.defineProperty;
  var TypeErr = TypeError;
  var NativePromise = Promise;
  var reject = Promise.reject;
  var report = G.__wlReport;
  var charCodeAt = String.prototype.charCodeAt;
  var substring = String.prototype.substring;
  var protoOf = RC.prototype;
  var origSetConfiguration = protoOf.setConfiguration;
  var origSetRemoteDescription = protoOf.setRemoteDescription;
  var origAddIceCandidate = protoOf.addIceCandidate;
  var origGenerateCertificate = RC.generateCertificate;
  var create = Object.create;
  var iteratorSymbol = Symbol.iterator;

  // Objects and arrays the wrapper builds are never made by assignment or by a literal that inherits:
  // a page can put accessors on Object.prototype (an `iceServers` getter that Blink would read from the
  // copy) and index setters on Array.prototype (that swallow an assignment), and replace
  // Array.prototype[Symbol.iterator]. So an object is null-prototyped, a member or an element is
  // defined with defineProperty (which never consults the prototype chain), and an array carries its own
  // iterator, a closure over the array that touches no page-reachable prototype.
  function obj() { return create(null); }
  // A property descriptor is itself an object read through the prototype chain: an object literal
  // `{ value: v, ... }` would inherit a page-defined `Object.prototype.get` and the call would throw (a
  // descriptor with both `value` and `get`). Every descriptor is built null-prototyped.
  function desc(value, writable, enumerable, configurable) {
    var d = create(null);
    d.value = value; d.writable = writable; d.enumerable = enumerable; d.configurable = configurable;
    return d;
  }
  function setp(o, k, v) {
    defineProperty(o, k, desc(v, true, true, true));
  }
  function arr() {
    var a = [];
    defineProperty(a, iteratorSymbol, desc(function () {
      var self = this;
      var i = 0;
      var it = obj();
      setp(it, 'next', function () {
        var r = obj();
        if (i < self.length) { setp(r, 'done', false); setp(r, 'value', self[i]); i++; } else { setp(r, 'done', true); setp(r, 'value', undefined); }
        return r;
      });
      return it;
    }, true, false, true));
    return a;
  }
  function push(a, v) { setp(a, a.length, v); }

  var quote = JSON.stringify;   // only ever called with a string primitive: no toJSON lookup
  var Str = String;
  // The payload is built by hand from strings, never by serialising an object that inherits from
  // Object.prototype (a page's `toJSON` would hide the report); on any failure a fixed payload is sent.
  function emit(message) {
    var out;
    try { out = '{"k":"rtc","m":' + quote(Str(message)) + '}'; } catch (e) { out = '{"k":"report-failed"}'; }
    try { apply(report, G, [out]); } catch (e) { /* nothing left to tell */ }
  }
  // Reports and returns the error the caller throws or rejects with.
  function refuse(why) {
    emit(why);
    return new TypeErr('wl: ' + why);
  }

  function code(s, i) { return apply(charCodeAt, s, [i]); }
  function sub(s, from, to) { return apply(substring, s, [from, to]); }
  function lower(s) {
    var out = '';
    for (var i = 0; i < s.length; i++) {
      var c = code(s, i);
      out += (c >= 65 && c <= 90) ? String.fromCharCode(c + 32) : s[i];
    }
    return out;
  }
  function isSpace(c) { return c === 32 || c === 9; }
  function isLineEnd(c) {
    return c === 10 || c === 13 || c === 11 || c === 12 || c === 0x85 || c === 0x2028 || c === 0x2029;
  }
  // The pieces of `s` between the characters for which `cut` is true; empty pieces are dropped.
  function pieces(s, cut) {
    var out = arr();
    var start = -1;
    for (var i = 0; i < s.length; i++) {
      if (cut(code(s, i))) {
        if (start >= 0) { push(out, sub(s, start, i)); start = -1; }
      } else if (start < 0) {
        start = i;
      }
    }
    if (start >= 0) { push(out, sub(s, start, s.length)); }
    return out;
  }
  function indexOfChar(s, ch) {
    for (var i = 0; i < s.length; i++) { if (s[i] === ch) { return i; } }
    return -1;
  }
  function startsWith(s, prefix) {
    return s.length >= prefix.length && lower(sub(s, 0, prefix.length)) === prefix;
  }
  function trimStart(s) {
    var i = 0;
    while (i < s.length && isSpace(code(s, i))) { i++; }
    return sub(s, i, s.length);
  }
  function allDigits(s) {
    if (s.length === 0 || s.length > 5) { return false; }
    for (var i = 0; i < s.length; i++) {
      var c = code(s, i);
      if (c < 48 || c > 57) { return false; }
    }
    return true;
  }
  function portAllowed(text) {
    if (!allDigits(text)) { return false; }
    var n = +text;
    for (var i = 0; i < PORTS.length; i++) { if (PORTS[i] === n) { return true; } }
    return false;
  }
  function hostAllowed(host) { return host === '127.0.0.1' || host === '[::1]' || host === '::1'; }

  // `stun:`, `stuns:`, `turn:`, `turns:` followed by host and port; a query is ignored. The host must be
  // 127.0.0.1 or [::1] and the port one the harness registered; a missing port is refused (a default
  // port is another local port).
  function checkIceUrl(url) {
    var colon = indexOfChar(url, ':');
    var scheme = colon < 0 ? '' : lower(sub(url, 0, colon));
    if (scheme !== 'stun' && scheme !== 'stuns' && scheme !== 'turn' && scheme !== 'turns') {
      throw refuse('ice ' + url + ' (not a stun or turn URL)');
    }
    var rest = sub(url, colon + 1, url.length);
    var q = indexOfChar(rest, '?');
    var hostport = q < 0 ? rest : sub(rest, 0, q);
    var host;
    var port;
    if (hostport.length > 0 && hostport[0] === '[') {
      var close = indexOfChar(hostport, ']');
      if (close < 0) { throw refuse('ice ' + url + ' (unterminated host)'); }
      host = sub(hostport, 0, close + 1);
      var after = sub(hostport, close + 1, hostport.length);
      port = (after.length > 0 && after[0] === ':') ? sub(after, 1, after.length) : null;
    } else {
      var c2 = indexOfChar(hostport, ':');
      host = c2 < 0 ? hostport : sub(hostport, 0, c2);
      port = c2 < 0 ? null : sub(hostport, c2 + 1, hostport.length);
    }
    if (!hostAllowed(host) || port === null || !portAllowed(port)) {
      throw refuse('ice ' + url);
    }
  }

  // One entry of `urls`: a string, or an array of strings, each read once.
  function copyUrls(urls) {
    var out = arr();
    if (typeof urls === 'string') {
      checkIceUrl(urls);
      push(out, urls);
      return out;
    }
    if (urls === null || typeof urls !== 'object') { throw refuse('iceServers urls is neither a string nor an array'); }
    var n = urls.length;
    if (typeof n !== 'number' || !(n >= 0 && n <= 64) || n % 1 !== 0) { throw refuse('iceServers urls has no usable length'); }
    for (var i = 0; i < n; i++) {
      var u = urls[i];
      if (typeof u !== 'string') { throw refuse('an iceServers url is not a string'); }
      checkIceUrl(u);
      push(out, u);
    }
    return out;
  }

  // Reads every value of the configuration exactly once, checks the copies, and returns the plain object
  // that is passed on: a getter that answers differently on a second read is never asked a second time.
  function copyConfiguration(cfg) {
    if (cfg === undefined || cfg === null) { return undefined; }
    if (typeof cfg !== 'object') { throw refuse('the configuration is not an object'); }
    var out = obj();
    var servers = cfg.iceServers;
    var policy = cfg.iceTransportPolicy;
    var bundle = cfg.bundlePolicy;
    var mux = cfg.rtcpMuxPolicy;
    var pool = cfg.iceCandidatePoolSize;
    if (policy !== undefined) { setp(out, 'iceTransportPolicy', policy); }
    if (bundle !== undefined) { setp(out, 'bundlePolicy', bundle); }
    if (mux !== undefined) { setp(out, 'rtcpMuxPolicy', mux); }
    if (pool !== undefined) { setp(out, 'iceCandidatePoolSize', pool); }
    if (servers === undefined) { return out; }
    if (servers === null || typeof servers !== 'object') { throw refuse('iceServers is not an array'); }
    var n = servers.length;
    if (typeof n !== 'number' || !(n >= 0 && n <= 64) || n % 1 !== 0) { throw refuse('iceServers has no usable length'); }
    var copied = arr();
    for (var i = 0; i < n; i++) {
      var s = servers[i];
      if (s === null || typeof s !== 'object') { throw refuse('an iceServers entry is not an object'); }
      var urls = s.urls;
      var user = s.username;
      var cred = s.credential;
      var entry = obj();
      setp(entry, 'urls', copyUrls(urls));
      if (user !== undefined) {
        if (typeof user !== 'string') { throw refuse('an iceServers username is not a string'); }
        setp(entry, 'username', user);
      }
      if (cred !== undefined) {
        if (typeof cred !== 'string') { throw refuse('an iceServers credential is not a string'); }
        setp(entry, 'credential', cred);
      }
      push(copied, entry);
    }
    setp(out, 'iceServers', copied);
    return out;
  }

  // `text` is what follows `candidate:`: foundation component transport priority address port typ type ...
  function checkCandidateFields(text, whole) {
    var f = pieces(text, isSpace);
    if (f.length < 8 || f[6] !== 'typ') { throw refuse('ice candidate cannot be parsed: ' + whole); }
    var address = f[4];
    if (address !== '127.0.0.1' && address !== '::1') { throw refuse('ice candidate address ' + address); }
    if (!portAllowed(f[5])) { throw refuse('ice candidate port ' + f[5]); }
  }
  // A candidate attribute line or string, with or without `a=`; anything else that merely looks like
  // one is refused as unparsable.
  function checkCandidateText(line) {
    var t = trimStart(line);
    if (startsWith(t, 'a=candidate:')) { checkCandidateFields(sub(t, 12, t.length), line); return; }
    if (startsWith(t, 'candidate:')) { checkCandidateFields(sub(t, 10, t.length), line); return; }
    throw refuse('ice candidate cannot be parsed: ' + line);
  }

  function checkSdp(sdp) {
    var lines = pieces(sdp, isLineEnd);
    for (var i = 0; i < lines.length; i++) {
      var t = trimStart(lines[i]);
      if (startsWith(t, 'a=candidate')) {
        checkCandidateText(t);
      } else if (startsWith(t, 'a=remote-candidates')) {
        throw refuse('sdp has a remote-candidates line: ' + t);
      } else if (startsWith(t, 'c=')) {
        // c=<nettype> <addrtype> <address>: the address must be exactly 127.0.0.1 or ::1.
        var f = pieces(sub(t, 2, t.length), isSpace);
        if (f.length !== 3 || (f[2] !== '127.0.0.1' && f[2] !== '::1')) {
          throw refuse('sdp connection line ' + t);
        }
      }
    }
  }

  function copyDescription(desc) {
    if (desc === undefined || desc === null || typeof desc !== 'object') {
      throw refuse('setRemoteDescription needs a description');
    }
    var type = desc.type;
    var sdp = desc.sdp;
    if (typeof sdp !== 'string') { throw refuse('the sdp is not a string'); }
    if (typeof type !== 'string') { throw refuse('the description type is not a string'); }
    checkSdp(sdp);
    var d = obj();
    setp(d, 'type', type);
    setp(d, 'sdp', sdp);
    return d;
  }

  function copyCandidate(cand) {
    if (cand === undefined || cand === null || typeof cand !== 'object') {
      throw refuse('addIceCandidate needs a candidate');
    }
    var text = cand.candidate;
    var mid = cand.sdpMid;
    var index = cand.sdpMLineIndex;
    var ufrag = cand.usernameFragment;
    var address = cand.address;
    var port = cand.port;
    if (typeof text !== 'string') { throw refuse('the candidate is not a string'); }
    checkCandidateText(text);
    if (address !== undefined && address !== null) {
      if (address !== '127.0.0.1' && address !== '::1') { throw refuse('ice candidate address ' + String(address)); }
      if (typeof port !== 'number' || !portAllowed(String(port))) { throw refuse('ice candidate port ' + String(port)); }
    }
    var out = obj();
    setp(out, 'candidate', text);
    if (mid !== undefined) { setp(out, 'sdpMid', mid); }
    if (index !== undefined) { setp(out, 'sdpMLineIndex', index); }
    if (ufrag !== undefined) { setp(out, 'usernameFragment', ufrag); }
    return out;
  }

  function rejected(error) { return apply(reject, NativePromise, [error]); }

  // A plain function (#469): `new.target` carries a derived constructor through `Reflect.construct`.
  function RTCPeerConnection(config) {
    if (new.target === undefined) {
      throw new TypeErr("Failed to construct 'RTCPeerConnection': Please use the 'new' operator.");
    }
    var plain = copyConfiguration(config);
    return construct(RC, plain === undefined ? [] : [plain], new.target);
  }
  function setConfiguration(config) {
    var plain = copyConfiguration(config);
    return apply(origSetConfiguration, this, plain === undefined ? [] : [plain]);
  }
  function setRemoteDescription(desc) {
    var plain;
    try { plain = copyDescription(desc); } catch (e) { return rejected(e); }
    return apply(origSetRemoteDescription, this, [plain]);
  }
  function addIceCandidate(cand) {
    var plain;
    try { plain = copyCandidate(cand); } catch (e) { return rejected(e); }
    return apply(origAddIceCandidate, this, [plain]);
  }
  function generateCertificate(algorithm) {
    return apply(origGenerateCertificate, RC, [algorithm]);
  }

  function put(object, name, value, enumerable) {
    defineProperty(object, name, desc(value, true, enumerable, true));
  }
  defineProperty(RTCPeerConnection, 'prototype', desc(protoOf, false, false, false));
  defineProperty(RTCPeerConnection, 'name', desc('RTCPeerConnection', false, false, true));
  put(RTCPeerConnection, 'generateCertificate', generateCertificate, true);
  // The original function cannot be reached through an instance or the prototype.
  put(protoOf, 'constructor', RTCPeerConnection, false);
  put(protoOf, 'setConfiguration', setConfiguration, true);
  put(protoOf, 'setRemoteDescription', setRemoteDescription, true);
  put(protoOf, 'addIceCandidate', addIceCandidate, true);
  put(G, 'RTCPeerConnection', RTCPeerConnection, false);
  if (typeof G.webkitRTCPeerConnection === 'function') {
    put(G, 'webkitRTCPeerConnection', RTCPeerConnection, false);
  }
})();
