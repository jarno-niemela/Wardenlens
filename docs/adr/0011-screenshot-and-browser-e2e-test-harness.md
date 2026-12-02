# 0011. Screenshot and browser e2e test harness

- Status: proposed
- Date: 2026-12-02
- Ticket: #277 (epic #17)
- Amends: ADR 0004 section 8 (crate map: one dev-only leaf crate, `e2e`; the back-reference is in ADR 0004). ADR 0002 is not
  amended: it records camera protocols and says nothing about test harnesses.
- Revised after review rounds 1 (security, reviewer, adversary): see "Review history" at the end.

Cameras are referred to by inventory id only; this ADR needs none. Hosts in examples are loopback (`127.0.0.1`,
`127.0.0.2`) or `foreign.test`, and every page, font and video in "Measurements" is synthetic (ARCH-7). Facts about
`chromiumoxide` were read from the crates.io index and `cargo info` on 2026-12-02 and from a throwaway scratch project
(see "Measurements"); `headless_chrome`, `fantoccini`, Playwright and Puppeteer were **not fetched** (owner ruling for
this spike) and are judged from their public descriptions only, which each place says. Anything not measured says so.

## Context

Epic #17 builds the web UI (ADR 0010: a Leptos WebAssembly client served as a content-hashed bundle with a strict CSP).
Component code is not host-testable (ADR 0010 section E), so the only tests that see a rendered page are browser tests.
They have to answer five questions:

- how a Rust test drives the host's headless Chrome (Google Chrome 158.0.8127.36 at `/usr/bin/google-chrome`; there is
  **no chromedriver** on the host) without a Node toolchain or a network install;
- how screenshots stay byte-stable enough to compare with committed baselines, and how a human blesses a change;
- what the pages talk to, so the contract under test is the real one (ADR 0004 section 3, ADR 0009, ADR 0010 section 7);
- how a test proves that nothing leaves loopback, and that the page's own CSP (ADR 0010 section 5) is untouched by the
  harness (the CSP check of ADR 0010 M1 and risk list needs "zero `securitypolicyviolation` events");
- what the gate does when Chrome is absent, and what a synthetic H.264 fixture looks like for the live and playback tests
  of ADR 0008 (no site footage may be committed, ARCH-7).

Standing constraints: TEST-5 (no real clocks, network or sleeps; a real clock only as a hang guard), ARCH-1..7, the
workspace `unsafe_code = "forbid"`, and ADR 0010's rule that the host `cargo test --workspace` never compiles Leptos.

## Options

### A. Driver

1. **`chromiumoxide` 0.9.1 (CDP over a WebSocket, tokio).** Measured (M1 to M4): it launches the installed Chrome 158,
   keeps the sandbox, drives it, takes screenshots, intercepts requests, emulates media and viewport, and waits inside the
   page. Cost: 119 crates in its tree, 21 of them not in `Cargo.lock` at the same name and version and 19 after `http` and `hyper` unify with the locked versions (M7). Chosen.
2. `headless_chrome` (blocking CDP driver). **Not fetched; judged from its documentation only.** A blocking API sits badly
   with the harness, whose backend (the real router, the fake server) is async and runs on the test's own runtime, so every
   call would need a thread bridge; no measurement exists for Chrome 158. Rejected on that reasoning only. It is the
   fallback if `chromiumoxide` is ever abandoned (risk 3).
3. WebDriver through `fantoccini` plus chromedriver. **Not fetched.** `which chromedriver` finds nothing on the host (M1),
   and chromedriver must match Chrome's version exactly, so it is a second binary to download from the network and to keep
   in step on every Chrome update. Rejected.
4. Playwright or Puppeteer. Node toolchain and a network install of the package and often of its own browser build. Rejected:
   a Rust driver works (M1), so the epic needs no second language runtime.
5. **`google-chrome --headless --screenshot` / `--dump-dom` driven from shell** (the method of ADR 0010 M1). Rejected for the
   harness: no clicks, no keyboard, no accessibility tree (ticket #285 needs all three), no per-request interception, and
   waiting is done with `--virtual-time-budget`, which ADR 0010 M1 found flaky for timer-based checks. It stays right for
   one-off probes.

### B. Backend the pages talk to

1. **The real `wardenlens-api` router (the ADR 0010 section 5 serving layer included) over in-memory fakes of the core
   ports, listening on `127.0.0.1:0`.** Chosen: the wire contract, the CSP and security headers, the cookie, CSRF and
   `Origin` rules and the route table are the production code; only the stores and clocks are fakes (ARCH-3 already lets
   the api crate take them as generics).
2. A static mock server returning canned JSON. Rejected: it duplicates the contract and drifts from `docs/openapi.json`;
   a header or cookie bug in the real router would never show.
3. The real `wardenlens serve` binary on a temporary config. Rejected: it needs a vault, an index and real files, uses the
   real clocks, links everything, and is one step from the production paths the standing constraints forbid touching.

### C. Comparing images

1. **Compare PNG bytes first; on a difference decode both and compare per pixel with a documented tolerance (section 6).**
   Chosen. Needs a PNG decoder crate (not in `Cargo.lock` today; section 10).
2. Exact byte equality only. Rejected: a Chrome patch release may move an anti-aliased pixel; the gate would then fail on a
   change nobody can see.
3. Comparing inside the browser (decode with `createImageBitmap`, diff on a canvas, no decoder crate). Rejected: the
   comparison logic could not be unit-tested natively and would be JavaScript the CSP of ADR 0010 section 5 cannot carry.

## Decision

**A dev-only workspace crate `crates/wardenlens-e2e` drives the host's headless Chrome with `chromiumoxide` over CDP. Chrome
runs with a fresh short-path temp profile, the sandbox on, a bundled font set, fixed viewport and device scale factor,
animations frozen, a scrubbed environment, no proxy, a host-resolver rule that makes every host except `127.0.0.1` unresolvable,
request interception, WebSocket and CSP-violation reporting that fail the test that made them, and the production CSP as the
block for WebSockets to other loopback ports. Pages are served by the real `wardenlens-api` router over
in-memory fakes of the core ports and the ADR 0010 bundle, with a fixed injected clock. The harness waits on DOM
conditions, never sleeps. Baselines are PNGs under the crate, compared with a per-channel tolerance of 2 and no mismatched
pixel, rewritten only with `WARDENLENS_BLESS=1`. `scripts/gate-ui` runs the browser tests after `scripts/ui-build` and
fails, never skips, when Chrome is missing.**

### 1. Crate and dependency direction

- `crates/wardenlens-e2e`, `[lints] workspace = true`, **depends on `wardenlens-core` and `wardenlens-api` only** (ADR 0004
  section 8: the api crate gets its stores as generics, so the fakes live in the e2e crate). **Nothing depends on it**, it
  is a leaf like `cli` but not linked into the `wardenlens` binary (ADR 0004 amendment: one row, `e2e`).
- Chrome drivers, the PNG decoder and the fonts are `[dependencies]` of this crate only. `tokio` and `hyper` are already in
  `Cargo.lock`. The Leptos crate stays wasm32-only; the e2e crate never compiles it, it serves the **built bundle**.
- **Tests that need Chrome and a bundle carry `#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]`**, and
  `scripts/gate-ui` runs them with `cargo test -p wardenlens-e2e --locked -- --ignored` (section 9). Why `#[ignore]` and not a
  cargo feature with `required-features`: the gate's `test` step uses `--all-features`, which would switch the feature on and
  run the browser tests before the bundle exists. The harness's own unit tests (tolerance, bless logic, Chrome discovery,
  the argument list) are ordinary tests and run in the workspace `test` step with no Chrome.
- **The fakes are written once, in this crate, for exactly the parameters of the router constructors as they stand** (`crates/wardenlens-api/src/lib.rs`):
  `router_with_sessions(store: Arc<S: TokenStore>, directory: D: CameraDirectory, status: C: CameraStatus, storage: T:
  StorageStatus, recordings: R: SegmentLister, files: F: SegmentFiles, sessions: SessionPorts<U, SS>)`, where
  `SessionPorts { users: U: SessionUsers (= UserStore + UserAdmin), sessions: SS: SessionStore, config: SessionConfig, clock:
  Arc<dyn Clock + Send + Sync>, ui: Option<UiAssets> }`. `MonotonicClock`, the event ports and the live ports are **not**
  router parameters today; a fake for one is added when a route takes it. If `wardenlens-api`'s own tests already hold
  equivalent fakes, #285 states that in its PR and a follow-up moves them to one shared place; this ADR does not decide that.
- **Paths never depend on the working directory.** Everything the harness reads or writes is anchored to the workspace root
  (`Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")`) or, for build output, to `CARGO_TARGET_DIR` when set and
  `<workspace root>/target` otherwise: the diff images go to `<target>/e2e/`, the bundle is read from `$WARDENLENS_UI_DIST`
  (default `<target>/ui/dist`), baselines and fixtures from the crate directory. A relative `WARDENLENS_UI_DIST` is resolved
  against the workspace root, not against the crate directory `cargo test` runs in (that directory is where a relative path
  went wrong in the round 1 probes).

### 2. Finding, validating and launching Chrome

