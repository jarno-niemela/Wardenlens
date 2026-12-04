(function () {
  'use strict';
  // ADR 0011 section 4, "Clock": the page's time is the fake clock's instant. Registered with
  // `Page.addScriptToEvaluateOnNewDocument` in every target (a registration of its own: the harness
  // replaces this one when the test advances the clock and never the reporter or the WebRTC wrapper), and
  // evaluated again in the current document by the replacement.
  //
  // What it freezes: `Date` (`Date.now()`, `new Date()` with no argument, `Date()`), `Intl.DateTimeFormat`
  // (`format` and `formatToParts` with no or `undefined` argument), `Temporal.Now.*`,
  // `performance.timeOrigin` (exactly the instant) and `performance.timing.navigationStart`, and `File`
  // (a `File` made without `lastModified` gets the instant). **`performance.now()` is deliberately not
  // frozen**: animation-frame loops and the waits need time to move forward.
  //
  // The constructors are replaced, not wrapped: `Date.prototype.constructor` and `File.prototype.constructor`
  // are the replacements too, and neither replacement has the original in its prototype chain, so the
  // original is not reachable by `x.constructor` or `Object.getPrototypeOf`. Everything this script uses is
  // captured now, before any page script runs, and every descriptor is null-prototyped (a page can put a
  // `get` or `value` on Object.prototype). Not a defence against a page that wants to know the real time
  // (a `fetch` to a server reads the server's clock): determinism, not security.
  var G = globalThis;
  var SET = Symbol.for('wardenlens.clock.set');
  var MS = /*MS*/0/*END*/;
  var apply = Reflect.apply;
  var construct = Reflect.construct;
  var defineProperty = Object.defineProperty;
  var gopd = Object.getOwnPropertyDescriptor;
  var create = Object.create;

  // A second run in the same document is the harness moving the instant: only the setter runs.
  var already = gopd(G, SET);
  if (already !== undefined && typeof already.value === 'function') {
    already.value(MS);
    return;
  }

  var cur = MS;      // the instant, in Unix milliseconds
  var origin = MS;   // performance.timeOrigin, and timing.navigationStart

  function desc(value, writable, enumerable, configurable) {
    var d = create(null);
    d.value = value; d.writable = writable; d.enumerable = enumerable; d.configurable = configurable;
    return d;
  }
  function accessor(get, enumerable, configurable) {
    var d = create(null);
    d.get = get; d.set = undefined; d.enumerable = enumerable; d.configurable = configurable;
    return d;
  }
  function put(obj, key, value) {
    var old = gopd(obj, key);
    defineProperty(obj, key, desc(value, old === undefined ? true : old.writable === true,
      old === undefined ? false : old.enumerable === true, true));
  }
  function tryDefine(obj, key, d) {
    try { defineProperty(obj, key, d); } catch (err) { /* a non-configurable property: nothing to replace */ }
  }
  function nameIt(fn, name, length) {
    defineProperty(fn, 'name', desc(name, false, false, true));
    defineProperty(fn, 'length', desc(length, false, false, true));
  }

  // ---- Date ----
  var RealDate = G.Date;
  var dateToString = RealDate.prototype.toString;
  function Date(year, month, day, hours, minutes, seconds, ms) {
    if (!new.target) { return apply(dateToString, construct(RealDate, [cur]), []); }
    if (arguments.length === 0) { return construct(RealDate, [cur], new.target); }
    return construct(RealDate, arguments, new.target);
  }
  nameIt(Date, 'Date', 7);
  Date.prototype = RealDate.prototype;
  function now() { return cur; }
  nameIt(now, 'now', 0);
  put(Date, 'now', now);
  put(Date, 'parse', RealDate.parse);
  put(Date, 'UTC', RealDate.UTC);
  put(RealDate.prototype, 'constructor', Date);
  put(G, 'Date', Date);

  // ---- Intl.DateTimeFormat ----
  var DTF = G.Intl.DateTimeFormat;
  var dtfProto = DTF.prototype;
  var formatGetter = gopd(dtfProto, 'format').get;
  var realToParts = dtfProto.formatToParts;
  var WM = WeakMap;
  var wmGet = WM.prototype.get;
  var wmSet = WM.prototype.set;
  var bound = new WM();
  function formatGetterReplacement() {
    var cached = apply(wmGet, bound, [this]);
    if (cached !== undefined) { return cached; }
    var real = apply(formatGetter, this, []);   // the native brand check, and the native bound function
    function format(date) { return real(date === undefined ? cur : date); }
    nameIt(format, '', 1);
    apply(wmSet, bound, [this, format]);
    return format;
  }
  function formatToParts(date) { return apply(realToParts, this, [date === undefined ? cur : date]); }
  nameIt(formatToParts, 'formatToParts', 1);
  var formatDesc = gopd(dtfProto, 'format');
  tryDefine(dtfProto, 'format', accessor(formatGetterReplacement, formatDesc.enumerable, true));
  put(dtfProto, 'formatToParts', formatToParts);

  // ---- Temporal.Now ----
  var T = G.Temporal;
  var Now = T !== undefined && T !== null ? T.Now : undefined;
  if (Now !== undefined && Now !== null) {
    var fromMs = T.Instant.fromEpochMilliseconds;
    var Instant = T.Instant;
    var zonedProto = T.ZonedDateTime.prototype;
    var toZoned = Instant.prototype.toZonedDateTimeISO;
    var toPlainDateTime = zonedProto.toPlainDateTime;
    var toPlainDate = zonedProto.toPlainDate;
    var toPlainTime = zonedProto.toPlainTime;
    var realZoneId = Now.timeZoneId;
    var zone = function (tz) { return tz === undefined ? apply(realZoneId, Now, []) : tz; };
    var instantNow = function () { return apply(fromMs, Instant, [cur]); };
    var zonedNow = function (tz) { return apply(toZoned, instantNow(), [zone(tz)]); };
    var replacements = create(null);
    replacements.instant = function instant() { return instantNow(); };
    replacements.zonedDateTimeISO = function zonedDateTimeISO(tz) { return zonedNow(tz); };
    replacements.plainDateTimeISO = function plainDateTimeISO(tz) { return apply(toPlainDateTime, zonedNow(tz), []); };
    replacements.plainDateISO = function plainDateISO(tz) { return apply(toPlainDate, zonedNow(tz), []); };
    replacements.plainTimeISO = function plainTimeISO(tz) { return apply(toPlainTime, zonedNow(tz), []); };
    var names = ['instant', 'zonedDateTimeISO', 'plainDateTimeISO', 'plainDateISO', 'plainTimeISO'];
    for (var i = 0; i < 5; i++) {
      var name = names[i];
      if (typeof Now[name] === 'function') {
        var fn = replacements[name];
        nameIt(fn, name, 0);
        put(Now, name, fn);
      }
    }
  }

  // ---- performance.timeOrigin and performance.timing.navigationStart ----
  function timeOrigin() { return origin; }
  var perfProto = G.Performance !== undefined ? G.Performance.prototype : undefined;
  if (perfProto !== undefined) {
    var to = gopd(perfProto, 'timeOrigin');
    tryDefine(perfProto, 'timeOrigin', accessor(timeOrigin, to === undefined ? true : to.enumerable, true));
  }
  if (G.PerformanceTiming !== undefined) {
    var ns = gopd(G.PerformanceTiming.prototype, 'navigationStart');
    tryDefine(G.PerformanceTiming.prototype, 'navigationStart',
      accessor(timeOrigin, ns === undefined ? true : ns.enumerable, true));
  }

  // ---- File ----
  var RealFile = G.File;
  function File(bits, name, options) {
    if (!new.target || arguments.length < 2) { return construct(RealFile, arguments, new.target); }
    var d = create(null);
    var o = options;
    if (o !== undefined && o !== null) {
      if (typeof o !== 'object' && typeof o !== 'function') { return construct(RealFile, arguments, new.target); }
      var type = o.type;
      var endings = o.endings;
      var last = o.lastModified;
      if (type !== undefined) { defineProperty(d, 'type', desc(type, true, true, true)); }
      if (endings !== undefined) { defineProperty(d, 'endings', desc(endings, true, true, true)); }
      if (last !== undefined) { defineProperty(d, 'lastModified', desc(last, true, true, true)); }
    }
    if (d.lastModified === undefined) { defineProperty(d, 'lastModified', desc(cur, true, true, true)); }
    return construct(RealFile, [bits, name, d], new.target);
  }
  nameIt(File, 'File', 2);
  File.prototype = RealFile.prototype;
  put(RealFile.prototype, 'constructor', File);
  put(G, 'File', File);

  // ---- the setter: the harness moves the instant by running this script again ----
  function set(ms) {
    cur = ms;
    origin = ms;
    // Same-origin frames of this document (cross-origin ones answer with an exception, and are their own
    // targets when they are out of process).
    try {
      var n = G.length;
      for (var k = 0; k < n; k++) {
        try {
          var w = G[k];
          var f = w[SET];
          if (typeof f === 'function') { f(ms); }
        } catch (err) { /* a cross-origin frame */ }
      }
    } catch (err) { /* no frames */ }
  }
  defineProperty(G, SET, desc(set, false, false, false));
})();
