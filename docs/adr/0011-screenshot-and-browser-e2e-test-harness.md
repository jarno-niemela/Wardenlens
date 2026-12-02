# 0011. Screenshot and browser e2e test harness

- Status: proposed
- Date: 2026-12-02
- Ticket: #277 (epic #17)
- Amends: ADR 0004 section 8 (crate map: one dev-only leaf crate, `e2e`; the back-reference is in ADR 0004). ADR 0002 is not
  amended: it records camera protocols and says nothing about test harnesses.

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
   page. Cost: 119 crates in its tree, 21 of them not in `Cargo.lock` at the same name and version (M7). Chosen.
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
animations off and a host-resolver rule that makes every host except `127.0.0.1` unresolvable, plus request interception
that fails anything else and fails the test that made it. Pages are served by the real `wardenlens-api` router over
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
- The fakes are written once, in this crate, for the ports ADR 0004, 0009 and 0007 name today (`Clock`, `MonotonicClock`,
  `TokenStore`, `UserStore`, `SessionStore`, the camera and event ports as pages need them). If `wardenlens-api`'s own tests
  already hold equivalent fakes, #285 states that in its PR and a follow-up moves them to one shared place; this ADR does
  not decide that.

### 2. Finding, validating and launching Chrome

**Discovery.** The harness does not use `chromiumoxide`'s PATH auto-detection (it would pick up any Chromium of any
version). It uses, in order: `$WARDENLENS_CHROME`; then the fixed list `/usr/bin/google-chrome`, `/usr/bin/google-chrome-stable`,
`/usr/bin/chromium`, `/usr/bin/chromium-browser`. **If `WARDENLENS_CHROME` is set, it alone is used**: a wrong value is an
error, never a silent fallback to another binary.