**Discovery.** The harness does not use `chromiumoxide`'s PATH auto-detection (it would pick up any Chromium of any
version). It uses, in order: `$WARDENLENS_CHROME`; then the fixed list `/usr/bin/google-chrome`, `/usr/bin/google-chrome-stable`,
`/usr/bin/chromium`, `/usr/bin/chromium-browser`. **If `WARDENLENS_CHROME` is set, it alone is used**: a wrong value is an
error, never a silent fallback to another binary.

**Validation, before any launch** (`chromiumoxide`'s own errors name neither the path nor the variable, M5):

1. the path exists, is a regular file and is executable (`std::fs::metadata`, mode bit `0o111`);
2. `<chrome> --version` with a **5 s** wall-clock hang guard prints a product name followed by `<major>.<minor>.<build>.<patch>`:
   `Google Chrome 158.0.8127.36` was measured (35 ms, M5); `Chromium` and `Google Chrome for Testing` are accepted by taking
   the first dotted four-number group after any product text (the Chrome-for-Testing form is **not** verified here, it is not
   installed); the major is recorded and compared with `baselines/CHROME_VERSION` (section 6);
3. any failure prints one line that **names the variable**, the path or the list tried, and the observed cause (ERR-6), for
   example `wardenlens-e2e: cannot run Chrome: WARDENLENS_CHROME=/nonexistent/chrome: No such file or directory (os error 2);
   install Google Chrome or set WARDENLENS_CHROME to a Chrome or Chromium executable (ADR 0011)`.

**One source of truth.** This Rust validation is the only Chrome check. `scripts/gate-ui` does **no** shell pre-check; it runs
the tests and relies on the harness message, which reaches the developer unchanged (section 9). (ADR 0008 section 11's browser
script looks for `$WARDENLENS_CHROME`, then `google-chrome`, then `chromium` in `PATH` and skips when none is found; this
harness has the stricter fixed list above and never skips. The two are not unified here; follow-up F1.)

**Launch.** The harness **starts Chrome itself** with `std::process::Command`, a cleared environment (below),
`--remote-debugging-port=0`, the arguments below and stderr piped, reads the `DevTools listening on ws://127.0.0.1:<port>/...`
line from stderr (hang guard 8 s), and attaches with `chromiumoxide`'s `Browser::connect`. Reason: `BrowserConfig` can add
environment variables to the child (`.env`) but, as far as the 0.9.1 `launch` code read in round 1 shows (`cmd.envs(envs)`
and nothing else), cannot clear the inherited ones, and the round 1 probes showed what the inherited environment does
(M9, M10). Chrome is killed on drop. **Never `--no-sandbox`**. The measured process tree (M1) has no `--no-sandbox` flag and every renderer and the sandboxed utility
process shows `Seccomp: 2` and `NoNewPrivs: 1` in `/proc/<pid>/status`. If Chrome cannot start with the sandbox (a root
container without user namespaces), the failure is reported with Chrome's own stderr and the test fails; the harness has no
option to turn the sandbox off.

- **Profile and temp path.** A fresh `tempfile` directory per browser **under the short base** `<base>`, deleted at the end
  (also on failure). **The base must be short:** Chrome creates `<TMPDIR>/com.google.Chrome.XXXXXX/SingletonSocket` and a Unix
  socket path is limited to about 107 bytes; a long `$TMPDIR` aborted Chrome with `Socket path too long` (M1). `<base>` is
  `std::env::temp_dir()` when that path is at most 40 bytes and `/tmp` otherwise, and the profile, the generated
  `fonts.conf` and Chrome's `TMPDIR` are all inside it.
- **Environment allow-list.** The child gets exactly `PATH` (copied), `HOME` (the profile directory), `TMPDIR` (`<base>`) and
  `FONTCONFIG_FILE` (section 5), nothing else: no `LANG`, `LC_*`, `LANGUAGE`, `TZ`, `http_proxy` and its relatives, `DISPLAY` or
  `XDG_*`. A unit test builds the environment from a parent that holds `TZ`, `LANG`, `LC_ALL`, `LANGUAGE`, `http_proxy`,
  `https_proxy`, `all_proxy` and `HTTP_PROXY` and asserts none of them is in the child's set.
- **Debug port exposure (residual risk).** The CDP socket is a loopback TCP port with no authentication; any local process of any
  user on the host can reach it for the few seconds a test runs. The harness assumes a **single-user development host or a
  CI container** (the same assumption the gate already makes for the vault). A pipe transport (`--remote-debugging-pipe`, which
  Chrome 158 supports with the sandbox kept, M9) would remove the exposure, but `chromiumoxide` 0.9.1 has no pipe transport as
  far as was read; follow-up F2.
- **Argument keys have no leading dashes.** `chromiumoxide`'s `.arg("--x=y")` produced `----x=y` on the Chrome command line
  (M1) and Chrome silently ignored it. Every harness argument is written `.arg("x=y")`, and a unit test builds the final
  argument list and asserts that none starts with `---` and that `no-sandbox` is absent.
- **Arguments the harness adds** (on top of `chromiumoxide`'s defaults, which already include `--disable-background-networking`,
  `--disable-extensions`, `--enable-automation`, `--ozone-platform=headless` and `--use-angle=swiftshader-webgl`, M1):
  `host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE 127.0.0.1`, `force-device-scale-factor=1`, `font-render-hinting=none`,
  `force-color-profile=srgb`, `disable-lcd-text`, `disable-gpu`, `disable-smooth-scrolling`,
  `run-all-compositor-stages-before-draw`, `lang=en-US`, **`no-proxy-server`**, **`disable-component-update`**. (The spike let
  `chromiumoxide` add its defaults; the harness that starts Chrome itself adds them explicitly, so the list in the unit test is
  the whole list, and it contains `--disable-background-networking`, `--disable-extensions` and the other defaults named
  above.) `no-proxy-server` makes Chrome ignore every proxy variable and setting (M9); `disable-component-update` stops the
  component updater (M9).
- **The defaults the M2 numbers were measured with** (printed from `/proc/<pid>/cmdline` in the spike, M1): `disable-client-side-phishing-detection`,
  `disable-component-extensions-with-background-pages`, `disable-sync`, `metrics-recording-only`, `headless=new`,
  `disable-prompt-on-repost`, `disable-background-timer-throttling`, `disable-hang-monitor`, `mute-audio`,
  `disable-renderer-backgrounding`, `hide-scrollbars`, `disable-default-apps`, `enable-automation`,
  `disable-background-networking`, `use-mock-keychain`, `disable-popup-blocking`, `no-first-run`, `disable-dev-shm-usage`,
  `disable-extensions`, `disable-breakpad`, `enable-blink-features=IdleDetection`, `disable-backgrounding-occluded-windows`,
  `disable-ipc-flooding-protection`, `password-store=basic`, `noerrdialogs`, `ozone-platform=headless`,
  `ozone-override-screen-size=800,600`, `use-angle=swiftshader-webgl`, `enable-features=NetworkService,NetworkServiceInProcess`,
  `disable-features=TranslateUI`. The harness lists them explicitly; **#285 repeats the ten-shot, two-run and four-concurrent-run
  comparison of M2 with the harness's own list before the first baseline is blessed**, because the byte-stability was measured
  with `chromiumoxide`'s list and the probes of M9 to M13 with a shorter one.
- **The argument-list unit test** builds the final argument list and asserts: no entry starts with `---`; `no-sandbox` is absent;
  `no-proxy-server` and `disable-component-update` are present; **the list contains exactly one entry equal to
  `host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE 127.0.0.1`** (byte for byte; a changed rule, a second rule or a missing one
  fails), and none whose key is `host-resolver-rules` otherwise.
- **Timeouts (hang guards, TEST-5 (a)):** launch 8 s (the measured launch is 0.2 to 0.3 s warm and 0.8 s cold, M1), each
  wait 20 s (section 5, item 6), **each test 60 s**.

### 3. No network: layers, and what each one really stops

Measured with a loopback stand-in for "a foreign host" (M1): a second tiny server on `127.0.0.2` is reachable from the page
unless blocked, and the name `foreign.test` is mapped to it in the control run. Four configurations, same page (an image, a
`fetch` and a `WebSocket` to `127.0.0.2`, an image from `foreign.test`):

| configuration | requests that reached the foreign server |
|---|---|
| none (control) | all four: `/ip.png`, `/ipf`, `/name.png`, `/ws` |
| resolver rule only | **none** (IP literals and names are both refused: `net::ERR_NAME_NOT_RESOLVED`) |
| request interception only | `/ws`: **the WebSocket handshake leaks**; the three HTTP requests were failed (`net::ERR_BLOCKED_BY_CLIENT`) |
| both | none |

Every test runs with **all** of the following; there is no way to turn a layer off:

1. **Host-resolver rule** `MAP * ~NOTFOUND , EXCLUDE 127.0.0.1`: every name and every IP literal except `127.0.0.1` is
   unresolvable, WebSockets included. It does **not** distinguish ports: it cannot stop a request to `127.0.0.1:<other port>`
   (another local service, for example the NVR's own port).
2. **`no-proxy-server`, `disable-component-update` and the scrubbed environment** (section 2). Without them, a proxy variable in
   the environment sent the WebSocket `CONNECT`, the foreign `GET`s **and Chrome's own update and Google traffic** to the
   proxy, bypassing the resolver rule (adversary round 1, M9; the probes used a fake proxy on loopback that never forwarded).
3. **Request interception** (`Fetch.enable` on every request): `http`/`https` requests to anything but the origin
   `http://127.0.0.1:<test port>` are failed with `BlockedByClient` and **logged**. `data:` and `blob:` URLs are not network
   requests and are allowed (the production CSP admits `data:` images and `blob:` media and images, ADR 0010 section 5); whether
   `Fetch` pauses them was **not measured**; every other scheme (`file:`, `ftp:`, `chrome:`, `chrome-extension:`, `filesystem:`,
   `about:` other than `about:blank`) is logged as a violation. Interception does **not** see WebSockets (table above).
4. **WebSocket reporting.** `Network.webSocketCreated` is enabled; **any URL other than `ws://127.0.0.1:<test port>/...` (and
   `wss` never occurs) is a violation**. Measured (M11): without a CSP, a WebSocket to another loopback port was created, was
   reported by `webSocketCreated` and reached the other listener; interception saw nothing of it.
5. **The production CSP is the real block for WebSockets to other loopback ports.** Fixture pages and planted pages are
   **served by the real router with the production CSP** (section 4), whose `connect-src 'self'` refuses a WebSocket to
   another port: measured (M11), the other listener received nothing, no `webSocketCreated` fired, and a `connect-src`
   violation was reported. **Plainly: neither the resolver rule nor interception narrows a WebSocket to the test port; that is
   covered by the CSP plus detection, not by the resolver.** A planted page served with a weaker policy, or a CSP that grows a
   wider `connect-src`, is caught by the next item only if the socket is actually created.
6. **CSP violations fail the test** (section 4, "Injections").

At the end of every test the harness fails it if any of these logs is non-empty (not at the first entry, so the message lists
all of them): blocked or disallowed requests, unexpected WebSockets, CSP violations. A test that wants to show a block works
registers the expected entry and asserts it appears; it never turns a layer off.

**Planted tests #285 must contain** (each plants the behaviour in a fixture page served by the harness and asserts the failure
message names it): (a) a **foreign WebSocket** (`ws://127.0.0.2:<port>`); (b) a **WebSocket to another loopback port**, once under
the production CSP (blocked, violation reported) and once from a page served **without** CSP by the harness's own listener
(created, `webSocketCreated` reports it, the test fails); (c) a **proxy environment variable** in the test process (`http_proxy`
set to a loopback listener that records everything): the listener receives nothing and the harness's environment test passes;
(d) a **`TZ`/`LANG` variance check**: with `TZ=Pacific/Auckland` and `LANG=fi_FI.UTF-8` in the test process, the page's
`new Date().toString()` equals the UTC rendering, `Intl.DateTimeFormat().resolvedOptions()` reports `UTC` and `en-US`, and
`navigator.language` is `en-US`; (e) a **CSP violation before navigation**: a page with an inline script that is then navigated away
from still fails the test (section 4).

Not measured, stated as such: Chrome's **browser-process** traffic with no proxy variable set (the resolver rule applies to the
network service and `--disable-background-networking` and `disable-component-update` are set, but no packet capture was taken);
`wss:` (the loopback test server is plain HTTP, which ADR 0009 section 8.1 allows on loopback).

