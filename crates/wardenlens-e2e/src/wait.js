// The wait of ADR 0011 section 5 item 6, as an expression for `Runtime.evaluate` with `awaitPromise`: a promise
// that resolves once the condition holds, checked now, on every MutationObserver callback and on every animation
// frame. The animation-frame check is needed because state set in a microtask after the last DOM change raises
// no mutation (M13: a mutation-only wait hung although the condition had held for 5 s). It is a loop on frames,
// not a timer, and it ends as soon as the condition holds. The page-side deadline only stops the loop of a wait
// the harness has given up on, so that it leaks nothing; the harness's own guard is the one that reports.
(function () {
  return new Promise(function (resolve) {
    var done = false;
    var last = '';
    var end = performance.now() + /*MS*/0/*END*/;
    var observer = new MutationObserver(function () { step(); });
    function holds() {
      try {
        return !!(/*COND*/false/*END*/
      );
      } catch (e) {
        try { last = String(e); } catch (e2) { last = 'an exception that has no text'; }
        return false;
      }
    }
    function finish(value) {
      if (done) { return; }
      done = true;
      observer.disconnect();
      resolve(value);
    }
    function step() {
      if (done) { return; }
      if (holds()) {
        finish({ ok: true });
      } else if (performance.now() >= end) {
        finish({ ok: false, last: last });
      }
    }
    function frame() {
      if (done) { return; }
      step();
      if (!done) { requestAnimationFrame(frame); }
    }
    observer.observe(document, { subtree: true, childList: true, attributes: true, characterData: true });
    step();
    if (!done) { requestAnimationFrame(frame); }
  });
})()
