(function () {
  'use strict';
  // ADR 0011 section 4, "Injections": runs at the start of every new document, so a violation on a page
  // that is then navigated away from is still reported (through the binding, to the harness).
  var report = globalThis.__wlReport;
  var stringify = JSON.stringify;
  var apply = Reflect.apply;
  document.addEventListener('securitypolicyviolation', function (e) {
    try {
      apply(report, globalThis, [stringify({ k: 'csp', d: String(e.violatedDirective), u: String(e.blockedURI) })]);
    } catch (err) { /* nothing left to tell */ }
  }, true);
})();