### 4. The backend for pages

- **One router, one listener, one `World` and one fake clock per test**, on the test's own tokio runtime (`#[tokio::test]`),
  listening on `127.0.0.1:0` and dying with the test. Nothing mutable is shared between tests. (A server shared per file
  was rejected after round 1: the first `#[tokio::test]` runtime to finish takes the shared listener with it and every later
  test gets `ConnectionRefused`; and a shared `World` contradicts per-test state under parallel tests.) A `OnceLock` holds
  only **process-wide immutable data**: the bundle's file bytes, the parsed baselines index, the Chrome validation result.
  The router is the real `wardenlens-api` router built by `router_with_sessions` with `ui: Some(UiAssets)` loaded from
  `$WARDENLENS_UI_DIST` (section 1 for the path rule); because the router adds the CSP and the other headers (ADR 0010 section
  5), **every page in the suite is rendered under the production CSP**. A missing or invalid bundle fails the test with the
  `ui-build` command in the message.
- **Browsers: one Chrome per test, at most `E2E_BROWSERS = 2` at a time**, enforced by a process-wide `tokio::sync::Semaphore`
  the test takes before launching and releases after Chrome is killed. Why 2 and a constant: the host has 4 cores and its gate
  shares them with cargo and other work (load averages of 8 to 10 were seen while writing this ADR); four concurrent
  ten-shot runs still produced byte-identical PNGs but took 2.6 s instead of 1 s each (M2), so determinism does not depend on the
  number, only wall time and memory do, and two Chromes keep the 8 s launch and 20 s wait guards meaningful under load. Memory
  per Chrome was **not measured**. `E2E_BROWSERS` is one named constant in the harness; it is not an environment knob.
- The server is plain HTTP on loopback, which ADR 0009 permits (TLS is mandatory off loopback only); the browser's `Origin`
  is `http://127.0.0.1:<port>`, the same as the `Host`, so the `Origin` rule (ADR 0009 R1) is exercised for real.
- **State and users.** State is the in-memory fakes, seeded per test through a builder (`World::new().with_user("viewer-1",
  Role::Viewer)...`). **The users and cameras are synthetic** (inventory ids such as `cam-a`, names such as `Synthetic camera
  A`, a documented test password that is not a credential for anything). **The seeded user's password hash is a committed,
  synthetic, precomputed PHC string** (`crates/wardenlens-e2e/fixtures/synthetic-user.phc`) at `Cost::CURRENT` (the Argon2id cost of ADR 0009;
  the constant in `crates/wardenlens-api/src/password.rs` is authoritative),
  held by the fake `SessionUsers`. **Login still goes through the real verify** in `wardenlens-api`: the page posts the
  synthetic password to the real login route, the real codec checks it against the constant. **No change to the
  `wardenlens-api` public surface**: `PasswordCodec` and `Cost` are `pub(crate)` today, which is why the e2e crate cannot call
  the hasher, and it does not need to.
  - **Generation command**, documented in the file's neighbour `fixtures/README.md` and run by a maintainer, not by the gate:
    an `#[ignore]`d unit test in `wardenlens-api` (`password/tests.rs`, where `Cost` is visible) that hashes the documented
    synthetic password with `Cost::CURRENT` and prints the PHC string:
    `cargo test -p wardenlens-api --locked -- --ignored --nocapture prints_synthetic_phc`.
  - **A `Cost::CURRENT` change must regenerate the constant.** A **unit test in `wardenlens-api`** (it can see `Cost`) reads
    `../wardenlens-e2e/fixtures/synthetic-user.phc` (the cross-crate read the UI crate's `ui-routes.txt` test already makes) and
    asserts the PHC string's `m`, `t`, `p` and algorithm equal `Cost::CURRENT`; a mismatch fails the **normal** gate with the
    generation command in the message, so the e2e crate cannot drift silently. #285 adds both tests.
- **Clock.** `Clock` is a fake fixed at **2026-01-15T12:00:00Z** and moves only when the test calls `world.advance(d)`. The
  page's own `Date` is frozen by a script registered with `Page.addScriptToEvaluateOnNewDocument` that holds the instant in one
  variable and exposes a setter (M6: `Date.now()` returned `1768478400000` and `new Date().toISOString()` returned
  `2026-01-15T12:00:00.000Z`, with zero violations under the ADR 0010 CSP). **The page clock follows `world.advance`**: the
  harness, in the same call, evaluates the setter in the current document **and** re-registers the init script with the new
  instant for later navigations (re-injection at the new instant; the server and the page can therefore never disagree by more
  than the call). **Timers and `requestAnimationFrame` are real, not virtualised** (CDP virtual time is experimental and ADR 0010
  M1 found it flaky), so **a timer that reads `Date` sees a frozen clock between two `advance` calls**: a countdown or a
  "5 minutes ago" label updates only when the test advances and then waits for the DOM result, and a polling loop is not
  driven by elapsed time. That is a **known limit**; a test never asserts "after N ms".
- **Time zone and locale.** Chrome's time zone and locale come from its environment, which the allow-list empties; the harness
  also calls `Emulation.setTimezoneOverride { timezoneId: "UTC" }` and `Emulation.setLocaleOverride { locale: "en-US" }`.
  Measured (M10): with the overrides alone, `LANG=fi_FI.UTF-8` still left `navigator.language` at `fi-FI`; with the cleared
  environment and the overrides, a `TZ=Pacific/Auckland` or `TZ=America/New_York` and `LANG=fi_FI.UTF-8` parent produced the
  UTC and `en-US` rendering.
- **Injections stay outside the page CSP, and a CSP violation fails the test.** CDP-registered scripts, `Runtime.addBinding` and
  inspector style sheets are not subject to the page's `Content-Security-Policy` (M6: neither the script nor the sheet produced a
  `securitypolicyviolation` event, and the positive control, an inline `<script>` planted on a second page, produced exactly
  one: `script-src-elem`). The harness therefore **never** calls `Page.setBypassCSP`. **Reporting survives navigation**:
  `Runtime.enable` and `Runtime.addBinding { name: "__wlReport" }` once per page, and the init script (which runs at the start of
  every new document) adds `document.addEventListener('securitypolicyviolation', e => __wlReport(JSON.stringify({d:
  e.violatedDirective, u: e.blockedURI})), true)`; the Rust side collects `Runtime.bindingCalled` events for the whole test (M11:
  a violation on a page that was then navigated away from was still reported, and so was a `connect-src` violation). **Any
  event fails the test** at its end, with the directive and blocked URI; a violation can only be expected by a test that
  registers it (the planted test (e) of section 3). This replaces the round 1 design (`window.__violations`, read at the end),
  which lost every violation on a page that had been navigated away from.

