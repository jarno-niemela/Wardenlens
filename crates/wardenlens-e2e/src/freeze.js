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

  // Web Animations.
  var animations = document.getAnimations();
  for (var i = 0; i < animations.length; i++) {
    var a = animations[i];
    try {
      var end = a.effect === null ? Infinity : a.effect.getComputedTiming().endTime;
      if (typeof end === 'number' && isFinite(end)) {
        a.finish();
      } else {
        a.pause();
        a.currentTime = 0;
      }
    } catch (e) {
      note(name(a) + ' could not be brought to rest: ' + String(e).slice(0, 100));
    }
  }
  var after = document.getAnimations();
  for (var j = 0; j < after.length; j++) {
    var state = after[j].playState;
    if (state !== 'finished' && state !== 'paused') {
      note(name(after[j]) + ' is ' + state + ', not finished or paused');
    }
  }

  // SMIL, in the light DOM and in every open shadow root; the outermost <svg> roots are paused on the way.
  var stack = [document.documentElement];
  var svgRoots = 0;
  var smil = 0;
  while (stack.length > 0) {
    var el = stack.pop();
    if (el === null || el === undefined) { continue; }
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
    var root = el.shadowRoot;
    if (root !== null && root !== undefined) {
      for (var s = root.firstElementChild; s !== null; s = s.nextElementSibling) { stack.push(s); }
    }
  }
  if (more > 0) { problems.push('and ' + more + ' more'); }
  return { problems: problems, animations: after.length, svgRoots: svgRoots, smil: smil };
})()
