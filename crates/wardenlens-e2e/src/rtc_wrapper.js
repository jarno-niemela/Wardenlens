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
  var stringify = JSON.stringify;
  var report = G.__wlReport;
  var charCodeAt = String.prototype.charCodeAt;
  var substring = String.prototype.substring;
  var protoOf = RC.prototype;
  var origSetConfiguration = protoOf.setConfiguration;
  var origSetRemoteDescription = protoOf.setRemoteDescription;
  var origAddIceCandidate = protoOf.addIceCandidate;
  var origGenerateCertificate = RC.generateCertificate;

  function emit(message) {
    try { apply(report, G, [stringify({ k: 'rtc', m: message })]); } catch (e) { /* nothing left to tell */ }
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
    var out = [];
    var n = 0;
    var start = -1;
    for (var i = 0; i < s.length; i++) {
      if (cut(code(s, i))) {
        if (start >= 0) { out[n++] = sub(s, start, i); start = -1; }
      } else if (start < 0) {
        start = i;
      }
    }
    if (start >= 0) { out[n++] = sub(s, start, s.length); }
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
    var out = [];
    if (typeof urls === 'string') {
      checkIceUrl(urls);
      out[0] = urls;
      return out;
    }
    if (urls === null || typeof urls !== 'object') { throw refuse('iceServers urls is neither a string nor an array'); }
    var n = urls.length;
    if (typeof n !== 'number' || !(n >= 0 && n <= 64) || n % 1 !== 0) { throw refuse('iceServers urls has no usable length'); }
    for (var i = 0; i < n; i++) {
      var u = urls[i];
      if (typeof u !== 'string') { throw refuse('an iceServers url is not a string'); }
      checkIceUrl(u);
      out[i] = u;
    }
    return out;
  }

  // Reads every value of the configuration exactly once, checks the copies, and returns the plain object
  // that is passed on: a getter that answers differently on a second read is never asked a second time.
  function copyConfiguration(cfg) {
    if (cfg === undefined || cfg === null) { return undefined; }
    if (typeof cfg !== 'object') { throw refuse('the configuration is not an object'); }
    var out = {};
    var servers = cfg.iceServers;
    var policy = cfg.iceTransportPolicy;
    var bundle = cfg.bundlePolicy;
    var mux = cfg.rtcpMuxPolicy;
    var pool = cfg.iceCandidatePoolSize;
    if (policy !== undefined) { out.iceTransportPolicy = policy; }
    if (bundle !== undefined) { out.bundlePolicy = bundle; }
    if (mux !== undefined) { out.rtcpMuxPolicy = mux; }
    if (pool !== undefined) { out.iceCandidatePoolSize = pool; }
    if (servers === undefined) { return out; }
    if (servers === null || typeof servers !== 'object') { throw refuse('iceServers is not an array'); }
    var n = servers.length;
    if (typeof n !== 'number' || !(n >= 0 && n <= 64) || n % 1 !== 0) { throw refuse('iceServers has no usable length'); }
    var copied = [];
    for (var i = 0; i < n; i++) {
      var s = servers[i];
      if (s === null || typeof s !== 'object') { throw refuse('an iceServers entry is not an object'); }
      var urls = s.urls;
      var user = s.username;
      var cred = s.credential;
      var entry = { urls: copyUrls(urls) };
      if (user !== undefined) {
        if (typeof user !== 'string') { throw refuse('an iceServers username is not a string'); }
        entry.username = user;
      }
      if (cred !== undefined) {
        if (typeof cred !== 'string') { throw refuse('an iceServers credential is not a string'); }
        entry.credential = cred;
      }
      copied[i] = entry;
    }
    out.iceServers = copied;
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
    return { type: type, sdp: sdp };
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
    var out = { candidate: text };
    if (mid !== undefined) { out.sdpMid = mid; }
    if (index !== undefined) { out.sdpMLineIndex = index; }
    if (ufrag !== undefined) { out.usernameFragment = ufrag; }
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
    defineProperty(object, name, { value: value, writable: true, configurable: true, enumerable: enumerable });
  }
  defineProperty(RTCPeerConnection, 'prototype', { value: protoOf, writable: false });
  defineProperty(RTCPeerConnection, 'name', { value: 'RTCPeerConnection', configurable: true });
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