### 5. Determinism

The harness sets all of the following before each shot; M2 measures each.

1. **Viewport and device scale factor.** `Emulation.setDeviceMetricsOverride { width, height: 800, deviceScaleFactor: 1,
   mobile: false }` plus the `force-device-scale-factor=1` flag. Screenshots are the viewport (`width x 800`), full-page only
   when a test asks.
2. **Theme.** `Emulation.setEmulatedMedia` with `prefers-color-scheme: light|dark`. The UI follows the media query by
   default; an explicit toggle, if it is ever added, gets its own test and sets `data-theme` (not decided here).
3. **Fonts: a bundled font set through a private fontconfig file.** The harness copies nothing at run time; it writes a
   `fonts.conf` into the temp profile that lists **only** `crates/wardenlens-e2e/fonts/` (Liberation Sans regular and bold,
   Serif regular, Mono regular, SIL OFL 1.1; about 1.5 MB, licence file beside them), aliases `sans-serif`, `serif` and
   `monospace` to them, and **appends `Liberation Sans` as the last family of every pattern** so an unknown family falls back
   to a bundled font, then starts Chrome with `FONTCONFIG_FILE=<that file>` and a `cachedir` inside the profile. Measured
   with `CSS.getPlatformFontsForNode`: with it, a page asking for `Noto Sans` got `Liberation Sans` and `monospace` got
   `Liberation Mono`; without it Chrome used the system `Noto Sans` and `DejaVu Sans Mono` (M3). Without the append, an
   unknown family fell to `Liberation Mono`, still host-independent but surprising; the append fixes it (measured, M3).
   A different system fontconfig also changed the pixels of the same family (M3), which is why the private file, not just
   the same font files, is part of the decision. Not measured: another distribution's fontconfig version.
   (Why not `@font-face` from the test server: the UI's CSS is the product's, and a test must render what ships; the
   harness changes the host's font resolution, not the page.)
4. **Animations frozen, in three layers.** (a) `prefers-reduced-motion: reduce` is emulated, and **the UI's stylesheet must
   contain** `@media (prefers-reduced-motion: reduce) { *, *::before, *::after { animation: none !important; transition:
   none !important; } }` (a requirement on #283/#285, also correct for users); (b) after every navigation the harness creates
   an **inspector style sheet** (`CSS.createStyleSheet` + `CSS.setStyleSheetText`) with the same rule plus
   `caret-color: transparent` (a blinking caret is a timer); (c) **immediately before every screenshot** (and once after the
   readiness wait) the harness freezes the **Web Animations** through the Animation domain and the document: `Animation.enable`
   and `Animation.setPlaybackRate { playbackRate: 0 }` once, then `document.getAnimations().forEach(a => { a.pause();
   a.currentTime = 0 })` (the "seek to 0"; it also covers an animation created by script after the readiness wait). Measured
   (M12): with (a) and (b) only, `element.animate()` animations still moved and three consecutive shots all differed;
   `setPlaybackRate 0` **alone** also left them differing; with (c) three shots were identical. A **harness test asserts, at
   every shot, that `document.getAnimations()` is non-empty only with every `playState` equal to `paused`, and that the page
   holds no SMIL element** (`animate`, `animateTransform`, `animateMotion`, `set`). Round 1 measured, earlier: with animation
   left on, two shots of the same page differed, and the same pair repeated in a second run (the picture depends on how many
   frames were drawn before the shot, not on the page); with all off, every shot was identical (M2).
   **UI rules, binding on #283 onwards, #297 first:** (i) **no SMIL** (`<animate>` and relatives) in UI pages; (ii) **no
   animation-frame-driven canvas** (a canvas redrawn from `requestAnimationFrame` has no animation object to freeze; the harness
   cannot make it stable). A UI that needs such a thing renders it behind a test-controlled switch and that page is not
   screenshotted while it runs. (The SMIL clock can be paused with `svg.pauseAnimations()` and `setCurrentTime(0)`, M12, but the
   rule is "none", not "pausable".) A test that needs a hover or focus ring screenshots it after the `data-wl-ready` condition of
   item 6.
5. **GPU.** `disable-gpu` is passed. On this host omitting it gave the same bytes (M2); it is kept for hosts with a GPU and a
   different driver stack. Not measured on any other host.
6. **Waits: DOM conditions, never sleeps.** The harness has one primitive, `wait_for(js_condition)`: it evaluates, with
   `awaitPromise`, a promise that resolves when the condition is true, **checked now, on every `MutationObserver` callback and
   on every animation frame** (a `requestAnimationFrame` loop, not a timer: it is not a sleep, and it ends when the condition
   holds). The animation-frame re-check is needed because state set in a microtask after the last DOM change raises no
   mutation: the round 1 probe's mutation-only wait hung to its guard although the condition had been true for 5 s (M13; with the
   animation-frame re-check the same page resolved). **The wait guard is 20 s** (a hang guard, TEST-5 (a)) and the per-test
   timeout 60 s, so a wait that never resolves fails with its own message before the test timeout; the message lists the
   requests still in flight. The shell exposes readiness as **`data-wl-ready="<route>"` on `<html>`**, set after the route's
   first data load has rendered (#285 adds it to the UI, a plain attribute, which the CSP allows: only the `style` attribute is
   blocked, ADR 0010 M1). **The in-flight request count is kept on the Rust side** from the CDP events
   `Network.requestWillBeSent` (+1), `Network.loadingFinished` and `Network.loadingFailed` (-1), keyed by `requestId`
   (`Network.requestServedFromCache` and redirects keep the same id); the screenshot waits for the count to be zero, for
   `await document.fonts.ready` (evaluated **separately**, as its own awaited promise, not folded into the condition) and for the
   readiness attribute. Focus and keyboard tests also wait on the accessibility tree, not on time.
7. **Video in screenshots.** A `<video>` is **paused and seeked to a fixed time, and the harness waits for `seeked` plus
   `requestVideoFrameCallback`** before the shot: the callback is registered **before** the seek (a callback registered after the
   frame was presented never fires, M13) and the `seeked` listener likewise; if the video is already paused at the fixed time
   nothing is awaited. The fixed time for the section 8 fixture is **0.5 s (frame 5 of the 10 fps pattern)**. Measured (M14): a
   playing video gave three different shots (`currentTime` 0.11, 0.21, 0.30); with the pause, seek, `seeked` and callback,
   three identical shots at `currentTime` 0.5. This is the one method for every page; **masking the video region is not
   used** (a page that cannot show a still frame is not screenshotted).

### 6. Baselines, tolerance, blessing

- **Location.** `crates/wardenlens-e2e/baselines/<page>.<width>.<theme>.png`, for example `shell.360.light.png`, plus one
  file `baselines/CHROME_VERSION` holding the full version string the set was blessed with. Baselines are committed PNGs as
  Chrome produced them (no re-encoding, so the byte fast path works).
- **Comparison.** Same dimensions, else fail. If the bytes are equal: pass. Otherwise both are decoded to RGBA8 and a pixel
  **matches when every channel (R, G, B, A) differs by at most `CHANNEL_TOLERANCE = 2` (of 255)**; the test **fails if any
  pixel does not match** (`MAX_BAD_PIXELS = 0`). Both constants live in one module with a table test (delta 2 passes, delta 3
  fails, one bad pixel fails, a size difference fails, a blank image against a real one fails). The measured spread on this
  host is **0**: ten shots were byte-identical in two runs and under four concurrent runs (M2). The tolerance only absorbs a
  Chrome patch release; it is deliberately not a percentage, because a percentage would let a small real regression
  (a missing icon) pass.
- **Failure output.** On mismatch the harness writes `<target>/e2e/<name>.actual.png` and `<name>.diff.png` (`<target>` as in section 1) (mismatched pixels in
  red over a dimmed actual) and the message gives the count, the bounding box and the blessing command. A Chrome **major**
  different from `CHROME_VERSION` does not change the verdict; it adds `baselines were blessed with Chrome 158, this is 159:
  re-bless if the diff is only anti-aliasing` to the failure.
- **Blessing.** `WARDENLENS_BLESS=1` (**exactly `1`**, the convention of the OpenAPI snapshot test, ADR 0004 section 3) rewrites
  a baseline **only when its comparison failed or it does not exist** (so Chrome noise inside the tolerance never churns a
  commit), writes atomically (temp file, rename), and prints each file it wrote. **`CHROME_VERSION` is rewritten only by a
  full bless** (a run that blesses every baseline of the set); a **partial re-bless** (a subset of tests, or a filter) leaves
  it untouched and prints that the set now holds baselines from two Chrome builds. Without it a
  missing baseline fails and names the command; **the harness never writes a baseline otherwise.** Blessing is refused when
  `CI=true` or `GITHUB_ACTIONS` is set.

### 7. The matrix

Widths **360, 768, 1280, 1920, 2560** at height 800, device scale factor 1, **light and dark** (ten shots per page). A
`Shot::matrix(page, setup)` helper runs the ten in one browser in order, so one launch (0.2 s) is shared. Measured on the
synthetic page (M2): 10 shots in 0.98 s, 143 253 bytes of PNG for the five light shots and 145 095 for the dark ones, between
20 and 37 KB per shot. Pages beyond the shell and the login page add baselines only through their own tickets; the 360 and 768
shots check the bottom tab bar, the others the rail (ticket #285).

### 8. The video fixture

Synthetic: ffmpeg's `testsrc2` pattern (colour bars, a counter, a gradient), **no site footage**.

```
ffmpeg -hide_banner -loglevel error -y -f lavfi -i testsrc2=size=320x180:rate=10:duration=2 \
  -c:v libx264 -profile:v baseline -level 3.0 -preset veryslow -crf 28 -pix_fmt yuv420p \
  -g 10 -keyint_min 10 -sc_threshold 0 -bf 0 -an -fflags +bitexact -flags:v +bitexact -map_metadata -1 \
  -f h264 testpattern-320x180.h264
ffmpeg -hide_banner -loglevel error -y -f lavfi -i testsrc2=size=320x180:rate=10:duration=2 \
  -c:v libx264 -profile:v baseline -level 3.0 -preset veryslow -crf 28 -pix_fmt yuv420p \
  -g 10 -keyint_min 10 -sc_threshold 0 -bf 0 -an -fflags +bitexact -flags:v +bitexact -map_metadata -1 \
  -movflags frag_keyframe+empty_moov+default_base_moof -f mp4 testpattern-320x180.mp4
```

Result (M8): 20 frames, 2 s, 320x180, Constrained Baseline level 3.0, two keyframes (frames 0 and 10), **25 949 bytes**
(Annex B) and **27 002 bytes** (fragmented MP4, `avc1.42C01E`), 53 KB together. The command run twice gave identical bytes
on this host. Chrome 158 reports `canPlayType` `probably` and `MediaSource.isTypeSupported` `true` for it and loads it at
320x180 with duration 2 (M8). **M8 played the file through `<video src>`, not through MediaSource**: it shows that Chrome
decodes this H.264 profile, not that the ADR 0008 `fetch` into MSE path works; the MSE path is exercised by #285's live tests.

**Decision: the files are under the 200 KB bar, so they will be committed, by #285, not by this spike.** This PR is docs-only
and the crate directory does not exist yet; the files, the generation script and the test that pins their SHA-256 arrive
together in #285 (`crates/wardenlens-e2e/fixtures/`). The Annex B stream is the source of truth for the fake live source (it
is split into access units and fed as core frames); the fMP4 file serves playback and clip tests. The pin is the **committed
file's** hash, not a claim that regenerating gives the same bytes: the encoder is the host's `libx264` (core 165 in the
measured run), and another x264 build may differ. Regeneration is a manual, documented act, and a changed file is re-pinned in
the same commit. ffmpeg is a **tool for maintainers, not a gate dependency**: the gate only reads the committed files.

### 9. How `scripts/gate` runs it, and the Chrome-missing policy

`scripts/gate-ui` already builds the bundle (ADR 0010 section 2, #284). **#285 adds one step after `scripts/ui-build`:**

```
export WARDENLENS_UI_DIST="$PWD/target/ui/dist"
cargo test -p wardenlens-e2e --locked -- --ignored        # then the guard below on its summary
```

**Zero-tests guard.** `cargo test` exits 0 when the filter matches nothing (`running 0 tests`), so the exit code proves
nothing. `gate-ui` captures the libtest output, parses every `test result: ok. N passed; ...` line, sums `N`, and **fails unless
the sum is at least the number in the committed file `crates/wardenlens-e2e/expected-tests.txt`** (one line, a decimal
integer). The file is the minimum number of `#[ignore]`d browser tests, raised in the same commit that adds tests; lowering
it needs a reviewed diff (a test deleted by mistake then fails the gate instead of passing silently). Any `FAILED` line, a
missing summary or a sum below the minimum exits 1 with the numbers in the message. A tooling test for `gate-ui` feeds it
canned libtest output (0 passed, N-1 passed, N passed, one failed) and a missing file.

**Chrome check: one source of truth.** `gate-ui` does **no** shell check for Chrome. The harness's Rust validation (section 2)
fails the first test with `wardenlens-e2e: cannot run Chrome: ...; install Google Chrome or set WARDENLENS_CHROME ... (ADR 0011)`,
and `gate-ui` shows the test output, so the developer sees that line unchanged whether the tests ran by the gate or by hand. To
make a missing Chrome one clear failure rather than one per test, the harness validates once per process (a `OnceLock` of the
result) and every test reports the same message. **The step runs in `--quick` as well** (the whole e2e run is a few seconds,
section 7) and offline (`CARGO_NET_OFFLINE` and `RUSTUP_AUTO_INSTALL=0` are already exported by `gate-ui`).

**Policy when Chrome is missing: fail, never skip.**

- **Gate:** exit 1 with the harness message. There is no `SKIP` and no environment variable that turns the e2e step off; a
  skip that an agent can set to get green defeats the gate, and a test that "passes" without a browser is the failure mode of
  ADR 0008's browser script (which prints `SKIP` and exits 0 unless `WARDENLENS_REQUIRE_BROWSER=1` or `CI=true`, ADR 0008 section
  11, its browser-test bullet). That script is **not changed by this ADR**, and its Chrome lookup differs from section 2's (see
  there); follow-up F1 makes `gate-ui` export `WARDENLENS_REQUIRE_BROWSER=1` so it no longer skips inside the gate.
