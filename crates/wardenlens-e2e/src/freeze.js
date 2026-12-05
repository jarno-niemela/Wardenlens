// The freeze of ADR 0011 section 5 item 4 (c), as an expression for `Runtime.evaluate`, and the assertions that
// go with it. Every Web Animation is brought to rest: `finish()` when its end time is finite, `pause()` and
// `currentTime = 0` when it is infinite (`finish()` throws on an infinite animation; M12, M17). Then, in the
// same call, what must hold at every shot is checked: every animation is `finished` or `paused`, the page holds
// no SMIL element (the walk covers the light DOM and every open shadow root, and compares `localName`
// case-insensitively in the SVG namespace: a selector missed camel-case names, M17), and every outermost <svg>
// answers `animationsPaused()` after `pauseAnimations()`. The answer lists every problem; none means frozen.
(function () {
  var SVG_NS = 'http://www.w3.org/2000/svg';
  var SMIL = ['animate', 'animatetransform', 'animatemotion', 'set', 'discard'];
  var CAP = 20;
  var problems = [];
  var more = 0;
  function note(text) {
    if (problems.length < CAP) { problems.push(text); } else { more += 1; }
  }
  function name(a) {
    var n = '';
    try { n = a.animationName || a.transitionProperty || a.id || ''; } catch (e) { n = ''; }
    return n === '' ? 'an animation' : 'the animation ' + JSON.stringify(String(n).slice(0, 60));
  }

  // The scopes: the document, every open shadow root (recursively) and every same-origin iframe's document
  // (recursively; one that cannot be read is a reported failure). `document.getAnimations()` does not reach
  // the animations of a shadow tree or of another document, so each scope is frozen and checked on its own.
  // The walk is bounded: over a cap is a reported failure, never a silent pass.
  var MAX_NODES = /*NODES*/200000/*END*/;
  var MAX_SCOPES = 500;
  var MAX_DEPTH = 16;
  var nodes = 0;
  var svgRoots = 0;
  var smil = 0;
  var animations = 0;
  var scopes = [{ root: document, depth: 0 }];
  var scopeCount = 1;
  var capped = false;

  function rest(a) {
    try {
      var end = a.effect === null ? Infinity : a.effect.getComputedTiming().endTime;
      if (typeof end === 'number' && isFinite(end)) {
        try {
          a.finish();
        } catch (e) {
          // `finish()` throws on an animation whose playback rate is 0 (the page stopped it itself): put it at
          // its end by hand and pause it there, so the result does not depend on when the shot is taken.
          a.currentTime = end;
          a.pause();
        }
      } else {
        a.pause();
        a.currentTime = 0;
      }
    } catch (e) {
      note(name(a) + ' could not be brought to rest: ' + String(e).slice(0, 100));
    }
  }

  function addScope(root, depth) {
    if (depth > MAX_DEPTH || scopeCount >= MAX_SCOPES) { capped = true; return; }
    scopeCount += 1;
    scopes.push({ root: root, depth: depth });
  }

  while (scopes.length > 0) {
    var scope = scopes.pop();
    var root = scope.root;
    var list = root.getAnimations();
    for (var i = 0; i < list.length; i++) { rest(list[i]); }
    var after = root.getAnimations();
    animations += after.length;
    for (var j = 0; j < after.length; j++) {
      var state = after[j].playState;
      if (state !== 'finished' && state !== 'paused') {
        note(name(after[j]) + ' is ' + state + ', not finished or paused');
      }
    }
    // SMIL and the elements that open other scopes, over this scope's own tree.
    var stack = [];
    if (root === document || root.documentElement !== undefined) {
      if (root.documentElement) { stack.push(root.documentElement); }
    } else {
      for (var r = root.firstElementChild; r !== null; r = r.nextElementSibling) { stack.push(r); }
    }
    while (stack.length > 0) {
      var el = stack.pop();
      if (el === null || el === undefined) { continue; }
      nodes += 1;
      if (nodes > MAX_NODES) { capped = true; break; }
      if (el.namespaceURI === SVG_NS) {
        var local = String(el.localName).toLowerCase();
        if (SMIL.indexOf(local) !== -1) {
          smil += 1;
          note('the page holds a SMIL element <' + String(el.localName).slice(0, 30) + '>');
        }
        if (local === 'svg' && el.ownerSVGElement === null) {
          svgRoots += 1;
          el.pauseAnimations();
          if (!el.animationsPaused()) { note('an <svg> does not pause its animations'); }
        }
      }
      for (var c = el.firstElementChild; c !== null; c = c.nextElementSibling) { stack.push(c); }
      var shadow = el.shadowRoot;
      if (shadow !== null && shadow !== undefined) { addScope(shadow, scope.depth + 1); }
      var tag = String(el.localName).toLowerCase();
      if (tag === 'iframe' || tag === 'frame') {
        var inner = null;
        try { inner = el.contentDocument; } catch (e) { inner = null; }
        if (inner !== null && inner !== undefined) {
          addScope(inner, scope.depth + 1);
        } else {
          // Sandboxed, cross-origin or not yet loaded: its animations cannot be reached from here, so the page is
          // not known to be still. Fail closed, never skip it.
          note('an <' + tag + '> whose document cannot be read (sandboxed, cross-origin or not loaded) was not checked');
        }
      }
    }
    if (capped) { break; }
  }
  if (capped) {
    note('the page is larger than the freeze walks (over ' + MAX_NODES + ' elements, ' + MAX_SCOPES + ' scopes or ' + MAX_DEPTH + ' levels): it was not fully checked');
  }
  if (more > 0) { problems.push('and ' + more + ' more'); }
  return { problems: problems, animations: animations, svgRoots: svgRoots, smil: smil };
})()
