(function () {
  'use strict';
  // ADR 0011 section 5, "Random": `Math.random`, `crypto.getRandomValues` and `crypto.randomUUID` are
  // deterministic. One seeded generator per document (xoshiro128**, seeded through splitmix32), so a test
  // run produces the same values every time, and a page that draws N numbers gets the same N each run. A
  // **new document starts again from the seed** (a navigation, a same-origin iframe): ids drawn in two
  // documents of one test can repeat.
  //
  // `getRandomValues` and `randomUUID` call the native function first and discard what it produced: that
  // is the native brand check, argument validation and quota error, with the native exceptions, and the
  // generator then fills the bytes. `crypto.subtle` (key generation) is not touched: it is not a source a
  // page renders. Everything used is captured at document start and every descriptor is null-prototyped.
  var G = globalThis;
  var SEED = /*SEED*/0/*END*/;
  var apply = Reflect.apply;
  var construct = Reflect.construct;
  var defineProperty = Object.defineProperty;
  var gopd = Object.getOwnPropertyDescriptor;
  var create = Object.create;
  var imul = Math.imul;
  var Uint8 = Uint8Array;
  var TypedArray = Object.getPrototypeOf(Uint8Array);
  var gBuffer = gopd(TypedArray.prototype, 'buffer').get;
  var gByteOffset = gopd(TypedArray.prototype, 'byteOffset').get;
  var gByteLength = gopd(TypedArray.prototype, 'byteLength').get;
  var HEX = '0123456789abcdef';

  function desc(value, writable, enumerable, configurable) {
    var d = create(null);
    d.value = value; d.writable = writable; d.enumerable = enumerable; d.configurable = configurable;
    return d;
  }
  function put(obj, key, value, enumerable) {
    defineProperty(obj, key, desc(value, true, enumerable, true));
  }
  function nameIt(fn, name, length) {
    defineProperty(fn, 'name', desc(name, false, false, true));
    defineProperty(fn, 'length', desc(length, false, false, true));
  }

  var splitState = SEED | 0;
  function split() {
    splitState = (splitState + 0x9e3779b9) | 0;
    var z = splitState;
    z = imul(z ^ (z >>> 16), 0x85ebca6b);
    z = imul(z ^ (z >>> 13), 0xc2b2ae35);
    return (z ^ (z >>> 16)) >>> 0;
  }
  var s0 = split() | 0;
  var s1 = split() | 0;
  var s2 = split() | 0;
  var s3 = split() | 0;
  function rotl(x, k) { return (x << k) | (x >>> (32 - k)); }
  function next() {
    var result = imul(rotl(imul(s1, 5), 7), 9) >>> 0;
    var t = s1 << 9;
    s2 ^= s0; s3 ^= s1; s1 ^= s2; s0 ^= s3;
    s2 ^= t;
    s3 = rotl(s3, 11);
    return result;
  }

  function random() {
    return ((next() >>> 5) * 67108864 + (next() >>> 6)) / 9007199254740992;
  }
  nameIt(random, 'random', 0);
  put(Math, 'random', random, false);

  var CryptoProto = G.Crypto !== undefined ? G.Crypto.prototype : undefined;
  if (CryptoProto === undefined) { return; }

  var realGetRandomValues = CryptoProto.getRandomValues;
  function getRandomValues(array) {
    var out = apply(realGetRandomValues, this, [array]);
    var n = apply(gByteLength, out, []);
    var bytes = construct(Uint8, [apply(gBuffer, out, []), apply(gByteOffset, out, []), n]);
    var word = 0;
    for (var i = 0; i < n; i++) {
      if ((i & 3) === 0) { word = next(); }
      bytes[i] = word & 255;
      word = word >>> 8;
    }
    return out;
  }
  nameIt(getRandomValues, 'getRandomValues', 1);
  put(CryptoProto, 'getRandomValues', getRandomValues, true);

  var realRandomUUID = CryptoProto.randomUUID;
  if (typeof realRandomUUID === 'function') {
    var randomUUID = function randomUUID() {
      apply(realRandomUUID, this, []);
      var b = construct(Uint8, [16]);
      var w = 0;
      for (var i = 0; i < 16; i++) {
        if ((i & 3) === 0) { w = next(); }
        b[i] = w & 255;
        w = w >>> 8;
      }
      b[6] = (b[6] & 15) | 64;
      b[8] = (b[8] & 63) | 128;
      var s = '';
      for (var j = 0; j < 16; j++) {
        if (j === 4 || j === 6 || j === 8 || j === 10) { s += '-'; }
        s += HEX[b[j] >>> 4] + HEX[b[j] & 15];
      }
      return s;
    };
    nameIt(randomUUID, 'randomUUID', 0);
    put(CryptoProto, 'randomUUID', randomUUID, true);
  }
})();