- **Developers:** every other command works without Chrome (`cargo test --workspace` never starts a browser because the
  browser tests are `#[ignore]`d). To pass the full gate on a new host, install Google Chrome (Owner actions) or point
  `WARDENLENS_CHROME` at a Chromium. A missing tool is an environment error to fix, not a condition to hide.
- **A different Chrome major** than the baselines is not an error (section 6): the pixel comparison decides and its message
  tells the developer to re-bless.

**CI, stated as fact (read from `.github/workflows/ci.yml` at `c8a713b`).** The workflow's `rust` job runs `cargo fmt`, `cargo clippy
--workspace --all-targets --all-features --locked`, `cargo test --workspace --all-features --locked` and `cargo doc`; the
`deny` job runs `cargo deny check`; the `tooling` job runs shellcheck, the `scripts/tests` loop and the ticket audit. **CI does not
run `scripts/gate` or `scripts/gate-ui`**: it has no wasm32 target, no `wasm-bindgen-cli`, no UI build and no Chrome step.
Consequences: (1) **#285 does not need #286 first**; #285 merges on the local gate plus the existing CI jobs, and #286 (blocked by
#285, human-only, locked workflow) later adds the Chrome, wasm and e2e steps; there is **no cycle**. (2) What CI does run touches
the new crate: clippy and the `#[ignore]` tests compile, the harness's own unit tests (tolerance, argument list, environment,
bless logic) **run in CI with no Chrome**, and `cargo deny` checks the new dependencies, so the dependency approval of section 10
matters to CI immediately. (3) When #286 adds the browser step it needs a Chrome that can start with the sandbox (section 2) and
a major equal to `baselines/CHROME_VERSION` or accepted by the owner; whether a hosted runner image has Chrome was not checked.
Until then the local gate is the only runner of the browser tests; the PR's verification statuses (`verify/*`) are the second
line.

### 10. New dependencies #285 will ask the owner to approve

None are added by this PR (`Cargo.lock` is unchanged). The list below is the output of the scratch resolution (M7); #285
repeats it from the real workspace and runs `cargo deny check`.

- **`chromiumoxide =0.9.1`, `default-features = false`** (MIT OR Apache-2.0; published 2026-02-25; `rust-version` 1.85;
  tokio only: 0.9 dropped async-std). With its three siblings `chromiumoxide_cdp`, `chromiumoxide_pdl`, `chromiumoxide_types`
  (same version and licence).
- **New crate names** (not in `Cargo.lock`): `async-tungstenite` 0.32.1 (MIT), `tungstenite` 0.28.0, `data-encoding` 2.11.1 (MIT),
  `utf-8` 0.7.6, `futures-timer` 3.0.4 (`MIT/Apache-2.0`), `dunce` 1.0.5 (`CC0-1.0 OR MIT-0 OR Apache-2.0`), `ipnet` 2.12.3,
  `reqwest` 0.13.5, `which` 8.0.6 (MIT). Unlisted licences are `MIT OR Apache-2.0`. Every licence is on the `deny.toml`
  allow list (`MIT`, `Apache-2.0`; `dunce` and the slash-form `futures-timer` have an allowed alternative; the slash form
  was not run through `cargo deny`).
- **Existing crate names that gain a copy** (the spike resolved the newest of each; compared with the lock by name and version):
  third copies of `rand` (0.9.5; the lock holds 0.10.4 and 0.8.8), `rand_core` (0.9.5; 0.10.1 and 0.6.4) and `getrandom` (0.3.4;
  0.2.17 and 0.4.3); second copies of `rand_chacha` (0.9.0; 0.3.1), `sha1` (0.10.7; 0.11.0) and `tower-http` (0.6.11; 0.7.1).
  **`http` (1.6.0) and `hyper` (1.13.0) unify** with the locked 1.5.0 and 1.12.0 (the spike resolved the newest; both satisfy
  the same `^1` requirement), so they add nothing. In total **19 new packages**: 13 new names and 6 added copies. #285 states
  the actual `cargo tree` and `Cargo.lock` diff from the real workspace.