**Validation, before any launch** (`chromiumoxide`'s own errors name neither the path nor the variable, M5):

1. the path exists, is a regular file and is executable (`std::fs::metadata`, mode bit `0o111`);
2. `<chrome> --version` with a **5 s** wall-clock hang guard prints `Google Chrome <major>.` or `Chromium <major>.` (it
   takes 35 ms, M5); the major is recorded and compared with `baselines/CHROME_VERSION` (section 6);
3. any failure prints one line that **names the variable**, the path or the list tried, and the observed cause (ERR-6), for
   example `wardenlens-e2e: cannot run Chrome: WARDENLENS_CHROME=/nonexistent/chrome: No such file or directory (os error 2);
   install Google Chrome or set WARDENLENS_CHROME to a Chrome or Chromium executable (ADR 0011)`.

**Launch.** `BrowserConfig::builder().chrome_executable(path).user_data_dir(<fresh>).new_headless_mode()`; **never
`.no_sandbox()`**. The measured process tree (M1) has no `--no-sandbox` flag and every renderer and the sandboxed utility
process shows `Seccomp: 2` and `NoNewPrivs: 1` in `/proc/<pid>/status`. If Chrome cannot start with the sandbox (a root
container without user namespaces), the failure is reported with Chrome's own stderr and the test fails; the harness has no
option to turn the sandbox off.

- **Profile and temp path.** A fresh `tempfile` directory per browser, deleted at the end (also on failure). **The temp
  base must be short:** Chrome creates `<TMPDIR>/com.google.Chrome.XXXXXX/SingletonSocket` and a Unix socket path is limited
  to about 107 bytes; a long `$TMPDIR` aborted Chrome with `Socket path too long` (M1). The harness passes
  `TMPDIR=<base>` to the Chrome process, where `<base>` is `std::env::temp_dir()` when that path is at most 40 bytes and
  `/tmp` otherwise.
- **Argument keys have no leading dashes.** `chromiumoxide`'s `.arg("--x=y")` produced `----x=y` on the Chrome command line
  (M1) and Chrome silently ignored it. Every harness argument is written `.arg("x=y")`, and a unit test builds the final
  argument list and asserts that none starts with `---` and that `no-sandbox` is absent.
- **Arguments the harness adds** (on top of `chromiumoxide`'s defaults, which already include `--disable-background-networking`,
  `--disable-extensions`, `--enable-automation`, `--ozone-platform=headless` and `--use-angle=swiftshader-webgl`, M1):
  `host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE 127.0.0.1`, `force-device-scale-factor=1`, `font-render-hinting=none`,
  `force-color-profile=srgb`, `disable-lcd-text`, `disable-gpu`, `disable-smooth-scrolling`,
  `run-all-compositor-stages-before-draw`, `lang=en-US`. Chrome's defaults also pass `--lang=en_US`; both reach Chrome and
  the measured output was identical across runs (M2).
- **Timeouts (hang guards, TEST-5 (a)):** launch 8 s (the measured launch is 0.2 to 0.3 s warm and 0.8 s cold, M1), each test 30 s.

### 3. No network: two layers, both required

Measured with a loopback stand-in for "a foreign host" so that **no packet ever left the machine** (M1): a second tiny
server on `127.0.0.2` is reachable from the page unless blocked, and the name `foreign.test` is mapped to it in the control
run. Four configurations, same page (an image, a `fetch` and a `WebSocket` to `127.0.0.2`, an image from `foreign.test`):

| configuration | requests that reached the foreign server |
|---|---|
| none (control) | all four: `/ip.png`, `/ipf`, `/name.png`, `/ws` |
| resolver rule only | **none** (IP literals and names are both refused: `net::ERR_NAME_NOT_RESOLVED`) |
| request interception only | `/ws`: **the WebSocket handshake leaks**; the three HTTP requests were failed (`net::ERR_BLOCKED_BY_CLIENT`) |
| both | none |

So the **host-resolver rule is the real barrier** (it also covers WebSockets and IP literals, and applies to the whole
network service); **interception is the detector**: it records the URL of every attempt so the test can fail with it, and it
narrows the allow-list from "host `127.0.0.1`" to "origin `http://127.0.0.1:<test port>`" (another loopback port fails). Both
are on in every test. The harness fails the test at its end (not at the first request, so the message lists all of them) if
the blocked-request log is non-empty, which is how #285's "planted request in a fixture page" criterion is met. A test that
wants to show a block works registers the expected URL and asserts it appears in the log; it never turns a layer off.

Not measured, stated as such: Chrome's **browser-process** traffic (component updater, variations); the resolver rule applies
to the network service and `--disable-background-networking` is in the default set, but no packet capture was taken. `ws:`
only, not `wss:` (the loopback test server is plain HTTP, which ADR 0009 section 8.1 allows on loopback).

### 4. The backend for pages

- One in-process server per test file (not per test): the real `wardenlens-api` router (the one `router_with_ui` /
  `router_with_sessions` build, as #288 and #292 leave them) on `127.0.0.1:0`, with the ADR 0010 bundle loaded through the
  production `UiAssets` from `$WARDENLENS_UI_DIST` (default `target/ui/dist`, the directory `scripts/ui-build` writes).
  Because the router adds the CSP and the other headers (ADR 0010 section 5), **every page in the suite is rendered under the
  production CSP**. A missing or invalid bundle fails the test with the `ui-build` command in the message.
- The server is plain HTTP on loopback, which ADR 0009 permits (TLS is mandatory off loopback only); the browser's `Origin`
  is `http://127.0.0.1:<port>`, the same as the `Host`, so the `Origin` rule (ADR 0009 R1) is exercised for real.
- State is the in-memory fakes, seeded per test through a builder (`World::new().with_user("viewer-1", Role::Viewer)...`).
  **The users and cameras are synthetic** (inventory ids such as `cam-a`, names such as `Synthetic camera A`, a fixed
  documented test password that is not a credential for anything). The seeded user is created **with the real password
  hasher** at the ADR 0009 parameters, once per process (about 0.2 s, ADR 0009 M1), so login exercises the real path.
- **Clock.** `Clock` is a fake fixed at **2026-01-15T12:00:00Z** and moves only when the test calls `world.advance(d)`;
  `MonotonicClock` likewise. The page's own `Date` is frozen to the same instant by a script registered with
  `Page.addScriptToEvaluateOnNewDocument` (M6: `Date.now()` returned `1768478400000` and `new Date().toISOString()` returned
  `2026-01-15T12:00:00.000Z`, with zero violations under the ADR 0010 CSP). **Timers and `requestAnimationFrame` are not
  virtualised** (CDP virtual time is experimental and ADR 0010 M1 found it flaky); UI code that polls or debounces must be
  testable by waiting for its DOM result, and a test never asserts "after N ms".
- **Injections stay outside the page CSP.** CDP-registered scripts and inspector style sheets are not subject to the page's
  `Content-Security-Policy` (M6: neither produced a `securitypolicyviolation` event, and the positive control, an inline
  `<script>` planted on a second page, produced exactly one: `script-src-elem`). The harness therefore **never** calls
  `Page.setBypassCSP`, and every test asserts `window.__violations` (a listener installed by the init script) is empty at the
  end: the check ADR 0010 asked #285 for.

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
4. **Animations and transitions off, twice.** (a) `prefers-reduced-motion: reduce` is emulated, and **the UI's stylesheet must
   contain** `@media (prefers-reduced-motion: reduce) { *, *::before, *::after { animation: none !important; transition:
   none !important; } }` (a requirement on #283/#285, also correct for users); (b) after every navigation the harness creates
   an **inspector style sheet** (`CSS.createStyleSheet` + `CSS.setStyleSheetText`) with the same rule plus
   `caret-color: transparent` (a blinking caret is a timer). Measured: with animation left on, two shots of the same page in
   one run differed, and the same pair repeated in a second run (the picture depends on how many frames were drawn before
   the shot, not on the page); with both off, every shot was identical (M2). The sheet is applied after the document
   exists, and `animation: none` cancels running animations; a test that needs a hover or focus ring screenshots it
   after the `data-wl-ready` condition of item 6.
5. **GPU.** `disable-gpu` is passed. On this host omitting it gave the same bytes (M2); it is kept for hosts with a GPU and a
   different driver stack. Not measured on any other host.
6. **Waits: DOM conditions, never sleeps.** The harness has one primitive, `wait_for(js_condition)`: it evaluates, with
   `awaitPromise`, a promise that resolves when the condition is true, checked now and on every `MutationObserver` callback of
   the document (M2: the measured pages became ready in 0.07 to 0.11 s with no Rust-side sleep). A hang guard of 30 s turns a
   never-true condition into a failure listing the pending requests. The shell exposes readiness as
   **`data-wl-ready="<route>"` on `<html>`**, set after the route's first data load has rendered (#285 adds it to the UI,
   a plain attribute, which the CSP allows: only the `style` attribute is blocked, ADR 0010 M1); `document.fonts.ready` and
   an empty in-flight request count are checked as well. A screenshot is taken only after the condition holds.
   Focus and keyboard tests also wait on the accessibility tree, not on time.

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
- **Failure output.** On mismatch the harness writes `target/e2e/<name>.actual.png` and `<name>.diff.png` (mismatched pixels in
  red over a dimmed actual) and the message gives the count, the bounding box and the blessing command. A Chrome **major**
  different from `CHROME_VERSION` does not change the verdict; it adds `baselines were blessed with Chrome 158, this is 159:
  re-bless if the diff is only anti-aliasing` to the failure.
- **Blessing.** `WARDENLENS_BLESS=1` (**exactly `1`**, the convention of the OpenAPI snapshot test, ADR 0004 section 3) rewrites
  a baseline **only when its comparison failed or it does not exist** (so Chrome noise inside the tolerance never churns a
  commit), writes atomically (temp file, rename), updates `CHROME_VERSION`, and prints each file it wrote. Without it a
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
# the same command with:  -movflags frag_keyframe+empty_moov+default_base_moof  testpattern-320x180.mp4
```

Result (M8): 20 frames, 2 s, 320x180, Constrained Baseline level 3.0, two keyframes (frames 0 and 10), **25 949 bytes**
(Annex B) and **27 002 bytes** (fragmented MP4, `avc1.42C01E`), 53 KB together. The command run twice gave identical bytes
on this host. Chrome 158 reports `canPlayType` `probably` and `MediaSource.isTypeSupported` `true` for it and loads it at
320x180 with duration 2 (M8).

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
cargo test -p wardenlens-e2e --locked -- --ignored        # fails when zero tests ran
```

preceded by a Chrome check that prints `gate-ui: no usable Chrome for the e2e tests: ...; install Google Chrome or set
WARDENLENS_CHROME (ADR 0011)` and exits 1. The same message comes from the harness itself, so running the test by hand gives
it too. **The step runs in `--quick` as well** (the whole e2e run is a few seconds, section 7) and offline (`CARGO_NET_OFFLINE`
and `RUSTUP_AUTO_INSTALL=0` are already exported by `gate-ui`).

**Policy when Chrome is missing: fail, never skip.**

- **Gate:** exit 1 with the message above. There is no `SKIP` and no environment variable that turns the e2e step off; a
  skip that an agent can set to get green defeats the gate, and a test that "passes" without a browser is the failure mode
  of ADR 0008's browser script (which prints `SKIP` and exits 0 unless `WARDENLENS_REQUIRE_BROWSER=1` or `CI=true`, ADR 0008
  section 11, its browser-test bullet). That script is **not changed by this ADR**; follow-up F1 makes `gate-ui` export `WARDENLENS_REQUIRE_BROWSER=1`
  so it no longer skips inside the gate.
- **Developers:** every other command works without Chrome (`cargo test --workspace` never starts a browser because the
  browser tests are `#[ignore]`d). To pass the full gate on a new host, install Google Chrome (Owner actions) or point
  `WARDENLENS_CHROME` at a Chromium. A missing tool is an environment error to fix, not a condition to hide.
- **A different Chrome major** than the baselines is not an error (section 6): the pixel comparison decides and its message
  tells the developer to re-bless.

**CI (#286, human-only).** The workflow file is locked, so this ADR does not change it. If CI runs `scripts/gate`, which
includes `gate-ui`, CI needs a Chrome that can start with the sandbox (section 2) **before #285 can merge**, exactly like the
wasm32 target and `wasm-bindgen-cli` of ADR 0010's #286 row. Whether a hosted runner image already has Chrome was not
checked here. Until #286 lands, the local gate is the only runner of the browser tests; the PR's verification statuses
(`verify/*`) are the second line.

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
- **Existing crate names at a second version** (the spike resolved the newest of each): `rand` 0.9.5, `rand_core` 0.9.5,
  `rand_chacha` 0.9.0, `getrandom` 0.3.4, `sha1` 0.10.7, `tower-http` 0.6.11, plus `http` 1.6.0 and `hyper` 1.13.0 (the lock holds
  1.5.0 and 1.12.0; they may unify, not verified).
- **A PNG decoder** (section 6): **not fetched, not measured.** The usual choice is `png`; it brings a deflate implementation.
  Neither is in `Cargo.lock`. #285 names the crate, runs the same measurement and asks separately. #285 cannot meet its
  tolerance criterion without one.
- **Font files** (SIL OFL 1.1, from the host's `fonts-liberation` package, whose `copyright` file states the licence): 4
  files, about 1.5 MB, committed under `crates/wardenlens-e2e/fonts/` with the licence text. Not a crate; the owner approves
  the asset and its licence.

## Measurements

All synthetic. Nothing touched the live NVR, docker, `/srv/wardenlens`, `/etc/wardenlens`, port 8080, a camera or the network
beyond one crates.io fetch of `chromiumoxide` and its dependencies. The scratch project lived under the session scratchpad
(`.../scratchpad/277-spike`) with **its own `CARGO_HOME` and `CARGO_TARGET_DIR`** and was **not** added to the workspace
`Cargo.toml` or `Cargo.lock`; its target directory (830 MB) and cargo home were **deleted** afterwards. One exception: Chrome
needs a short profile path (M1), so profiles lived in a short directory under `/tmp` and were deleted. The spike's source
(about 330 lines of Rust, four small HTML pages, a font config) was **not committed**; #285 builds the permanent version, and
the descriptions below are the recipe. Host: Linux 7.0.0-44, 4 cores, Google Chrome 158.0.8127.36, cargo 1.100.0, ffmpeg
8.0.1-3ubuntu2.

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

**M8. The video fixture.** `ffmpeg -version`: libx264 present (`h264_nvenc`, `h264_vaapi` and others too, not used), filters `testsrc`, `testsrc2`.
Generation twice gave identical files (`sha256sum`): Annex B `a1a57abe488fa9f8f786540adeca9a9a4e212a3f8680dd5a04ac8523ad379042`
(25 949 B), fragmented MP4 `b4f2106aef7ddc14ab0e4e46fcdcff4c77209e9275b39163aa9ae51f44ebec8e` (27 002 B), gzip of the Annex B
25 621 B (no gain). `ffprobe`: h264, Constrained Baseline, level 30, `yuv420p`, 10/1 fps, duration 2.000000; packets: 2 keyframes,
18 others; the stream carries `x264 - core 165`. In Chrome 158 (the same hardened launch, page serving the MP4 over loopback):
`canPlayType('video/mp4; codecs="avc1.42C01E"')` = `probably`, `MediaSource.isTypeSupported` = `true`, `loadeddata` fired with
`videoWidth` 320, `videoHeight` 180, `duration` 2. (The seek step of the probe reported `currentTime` 0 and is not relied on.)

**M7. Dependency cost.** `cargo tree -p chromiumoxide -e normal,build --prefix none | sort -u | wc -l` = **119** crates
including `chromiumoxide` itself; the whole scratch project (`cargo tree | wc -l`) is 290 lines. Compared by name and version
with the 359 packages of this repository's `Cargo.lock` at `c8a713b` (the same `awk` extraction on both sides): **98 already
present** at the same version, **21 not**: 13 new names (section 10) and 8 existing names at another version. The direct
dependencies of `chromiumoxide` itself are `async-tungstenite`, `base64`, `chromiumoxide_cdp`, `chromiumoxide_types`,
`dunce`, `fnv`, `futures`, `futures-timer`, `pin-project-lite`, `reqwest`, `serde`, `serde_json`, `thiserror`, `tokio`,
`tracing`, `url`, `which`. Licences from `cargo metadata` for the 21 are in section 10. `cargo deny` was **not** run on the
scratch project. `reqwest` is a required dependency of `chromiumoxide` 0.9.1 (cargo's feature graph shows it only via
`chromiumoxide`); it is the largest single new name.

## Consequences

- Easier: the contract, headers, CSP and cookie rules under test are production code; screenshots are byte-stable on this host
  across runs and load; no Node, no chromedriver, no network; a failed comparison produces a diff image; a leak to any
  non-loopback host fails the test that caused it; `WARDENLENS_BLESS=1` is the same convention as the OpenAPI snapshot.
- Harder: 13 new crates and 8 duplicate versions enter `Cargo.lock` and `cargo deny` (owner approval at #285); the host needs
  Chrome for the full gate; a Chrome update on the host can move pixels past the tolerance and force a re-bless (risk 1);
  `target/` grows (the scratch build alone was 830 MB in debug, all of it shared with the workspace build in practice); every
  baseline set adds about 290 KB per page to git history (more for real pages) on each re-bless.
- Must now be done: the tasks of "Downstream tasks"; the UI stylesheet needs the reduced-motion rule and `<html data-wl-ready>`;
  #286 (human) must give CI a Chrome with a working sandbox before #285 merges if CI runs `scripts/gate`.

### Downstream tasks and what each takes from this ADR

| task | takes |
|---|---|
| #285 e2e harness (blocked by #283, which is merged) | everything above: the crate (section 1, `#[ignore]` browser tests, nothing depends on it), Chrome discovery and validation with the named-variable message (section 2, M5), launch without `no-sandbox`, short temp base, dash-free argument keys and the unit test of the argument list, the resolver rule plus interception with the end-of-test blocked-request assertion and a **planted-request test that fails the test** (section 3), the router-over-fakes backend with the real hasher, fixed clocks and `Date` freeze (section 4), the bundled fontconfig and fonts, reduced motion plus inspector sheet, `wait_for` and `data-wl-ready` (section 5), baselines, tolerance table test, diff images and `WARDENLENS_BLESS=1` (section 6), the ten-shot matrix for the shell (section 7), the video files, script and SHA pin (section 8), the `gate-ui` step and message (section 9), the **permanent CSP probe of ADR 0010 M1 and zero `securitypolicyviolation` events**, the deep-link reload of every root in `crates/wardenlens-api/ui-routes.txt` and the CSS-only styling rule of ADR 0010's #285 row, keyboard navigation through the accessibility tree, the dependency list of section 10 and `cargo deny` output, and the owner approval of the crates, the PNG decoder and the fonts **before the first commit that adds them** |
| #297 login | e2e through the #285 harness against the fake API: wrong password shows the error, correct lands on Live, logout returns to login (the real login route and hasher, section 4); a `401` from any API call returns to login and keeps the requested route (the fake `SessionStore` revokes the session mid-test); `autocomplete=current-password`; after login `localStorage` and `sessionStorage` are empty (`Runtime.evaluate` on `localStorage.length` and `sessionStorage.length`); the login page in the ten-shot matrix with committed baselines; the test password is a synthetic documented constant |
| #283 UI shell (merged) | amended in practice by #285: the reduced-motion rule and `data-wl-ready` are added to the shell by #285 (a small UI change in the same PR) |
| #286 CI (human) | a Chrome that starts with the sandbox, its major equal to `baselines/CHROME_VERSION` or accepted by the owner, `WARDENLENS_CHROME` if it is not at a default path, in place before #285 can merge if CI runs `scripts/gate` |
| ADR 0008 browser script (follow-up F1) | `gate-ui` exports `WARDENLENS_REQUIRE_BROWSER=1` so the script never skips inside the gate |

## Owner actions (one-time)

1. Approve, at #285, the crates and licences of section 10, the PNG decoder crate that #285 names, and the four OFL font files.
2. Keep Google Chrome installed on the development host (it already is: 158.0.8127.36); after a Chrome major update expect a
   re-bless PR.
3. For CI (#286): provide a Chrome that can use its sandbox, or decide that the e2e step is local-gate-only.

## Open risks and follow-ups

1. **Chrome updates move pixels.** The tolerance (2 per channel, zero bad pixels) absorbs rounding, not a layout or text
   rendering change; the message tells the developer to re-bless. Measured only on one Chrome build.
2. **Single-host measurement.** Byte-stability was shown on one host with the software rasteriser. A different host, GPU or
   distribution fontconfig may differ; the private fontconfig and `disable-gpu` are the mitigation and are unmeasured elsewhere.
3. **`chromiumoxide` maintenance.** 0.9.1 is the current release and was published 2026-02-25; the crate has a single main
   maintainer and an unstable CDP surface. The harness hides it behind a small `Browser`/`Page` wrapper of about ten methods
   so a switch to another CDP crate (option A2, judged from documentation only) is local.
4. **WebSocket and interception.** Interception alone leaks a WebSocket handshake (M1); the resolver rule is the barrier.
   A future change that drops the resolver rule fails the section 3 unit test of the argument list.
5. **Chrome's own traffic** is not measured (section 3).
6. **Timers are real.** A test that needs timer-driven UI must wait on DOM conditions; there is no virtual time.
7. **Baseline size and churn.** About 290 KB per page and 10 shots at the measured size; PNGs are not re-compressed. If the set
   grows past a few MB, #285's follow-up moves them to a size budget check rather than a different store.
8. **F1** (above): make the gate set `WARDENLENS_REQUIRE_BROWSER=1` for ADR 0008's script. Proposed ticket, not created here.
9. **`reqwest` in a dev tree.** It is required by `chromiumoxide` and enters the lock; it is never linked into the `wardenlens`
   binary (the e2e crate is a leaf).