- **A PNG decoder** (section 6): **not fetched, not measured.** The usual choice is `png`; it brings a deflate implementation.
  Neither is in `Cargo.lock`. #285 names the crate, runs the same measurement and asks separately. #285 cannot meet its
  tolerance criterion without one.
- **Font files** (SIL OFL 1.1, from the host's `fonts-liberation` package, whose `copyright` file states the licence): 4
  files, about 1.5 MB, committed under `crates/wardenlens-e2e/fonts/` with the licence text. Not a crate; the owner approves
  the asset and its licence.

## Measurements

All data is synthetic. **What touched the network, stated plainly.** Round 1 made one crates.io fetch of `chromiumoxide` and
its dependencies (`cargo search` and `cargo info` also read the index; `cargo search` ran before the scratch `CARGO_HOME` was
set, so it may have written index cache under the default cargo home). **One control run of the first M1 design tried a TCP
connection to a TEST-NET-2 address (`198.51.100.7:81`) and may have sent a DNS query for a `.invalid` name through the host
resolver**, because with both blocking layers off in the control configuration nothing stopped them; the run hung until it was
killed, and the design was then replaced by the `127.0.0.2` stand-in (M1). Nothing else left the machine in round 1. Nothing
touched the live NVR, docker, `/srv/wardenlens`, `/etc/wardenlens`, port 8080 or a camera. **In review round 2 the adversary's
probes and mine used only fake loopback proxies and loopback listeners on ephemeral ports** (never a real proxy, never port
8080); they drive Chrome over `--remote-debugging-pipe` from standard-library Python with the sandbox kept and the resolver rule
`MAP * ~NOTFOUND , EXCLUDE 127.0.0.1` on. The round 1 scratch project lived under the session scratchpad (`.../scratchpad/277-spike`)
with **its own `CARGO_HOME` and `CARGO_TARGET_DIR`** and was **not** added to the workspace `Cargo.toml` or `Cargo.lock`; its
target directory (830 MB) and cargo home were **deleted** afterwards (so `chromiumoxide`'s 0.9.1 source can no longer be
re-read; statements about it say "as read in round 1"). One exception: Chrome needs a short profile path (M1), so profiles lived
in a short directory under `/tmp` and were deleted. The spike's source (about 330 lines of Rust, four small HTML pages, a font
config) was **not committed**; #285 builds the permanent version, and the descriptions below are the recipe. Host: Linux
7.0.0-44, 4 cores, Google Chrome 158.0.8127.36, cargo 1.100.0, ffmpeg 8.0.1-3ubuntu2.

**M1. Does `chromiumoxide` drive Chrome 158?** Yes. `cargo info chromiumoxide`: latest 0.9.1 (the crates.io index also
lists 0.8.0 with async-std and tokio features; `version = "*"` with a `tokio-runtime` feature resolved to 0.8.0, and
`=0.9.1` with `default-features = false` is the one measured). Scratch `Cargo.toml`: `chromiumoxide = { version = "=0.9.1",
default-features = false }`, `tokio` (`rt-multi-thread`, `macros`, `net`, `io-util`, `time`), `futures`. Commands:
`CARGO_HOME=<scratch>/cargo-home CARGO_TARGET_DIR=<scratch>/target cargo fetch` (3.8 s) and `cargo build` (**1 min 17 s**,
clean, 4 cores, debug). The test server is a 30-line tokio `TcpListener` returning fixed files with `Connection: close`.

| measurement | result |
|---|---|
| browser version through CDP | `Chrome/158.0.8127.36`, protocol `1.3` |
| launch (fresh profile, sandbox on, headless new) | 0.82 s the first (cold) run; 0.21 to 0.30 s in every later run |
| navigate and DOM-ready wait, loopback page | 0.065 to 0.11 s |
| `--no-sandbox` on the command line | absent. Renderer, sandboxed utility: `Seccomp: 2`, `NoNewPrivs: 1`; zygotes `NoNewPrivs: 1` |
| `$TMPDIR` of 105+ bytes | Chrome aborts: `FATAL:process_singleton_posix.cc:315 Socket path too long: <TMPDIR>/com.google.Chrome.XXXXXX/SingletonSocket` |
| `.arg("--host-resolver-rules=...")` | reached Chrome as `----host-resolver-rules=...` and had **no effect**; `.arg("host-resolver-rules=...")` works |
| `which chromedriver` | no output (not installed) |

The four-configuration table of section 3 is this measurement, run with `block control|resolver|intercept|both`. Interception
used the `Fetch` domain (`Fetch.enable`, `Fetch.requestPaused`, `Fetch.continueRequest` for `127.0.0.1`, `Fetch.failRequest`
with `BlockedByClient` for everything else). Failure reasons seen: `net::ERR_NAME_NOT_RESOLVED` (resolver rule) and
`net::ERR_BLOCKED_BY_CLIENT.Inspector` (interception). The first design drove a request at TEST-NET-2 and a `.invalid` name; it
was **removed before the numbers above** because, with a layer off, those requests would have left the host; the loopback
stand-in replaced it. A first control run hung until killed for that reason.

**M2. Screenshot determinism.** Page: a heading, a paragraph, a CSS `@keyframes` bar, a spinner, a 5 s transition and a
dark-mode media query; `Page.captureScreenshot` PNG, viewport 1280x800 unless stated. SHA-256 prefixes (16 hex digits) from
`sha256sum`, per shot:

| configuration | shots (two per run, two runs) |
|---|---|
| no hardening, animations on | 4 shots, 4 different hashes (`cbaf9f5e...`, `9fd58170...`, `f735efe1...`, `fc6b3b1a...`) |
| hardened, bundled fontconfig, reduced motion | 4 shots, 1 hash (`76adcbb9...`; the page was later extended) |
| hardened, system fonts, reduced motion | 4 shots, 1 hash (identical to each other; **different** from the bundled-font hash, 31 162 against 29 007 bytes) |
| hardened, bundled fontconfig, animations **on** | per run: shot 0 `c6148047...`, shot 1 `97a189a0...`; the same pair in run 2 |
| final page, hardened, bundled fontconfig, with and without `disable-gpu` | `2a70bd07...` in both |

The ten-shot matrix (widths 360, 768, 1280, 1920, 2560 at height 800, light and dark, one browser) was taken twice, then four
processes at once on the 4-core host, and **every PNG was byte-identical in all six runs** (`cmp`). Hashes of run 1: 360
light `858b440f`, 768 `28d159d9`, 1280 `2a70bd07`, 1920 `a4460824`, 2560 `d10dc62d`; dark: `fedb92d5`, `8ee8d1ab`,
`19254fe5`, `13324320`, `46ade8c5`. Sizes 20 788 to 36 799 bytes, dimensions as requested (`file`: `2560 x 800`, 8-bit RGB).
Timings: 10 shots in 0.98 s sequentially (0.065 to 0.13 s each, the first 0.17 s), 2.6 s with four concurrent runs.
Limits: one host, one Chrome build, software rasteriser; other hosts and a real GPU path were **not** measured.

**M3. Fonts.** `CSS.getPlatformFontsForNode` on three elements (`font-family: sans-serif`; `'Noto Sans', 'Segoe UI', system-ui`;
`monospace`). Without a private fontconfig: `Liberation Sans`, `Noto Sans`, `DejaVu Sans Mono`. With a `fonts.conf` listing
only a copy of Liberation Sans, Sans Bold, Serif and Mono and the three aliases: `Liberation Sans`, **`Liberation Mono`**,
`Liberation Mono`; after adding `<match target="pattern"><edit name="family" mode="append_last"><string>Liberation Sans</string>
</edit></match>`: `Liberation Sans`, `Liberation Sans`, `Liberation Mono`. The host's system default for `sans-serif` is
`Noto Sans` according to `fc-match`, yet Chrome used `Liberation Sans`; the private file removes that dependence.
Candidate font: `LiberationSans-Regular.ttf` 410 820 B, `LiberationSans-Bold.ttf` 414 568 B, `LiberationMono-Regular.ttf`
319 624 B, `LiberationSerif-Regular.ttf` 393 692 B (copies from the host's `/usr/share/fonts/truetype/liberation`; the Debian
`copyright` file says `SIL-OFL-1.1`).

**M4. Interception details.** Covered in M1 and section 3. The WebSocket handshake to `127.0.0.2` reached the server with
interception alone, and never with the resolver rule.

**M5. Chrome missing.** Commands: `WARDENLENS_CHROME=<path> spike missing`, launching with `BrowserConfig` and a 5 s launch
timeout, and `time google-chrome --version`.

| path | result | time |
|---|---|---|
| `/nonexistent/chrome` | `No such file or directory (os error 2)` (`Io(NotFound)`) | 11 ms |
| `/etc/hostname` (not executable) | `Permission denied (os error 13)` | 1 ms |
| `/usr/bin/true` (runs, is not Chrome) | `Browser process exited with status ExitStatus(unix_wait_status(0)) before websocket URL could be resolved, stderr: BrowserStderr("")` | 1 ms |
| `google-chrome --version` | `Google Chrome 158.0.8127.36` | 35 ms |

None of the errors names the path or `WARDENLENS_CHROME`; hence the validation of section 2. Not measured: a binary that
starts and never answers (the launch timeout covers it; the spike used 8 s, the library default is longer).

**M6. The CSP does not see the harness.** A server sent the exact ADR 0010 section 5 `Content-Security-Policy` on a page with
a linked stylesheet, external scripts, an autofocused text input and a spinning element; `/bad` held an inline `<script>`. The
harness registered the `Date` freeze with `Page.addScriptToEvaluateOnNewDocument`, then after load created an inspector style
sheet with `*{animation:none!important;transition:none!important;caret-color:transparent!important}`. Results: `/`: `Date.now()`
`1768478400000`, ISO `2026-01-15T12:00:00.000Z`, `animationName` `sp` before and `none` after the sheet, `caret-color`
`rgb(0, 0, 0)` before and `rgba(0, 0, 0, 0)` after, **no violation events**; `/bad`: the inline script did not run (title
unchanged) and exactly one `script-src-elem` violation was recorded.

**M7. Dependency cost.** `cargo tree -p chromiumoxide -e normal,build --prefix none | sort -u | wc -l` = **119** crates
including `chromiumoxide` itself; the whole scratch project (`cargo tree | wc -l`) is 290 lines. Compared by name and version
with the 359 packages of this repository's `Cargo.lock` at `c8a713b` (the same `awk` extraction on both sides): **98 already
present** at the same version, **21 not**: 13 new names (section 10) and 8 existing names at another version (of which `http` and `hyper` unify with the locked versions, leaving 19 new packages). The direct
dependencies of `chromiumoxide` itself are `async-tungstenite`, `base64`, `chromiumoxide_cdp`, `chromiumoxide_types`,
`dunce`, `fnv`, `futures`, `futures-timer`, `pin-project-lite`, `reqwest`, `serde`, `serde_json`, `thiserror`, `tokio`,
`tracing`, `url`, `which`. Licences from `cargo metadata` for the 21 are in section 10. `cargo deny` was **not** run on the
scratch project. `reqwest` is a required dependency of `chromiumoxide` 0.9.1 (cargo's feature graph shows it only via
`chromiumoxide`); it is the largest single new name.

**M8. The video fixture.** `ffmpeg -version`: libx264 present (`h264_nvenc`, `h264_vaapi` and others too, not used), filters `testsrc`, `testsrc2`.
Generation twice gave identical files (`sha256sum`): Annex B `a1a57abe488fa9f8f786540adeca9a9a4e212a3f8680dd5a04ac8523ad379042`
(25 949 B), fragmented MP4 `b4f2106aef7ddc14ab0e4e46fcdcff4c77209e9275b39163aa9ae51f44ebec8e` (27 002 B), gzip of the Annex B
25 621 B (no gain). `ffprobe`: h264, Constrained Baseline, level 30, `yuv420p`, 10/1 fps, duration 2.000000; packets: 2 keyframes,
18 others; the stream carries `x264 - core 165`. In Chrome 158 (the same hardened launch, page serving the MP4 over loopback):
`canPlayType('video/mp4; codecs="avc1.42C01E"')` = `probably`, `MediaSource.isTypeSupported` = `true`, `loadeddata` fired with
`videoWidth` 320, `videoHeight` 180, `duration` 2. (The seek step of the probe reported `currentTime` 0 and is not relied on.)

**M9. Proxy, component updater, debug pipe** (round 2, commands in `adv277/p2_proxy.py`, `p2b.py` and `277r2/a_env.py`, standard-library
Python over `--remote-debugging-pipe`; a fake proxy on `127.0.0.1:<ephemeral>` that logs the first request line and answers `502`, never
forwarding). Page: an image and a `fetch` from `foreign.test`, a `WebSocket` to `foreign.test`, an image from `127.0.0.2`.

| configuration | the fake proxy received |
|---|---|
| no proxy variable | nothing |
| `http_proxy` and `https_proxy` set in the parent, Chrome started with inherited environment | `CONNECT foreign.test:80`, `GET http://foreign.test/ipf`, `GET http://foreign.test/name.png`, and **Chrome's own traffic**: `CONNECT accounts.google.com:443`, `www.google.com:443`, `www.gstatic.com:443`, `redirector.gvt1.com:443`, `update.googleapis.com:443`, `GET http://clients2.google.com/time/1/current?...`, `POST http://update.googleapis.com/service/update2/json?...` |
| same, plus `--no-proxy-server` | nothing |
| same variables set in the parent, child started with the allow-list environment (no `--no-proxy-server`) | nothing |

So with a proxy variable the resolver rule is bypassed (the proxy resolves names), and either the flag or the scrubbed environment
closes it; the harness uses both. `--disable-component-update` was in the flag list of the allow-list run; its effect was **not**
isolated from `--no-proxy-server`. Chrome 158 accepts `--remote-debugging-pipe` and started with no `--no-sandbox`.

**M10. Time zone and locale** (`adv277/p1_tz_locale.py`, `277r2/a_env.py`). Page script: the M6 `Date` freeze, then `new Date().toString()`,
`Intl.DateTimeFormat().resolvedOptions()`, `navigator.language`. Inherited environment, no overrides: `TZ=Pacific/Auckland` gave
`Fri Jan 16 2026 01:00:00 GMT+1300` (a different day); `TZ=America/New_York` with `LANG=fi_FI.UTF-8`, `LC_ALL` and `LANGUAGE=fi` gave
`07:00:00 GMT-0500`, locale `fi` and `navigator.language` `fi-FI`. With `Emulation.setTimezoneOverride(UTC)` and `setLocaleOverride(en-US)` and
the inherited environment: the date was `Thu Jan 15 2026 12:00:00 GMT+0000`, `timeZone` `UTC`, locale `en-US`, but **`navigator.language` was
still `fi-FI`** (`navigator.languages` `["fi-FI","fi","en-US","en"]`). With the overrides **and** the allow-list environment, parents holding
`TZ=Pacific/Auckland`, and `TZ=America/New_York` plus the `fi` variables: `Thu Jan 15 2026 12:00:00 GMT+0000`, `UTC`, `en-US`,
`navigator.language` `en-US`, `["en-US","en"]`.

**M11. WebSockets, the CSP and the binding** (`adv277/p6b.py`, `277r2/e_ws_csp.py`). A loopback listener on another port stands in for another
local service; the page is served from a second listener. Without a CSP, with `Fetch` interception allowing only the test origin:
`Network.webSocketCreated` reported `ws://127.0.0.1:<other>/ws`, the other listener received `GET /ws`, and the interception log held only the
`fetch` (`http://127.0.0.1:<other>/http`). With the exact ADR 0010 section 5 CSP on the page: the other listener received **nothing**, no
`webSocketCreated` fired for it, a `WebSocket` to `ws://127.0.0.1:<test port>/own` was created and reached the test server, and the
`Runtime.addBinding` reports (`Runtime.enable` needed for the events) were `{"d":"connect-src","u":"ws://127.0.0.1:<other>/ws"}` and, from a second page
with an inline script that was then navigated away from, `{"d":"script-src-elem","u":"inline"}`; both arrived after two navigations. (A first
run without `Runtime.enable` saw no binding events; the harness enables it.)

**M12. Animations** (`277r2/b_anim.py`; reduced motion emulated, inspector sheet applied, three shots 360x200). Page: a `<div>` with
`element.animate()` (iterations infinite), a 3 s `margin-left` animation by script, an SVG with SMIL `<animate>`. Recipe (a)+(b) only:
three shots `d85ab7b0..`, `97b8c8b5..`, `cd23bc3a..` (all different). `Animation.setPlaybackRate(0)` alone (`adv277/p3_anim.py`, which also had a
canvas drawn from `requestAnimationFrame`): three different hashes. (c) `setPlaybackRate(0)` plus `getAnimations().forEach(a => { a.pause();
a.currentTime = 0 })` before each shot: three identical shots (`b7b25149..`), `getAnimations()` length 2, every `playState` `paused`; SMIL
`svg.pauseAnimations(); svg.setCurrentTime(0)` also froze it. The `requestAnimationFrame` canvas of `p3_anim.py` kept changing under every
variant, hence the UI rule.

**M13. Waits** (`adv277/p4_wait.py` and `277r2/d_wait2.py`). A page whose DOM changes, then sets `window.__inflight = 0` in a microtask with no further
mutation. Mutation-observer-only wait: **hung to the 6 s guard** although the condition was true. Mutation observer plus a
`requestAnimationFrame` loop: resolved. (A variant of the page in `c_video_wait.py` resolved under both waits because its `evaluate` raced the
navigation; it is not evidence.) For video (`277r2/c_video_wait.py`): a
`requestVideoFrameCallback` registered *after* the video was already paused at the target time never fired (the probe hung to its 30 s
hang guard); registered before the seek, together with the `seeked` listener, it fired.

**M14. Video in a screenshot** (`277r2/c_video_wait.py`; the M8 fMP4 as a `data:` URL, `autoplay loop muted`). Playing, one shot after each
`requestVideoFrameCallback`: `currentTime` 0.11, 0.21, 0.30 and three different hashes. After `pause()`, seek to 0.5 s, `seeked` and the
callback: three shots at 0.5 s, one hash (`dd8f47f9..`).

## Consequences

- Easier: the contract, headers, CSP and cookie rules under test are production code; screenshots are byte-stable on this host
  across runs and load; no Node, no chromedriver, no network; a failed comparison produces a diff image; a leak to any
  non-loopback host fails the test that caused it; `WARDENLENS_BLESS=1` is the same convention as the OpenAPI snapshot.
- Harder: 19 new packages (13 new crates, 6 added copies of existing ones) enter `Cargo.lock` and `cargo deny` (owner approval at #285); the host needs
  Chrome for the full gate; a Chrome update on the host can move pixels past the tolerance and force a re-bless (risk 1);
  `target/` grows (the scratch build alone was 830 MB in debug, all of it shared with the workspace build in practice); every
  baseline set adds about 290 KB per page to git history (more for real pages) on each re-bless.
- Must now be done: the tasks of "Downstream tasks"; the UI stylesheet needs the reduced-motion rule and `<html data-wl-ready>`;
  UI pages use no SMIL and no animation-frame canvas (section 5); #286 (human, after #285) gives CI the Chrome, wasm and e2e
  steps (section 9: CI does not run the gate today, so there is no ordering problem).

### Downstream tasks and what each takes from this ADR

| task | takes |
|---|---|
| #285 e2e harness (blocked by #283, which is merged) | everything above: the crate (section 1, `#[ignore]` browser tests, nothing depends on it), Chrome discovery and validation with the named-variable message (section 2, M5), Chrome started by the harness with a cleared environment and no `--no-sandbox`, short temp base, dash-free argument keys and the unit tests of the argument list (including the exact resolver rule) and of the environment, the resolver rule, interception, `no-proxy-server`, `disable-component-update`, the environment allow-list, `webSocketCreated` logging and the end-of-test assertions, with the **five planted tests** of section 3, the router-over-fakes backend (one router, listener, `World` and clock per test, at most `E2E_BROWSERS = 2` Chromes, the committed PHC constant with its two `wardenlens-api` tests, `Date` following `world.advance`, UTC and `en-US` overrides, binding-based CSP reporting) (section 4), the bundled fontconfig and fonts, the three animation layers and the harness test for paused animations and no SMIL, `wait_for` with the animation-frame re-check, the Rust-side in-flight count and `data-wl-ready`, paused-and-seeked video (section 5), baselines, tolerance table test, diff images and `WARDENLENS_BLESS=1` (section 6), the ten-shot matrix for the shell (section 7), the video files, script and SHA pin (section 8), the `gate-ui` step, the libtest summary guard and `expected-tests.txt` (section 9), the **permanent CSP probe of ADR 0010 M1 and zero `securitypolicyviolation` events**, the deep-link reload of every root in `crates/wardenlens-api/ui-routes.txt` and the CSS-only styling rule of ADR 0010's #285 row, keyboard navigation through the accessibility tree, the dependency list of section 10 and `cargo deny` output, and the owner approval of the crates, the PNG decoder and the fonts **before the first commit that adds them** |
| #297 login | e2e through the #285 harness against the fake API: wrong password shows the error, correct lands on Live, logout returns to login (the real login route and verify against the committed PHC constant, section 4; no SMIL and no animation-frame canvas on the login page, section 5; any page video is paused and seeked); a `401` from any API call returns to login and keeps the requested route (the fake `SessionStore` revokes the session mid-test); `autocomplete=current-password`; after login `localStorage` and `sessionStorage` are empty (`Runtime.evaluate` on `localStorage.length` and `sessionStorage.length`); the login page in the ten-shot matrix with committed baselines; the test password is a synthetic documented constant |
| #283 UI shell (merged) | amended in practice by #285: the reduced-motion rule and `data-wl-ready` are added to the shell by #285 (a small UI change in the same PR) |
| #286 CI (human; blocked by #285, so it comes after) | adds the steps CI lacks today (section 9): wasm32 target, `wasm-bindgen-cli`, UI build, a Chrome that starts with the sandbox with its major equal to `baselines/CHROME_VERSION` or accepted by the owner, `WARDENLENS_CHROME` if it is not at a default path, and the e2e run; **#285 does not wait for it** |
| ADR 0008 browser script (follow-up F1) | `gate-ui` exports `WARDENLENS_REQUIRE_BROWSER=1` so the script never skips inside the gate |

## Owner actions (one-time)

1. Approve, at #285, the crates and licences of section 10, the PNG decoder crate that #285 names, and the four OFL font files.
2. Keep Google Chrome installed on the development host (it already is: 158.0.8127.36); after a Chrome major update expect a
   re-bless PR.
3. For CI (#286, after #285): provide a Chrome that can use its sandbox, or decide that the browser step is local-gate-only.

## Open risks and follow-ups

1. **Chrome updates move pixels.** The tolerance (2 per channel, zero bad pixels) absorbs rounding, not a layout or text
   rendering change; the message tells the developer to re-bless. Measured only on one Chrome build.
2. **Single-host measurement.** Byte-stability was shown on one host with the software rasteriser. A different host, GPU or
   distribution fontconfig may differ; the private fontconfig and `disable-gpu` are the mitigation and are unmeasured elsewhere.
3. **`chromiumoxide` maintenance.** 0.9.1 is the current release (published 2026-02-25); its maintenance and the stability of
   its generated CDP surface were **not assessed**. The harness hides it behind a small `Browser`/`Page` wrapper of about ten methods
   so a switch to another CDP crate (option A2, judged from documentation only) is local.
4. **WebSockets to other loopback ports** are stopped only by the production CSP and detected by `webSocketCreated` and the
   violation binding (section 3, M11); a change that widens `connect-src` or serves a planted page without the CSP is caught only
   when the socket is created. A change that drops or alters the resolver rule fails the argument-list unit test of section 2
   (exact string); a missing `no-proxy-server` or a leaked proxy variable fails the same test and the environment test.
5. **Chrome's own traffic** is not measured (section 3).
6. **Timers are real and `Date` is frozen between `advance` calls** (section 4): a timer that reads `Date` does not fire
   "after d"; tests advance the clock and wait on the DOM result. No virtual time.
7. **Baseline size and churn.** About 290 KB per page and 10 shots at the measured size; PNGs are not re-compressed. If the set
   grows past a few MB, #285's follow-up moves them to a size budget check rather than a different store.
8. **F1** (section 9): make the gate set `WARDENLENS_REQUIRE_BROWSER=1` for ADR 0008's script, and unify its Chrome lookup
   with section 2. Proposed ticket, not created here. **F2:** a pipe transport for the debug connection (section 2), if
   `chromiumoxide` or its successor supports it. Proposed, not created.
10. **CDP exposure** on a multi-user host (section 2): accepted for a single-user host.
11. **Memory per Chrome** was not measured; `E2E_BROWSERS = 2` is a judgement from core count and load (section 4).
12. **A Chrome that never starts answering** is bounded by the 8 s launch guard; a renderer that hangs after launch by the
    20 s wait and 60 s test guards. Neither was measured with a real hang.
9. **`reqwest` in a dev tree.** It is required by `chromiumoxide` and enters the lock; it is never linked into the `wardenlens`
   binary (the e2e crate is a leaf).

## Review history

| round 1 finding (source) | where it changed |
|---|---|
| Measurements preamble said no network; a control run had tried TEST-NET-2 and `.invalid` (security) | the "Measurements" preamble, rewritten |
| A proxy variable bypasses the resolver rule and Chrome's own traffic leaks (adversary B1, security) | section 2 (`no-proxy-server`, `disable-component-update`, environment allow-list, tests), section 3 item 2, M9 |
| WebSocket to another loopback port undetected (adversary B2, reviewer 1, security) | section 3 items 4 and 5 and the planted tests, M11, risk 4 |
| CSP violations lost across navigations (reviewer 2) | section 4 "Injections" (`Runtime.addBinding`), planted test (e), M11 |
| "Fails when zero tests ran" false for `cargo test` (reviewer 3) | section 9, `expected-tests.txt` |
| The real hasher is unreachable (`pub(crate)`) (reviewer 4) | section 4 (committed PHC constant, two `wardenlens-api` tests, no public-surface change) |
| A server per file and parallel tests (reviewer 5, adversary M5) | section 4 (per-test router, `OnceLock` for immutable data only, `E2E_BROWSERS = 2`) |
| ADR 0004 crate map: `cli` depends on "all of the above" (reviewer 6) | ADR 0004 section 8 table |
| `TZ` and `LANG` variance (adversary M1) | section 4 "Time zone and locale", section 2 allow-list, M10, planted test (d) |
| `element.animate()`, SMIL, canvas animations (adversary M2) | section 5 item 4 (three layers, UI rules, harness test), M12 |
| Video in screenshots (adversary M3) | section 5 item 7, M14 |
| `wait_for` hangs on a microtask (adversary M4) | section 5 item 6 (animation-frame re-check, guards 20 s and 60 s, Rust-side in-flight count), M13 |
| Page and server clocks drift under `world.advance` (adversary minor) | section 4 "Clock" |
| Relative `target/e2e` and `WARDENLENS_UI_DIST` (adversary minor) | section 1 "Paths never depend on the working directory", section 6 |
| Chrome for Testing `--version` form (adversary minor) | section 2 validation (accepted, unverified) |
| Chrome discovery in two places (reviewer) | section 2 "One source of truth", section 9 |
| CI facts and the #286 cycle (reviewer) | section 9 "CI, stated as fact", downstream rows |
| Dependency counts (reviewer) | section 10, M7 |
| `data:`/`blob:`, full fMP4 command, `<video src>` vs MSE, exact resolver-rule assertion, `router_with_sessions` ports, partial re-bless (reviewer) | sections 3, 8, 2, 1, 6 |
| CDP debug port is unauthenticated (security) | section 2 "Debug port exposure", F2 |

