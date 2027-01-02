# 0011. Screenshot and browser e2e test harness

- Status: proposed
- Date: 2026-12-02
- Ticket: #277 (epic #17)
- Amends: ADR 0004 section 8 (crate map: one dev-only leaf crate, `e2e`; the back-reference is in ADR 0004). ADR 0002 is not
  amended: it records camera protocols and says nothing about test harnesses.
- Revised after review rounds 1 to 5 (security, reviewer, adversary): see "Review history" at the end.

Cameras are referred to by inventory id only; this ADR needs none. Hosts in examples are loopback (`127.0.0.1`,
`127.0.0.2`) or `foreign.test`, and every page, font and video in "Measurements" is synthetic (ARCH-7). Facts about
`chromiumoxide` were read from the crates.io index and `cargo info` on 2026-12-02, from a throwaway scratch project, and (round 3)
from its 0.9.1 source (see "Measurements"); `headless_chrome`, `fantoccini`, Playwright and Puppeteer were **not fetched** (owner ruling for
this spike) and are judged from their public descriptions only, which each place says. Anything not measured says so.

## Context

Epic #17 builds the web UI (ADR 0010: a Leptos WebAssembly client served as a content-hashed bundle with a strict CSP).
Component code is not host-testable (ADR 0010 section E), so the only tests that see a rendered page are browser tests.
They have to answer five questions:

- how a Rust test drives the host's headless Chrome (Google Chrome 158.0.8127.36 at `/usr/bin/google-chrome`; there is
  **no chromedriver** on the host) without a Node toolchain or a network install;
- how screenshots stay byte-stable enough to compare with committed baselines, and how a human blesses a change;
- what the pages talk to, so that the router, its headers and its authentication are the production code (ADR 0004 section 3, ADR 0009,
  ADR 0010 section 7), with the limits of fakes stated (section 4);
- how a test proves that nothing leaves loopback, and that the page's own CSP (ADR 0010 section 5) is untouched by the
  harness (the CSP check of ADR 0010 M1 and risk list needs "zero `securitypolicyviolation` events");
- what the gate does when Chrome is absent, and what a synthetic H.264 fixture looks like for the live and playback tests
  of ADR 0008 (no site footage may be committed, ARCH-7).

Standing constraints: TEST-5 (no real clocks, network or sleeps; a real clock only as a hang guard), ARCH-1..7, the
workspace `unsafe_code = "forbid"`, and ADR 0010's rule that the host `cargo test --workspace` never compiles Leptos.

## Options

### A. Driver

1. `chromiumoxide` 0.9.1 (CDP over a WebSocket, tokio). Measured in round 1 (M1 to M4): it launches the installed Chrome 158,
   keeps the sandbox, drives it, takes screenshots, intercepts requests, emulates media and viewport, and waits inside the page.
   **Rejected in round 3 (M15):** its source has one transport, a WebSocket (`Connection::connect(ws_url)`; no `pipe` anywhere in
   `src`); `Browser::launch` applies `process_envs` with `cmd.envs(envs)` and has no `env_clear`; `Browser::connect` with an
   `http` URL performs a `reqwest` `/json/version` request. The requirements of this ADR (no debug TCP port, a cleared
   environment, Chrome dying with the harness) therefore need a fork, and its cost is 119 crates (21 not in the lock by exact
   version, 19 after `http` and `hyper` unify; M7).
1b. **A minimal CDP client in the e2e crate over `--remote-debugging-pipe` (about 300 lines on `serde_json`, `base64` and tokio
   channels, all already in `Cargo.lock`).** Measured (M15, M16): a std-only Rust program launches Chrome 158 over the pipe with no
   `unsafe`, a cleared environment and the exact argument list, and gets `Browser.getVersion` back; the browser dies when the
   harness is killed. **Chosen.** It removes the whole chromiumoxide dependency list from section 10.
2. `headless_chrome` (blocking CDP driver). **Not fetched; judged from its documentation only.** A blocking API sits badly
   with the harness, whose backend (the real router, the fake server) is async and runs on the test's own runtime, so every
   call would need a thread bridge; no measurement exists for Chrome 158. Rejected on that reasoning only. It is the
   fallback if the in-crate client ever becomes a burden (risk 3).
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
   ports, listening on `127.0.0.1:0`.** Chosen: the routes, the CSP and security headers, the cookie, CSRF and
   `Origin` rules and the route table are the production code; only the stores and clocks are fakes (ARCH-3 already lets
   the api crate take them as generics). What fakes **do not** cover: the real stores (SQLite, the vault), the HTTP/2 and TLS
   listener of ADR 0004 and ADR 0009 (the harness speaks plain HTTP/1.1 on loopback, section 4), and any behaviour that only the
   accept loop of the `cli` crate adds.
2. A static mock server returning canned JSON. Rejected: it duplicates the contract and drifts from `docs/openapi.json`;
   a header or cookie bug in the real router would never show.
3. The real `wardenlens serve` binary on a temporary config. Rejected: it needs a vault, an index and real files, uses the
   real clocks, links everything, and is one step from the production paths the standing constraints forbid touching.

### C. Comparing images

1. **Compare PNG bytes first; on a difference decode both and compare per pixel with a documented tolerance (section 6).**
   Chosen. Needs a PNG decoder, a crate or an in-crate one (no PNG crate is in `Cargo.lock` today; section 10).
2. Exact byte equality only. Rejected: a Chrome patch release may move an anti-aliased pixel; the gate would then fail on a
   change nobody can see.
3. Comparing inside the browser (decode with `createImageBitmap`, diff on a canvas, no decoder crate). Rejected: the
   comparison logic could not be unit-tested natively and would be JavaScript the CSP of ADR 0010 section 5 cannot carry.

## Decision

**A dev-only workspace crate `crates/wardenlens-e2e` drives the host's headless Chrome over CDP through a minimal in-crate client on `--remote-debugging-pipe`. Chrome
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
- Its `[dependencies]` are crates **already in `Cargo.lock`**: `serde_json` 1.0.154, `base64` 0.23.1 (the version `wardenlens-api`
  and `wardenlens-onvif` use), `tempfile` 3.27.0, `axum` 0.8.9 (`axum::serve` serves the test router; features `http1` and `tokio`
  only, as `wardenlens-api` uses them), `tokio` and `hyper` (already members of the lock), `sha2` 0.11.1; plus **one new decision, a
  PNG decoder** (section 10). No `chromiumoxide`, no `reqwest`, no WebSocket client. The Leptos crate stays wasm32-only; the e2e
  crate never compiles it, it serves the **built bundle**.
- **Tests that need Chrome and a bundle carry `#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]`**, and
  `scripts/gate-ui` runs them with `cargo test -p wardenlens-e2e --locked --tests -- --ignored` (section 9). Why `#[ignore]` and not a
  cargo feature with `required-features`: the gate's `test` step uses `--all-features`, which would switch the feature on and
  run the browser tests before the bundle exists. The harness's own unit tests (tolerance, bless logic, Chrome discovery,
  the argument list and environment) are ordinary tests and run in the workspace `test` step with no Chrome.
- **The fakes are written once, in this crate, for exactly the parameters of the router constructors as they stand** (`crates/wardenlens-api/src/lib.rs`):
  `router_with_sessions(store: Arc<S: TokenStore>, directory: D: CameraDirectory, status: C: CameraStatus, storage: T:
  StorageStatus, recordings: R: SegmentLister, files: F: SegmentFiles, sessions: SessionPorts<U, SS>)`, where
  `SessionPorts { users: U: SessionUsers (= UserStore + UserAdmin), sessions: SS: SessionStore, config: SessionConfig, clock:
  Arc<dyn Clock + Send + Sync>, ui: Option<UiAssets> }`. `MonotonicClock`, the event ports and the live ports are **not**
  router parameters today; a fake for one is added when a route takes it. If `wardenlens-api`'s own tests already hold
  equivalent fakes, #285 states that in its PR and a follow-up moves them to one shared place; this ADR does not decide that.
- **Paths never depend on the working directory.** Everything the harness reads or writes is anchored to the workspace root
  (`Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")`). Build output: `CARGO_TARGET_DIR` when set and `<workspace root>/target`
  otherwise, called `<target>`; the diff images go to `<target>/e2e/`. **The bundle is read from `$WARDENLENS_UI_DIST`, whose
  default is `<workspace root>/target/ui/dist`** (where `scripts/ui-build` writes, whatever `CARGO_TARGET_DIR` says). Baselines and
  fixtures come from the crate directory. A relative `WARDENLENS_UI_DIST` is resolved against the workspace root, not against the
  crate directory `cargo test` runs in.

### 2. Finding, validating and launching Chrome, and the CDP transport

**Transport: a minimal in-crate CDP client over `--remote-debugging-pipe` (option 1b).** Evidence in M15 and M16:

- `chromiumoxide` 0.9.1 cannot do it without a fork (Options, A1).
- A std-only Rust program (compiled with plain `rustc`, **no `unsafe`**) launched Chrome 158 over the pipe: `std::process::Command`
  runs `/bin/sh -c 'exec "$0" "$@" 3<&0 4>&1 </dev/null >/dev/null' <chrome> <args...>` with `stdin` and `stdout` piped; the shell
  turns the child's stdin pipe into **fd 3** (Chrome reads commands there) and its stdout pipe into **fd 4** (Chrome writes there),
  then points fds 0 and 1 at `/dev/null`. `CommandExt::pre_exec`, the usual way to place a descriptor, is `unsafe`, which the
  workspace forbids; the redirection needs none. Messages are JSON objects each terminated by a NUL byte. `Browser.getVersion`
  was answered in 0.7 to 0.9 s including Chrome's cold start.
- **What the pipe removes:** no TCP debug port at all (no unauthenticated endpoint, no `/json` list, the round 2 "residual risk"
  paragraph is gone); no stderr URL discovery (so no reliance on `DevToolsActivePort` or a printed line); no `reqwest` request
  through a proxy; and **Chrome exits when the harness dies** (M16), so a killed test run leaves no browser behind.
- **The client** (`wardenlens-e2e::cdp`, an estimate of 300 lines): one reader thread reads NUL-terminated frames with a **frame cap of
  64 MiB** (a longer frame is an error that kills the browser) and forwards each parsed message through a **bounded** channel (capacity
  1024; a full channel fails the test with `CDP event backlog` rather than growing without limit) into the test's tokio runtime; requests
  carry increasing ids and are matched with `tokio::sync::oneshot`; events go to per-method subscribers; **exactly one flat session per target, obtained only through browser-level auto-attach**
  (section 3 item 7: the harness never calls `Target.createTarget` and never `Target.attachToTarget` itself, so no target is attached
  twice; M28); each command has a **20 s hang guard**. **Writes go through one writer
  thread** that owns `ChildStdin` and receives the encoded frames from a bounded channel (a blocking `write_all` on a pipe that Chrome
  has stopped reading must never stall the tokio runtime; `spawn_blocking` was rejected because its pool is shared with the test's other
  blocking work and a stuck write would hold a pool thread for good). A reader that sees EOF, **or a child that has exited** (a
  waiter thread blocks on `Child::wait` and reports the exit status), fails every pending command with the cause (ERR-6): the exit
  status **plus the stderr tail**, never an unexplained "closed". It implements only the methods this ADR names (Target, Page,
  Emulation, Network, Fetch, Runtime, CSS, DOM, Animation, Input, Accessibility).
- **Stderr is drained continuously** by a second thread (it must never block Chrome) **through a bounded reader**: each line is read
  with `Read::take(4096)` on a `BufReader` (so a line without a newline cannot grow a buffer; the excess is skipped to the next newline),
  the last 50 lines are kept for the failure message, nothing else is retained. **The drain's `join` is bounded by a 30 s guard** (*amended by #898*, was 5 s; the
  thread is left to die with the process if the pipe stays open). (M15: 2 702 bytes of Chrome stderr were drained during one run.)
- **EOF can lag when the wrapper is used.** `google-chrome` starts `cat` helper processes that hold the pipe descriptors 3 and 4 open
  (adversary `r5_eof.py`, M25): after Chrome was killed the harness read EOF in 0.03 to 0.24 s, and in two of four runs (both with the
  wrapper) the `cat` processes were still alive at that instant; an earlier review measured up to about 5 s. **The harness bounds it:**
  child exit is an EOF equivalent (the waiter thread above), teardown drops the harness's own pipe ends and waits at most **30 s** (#898) for the
  read side to end, and then proceeds. The `cat` processes hold only pipes, no file under the profile, so they cannot recreate it; **the
  profile scan of the teardown (below) cannot see them** (their command line does not name the profile), which is a stated residual, not
  a measured absence. With the real binary there is no `cat`.

**Discovery.** The harness uses, in order: `$WARDENLENS_CHROME`; then the fixed list `/usr/bin/google-chrome`,
`/usr/bin/google-chrome-stable`, `/usr/bin/chromium`, `/usr/bin/chromium-browser`. **If `WARDENLENS_CHROME` is set, it alone is
used, exactly as given** (canonicalised, no sibling swap): a wrong value is an error, never a silent fallback, and a wrapper path
given there is used as a wrapper. **The fixed list prefers the real binary**: `google-chrome` is a wrapper (`/usr/bin/google-chrome` is
a symlink to `/etc/alternatives/google-chrome`, then to `/opt/google/chrome/google-chrome`, a shell script that `exec`s
`/opt/google/chrome/chrome`; it also adds `CHROME_VERSION_EXTRA`, `CHROME_WRAPPER` and `GNOME_DISABLE_CRASH_DIALOG` to the
environment and starts the `cat` helpers above, M15, M25). For a **fixed-list** entry whose canonical file starts with `#!`, a sibling
file named `chrome` in the same directory that starts with the ELF magic `\x7fELF` is used instead; otherwise the wrapper is used. The
runtime check below is what guarantees the flags arrived either way. **Documented for developers: point `WARDENLENS_CHROME` at the
real binary (`/opt/google/chrome/chrome` on this host) to skip the wrapper.** M15 ran both forms and both showed the same command line.

**Validation, before any launch:**

1. the path exists, is a regular file and is executable (`std::fs::metadata`, mode bit `0o111`);
2. `<chrome> --version` with a **60 s** wall-clock hang guard (*amended by #898*, was 5 s) prints a product name followed by `<major>.<minor>.<build>.<patch>`:
   `Google Chrome 158.0.8127.36` was measured (35 ms, M5); `Chromium` and `Google Chrome for Testing` are accepted by taking
   the first dotted four-number group after any product text (the Chrome-for-Testing form is **not** verified here, it is not
   installed). **The run carries the three safety switches of "Launch and the safety rule" before `--version`** (#469; unit test
   `version_run_carries_the_three_safety_switches_then_version`), and **uses an
   allow-list environment of its own: `PATH` (copied), `HOME` and `TMPDIR` both set to one temporary
   directory `<base>/wl-e2e-ver-<pid>-<random>` (created like `<dir>`, see "Profile and temp path", and removed afterwards) and `TZ=UTC`; no
   `FONTCONFIG_FILE`**, so it neither reads nor writes the developer's real home or temp directory. **The full version string is the one
   thing compared with the sidecar of each baseline (section 6); the same rule is used in both places.**
3. the shell: `/bin/sh` must exist and be executable; **a missing `/bin/sh` is reported as such** (`wardenlens-e2e: /bin/sh is missing;
   the pipe launch needs it (ADR 0011)`), not as a Chrome failure;
4. any failure prints one line that **names the variable**, the path or the list tried, and the observed cause (ERR-6), for
   example `wardenlens-e2e: cannot run Chrome: WARDENLENS_CHROME=/nonexistent/chrome: No such file or directory (os error 2);
   install Google Chrome or set WARDENLENS_CHROME to a Chrome or Chromium executable (ADR 0011)`. (The library errors of M5 name
   neither the path nor the variable, which is why this step exists.) **A Chrome that exits early** (before the first protocol
   answer) reports its **exit status and the stderr tail** (section 2, client).

**One source of truth.** This Rust validation is the only Chrome check. `scripts/gate-ui` does **no** shell pre-check; it runs the tests
and relies on the harness message (section 9). (ADR 0008 section 11's browser script looks for `$WARDENLENS_CHROME`, then `google-chrome`,
then `chromium` in `PATH` and skips when none is found; this harness has the stricter fixed list above and never skips. The two are
not unified here; follow-up F1.)

**Launch and the safety rule.** **Every Chrome the harness starts, the `--version` run included, carries the catch-all resolver rule, the proxy
off switch, the component-update off switch and a cleared environment.** The sandbox is always on: **never `--no-sandbox`**; if
Chrome cannot start with it (a root container without user namespaces) the failure is reported with Chrome's own stderr and the test
fails; there is no option to turn it off. The process tree measured in M1 has no `--no-sandbox` and every renderer and the sandboxed
utility process shows `Seccomp: 2` and `NoNewPrivs: 1`.

- **`sh -c` and SEC-5.** SEC-5 forbids building shell strings and passing untrusted input to `sh -c`. The launch obeys it: the script
  is a **constant** (`exec "$0" "$@" 3<&0 4>&1 </dev/null >/dev/null`), the Chrome path and every argument are **positional parameters**
  (`$0`, `$@`), never spliced into the script, and the path is the **canonical absolute path** from discovery. A path with a space or a
  quote is therefore just a string. A unit test launches a harmless stand-in whose path contains a space and a `;` and asserts it ran
  with the arguments intact.
- **Every switch is written `--key[=value]`**, with its two leading dashes, because the child is started with `std::process::Command`
  and nothing adds them. (A bare `host-resolver-rules=...` would be read by Chrome as a **URL to open**, the resolver layer would
  silently disappear and a test that merely looked for the substring would still pass; the round 2 text said `.arg("x=y")`, which was
  the `chromiumoxide` convention and is wrong here.) The reverse mistake is also real (M1: with `chromiumoxide`, `--x=y` became `----x=y`
  and was ignored); the exact-list test below catches both.
- **The argument list is committed and compared exactly.** `crates/wardenlens-e2e/chrome-args.txt` holds it, one entry per line, with
  `{PROFILE}` standing for the per-browser profile directory; **lines starting with `# ` are comments and are ignored by the test**
  (they mark the blocks below). The unit test asserts that the argument vector the builder produces **equals the non-comment lines
  exactly** (same entries, same order, `{PROFILE}` substituted), with **no deny-list and no filtering**: an added, removed, altered or
  dash-less entry fails it, and so does `--no-sandbox`, `--remote-debugging-port`, `--proxy-server`, `--proxy-pac-url` or a second
  `--host-resolver-rules`. The list below is normative:

```
# harness safety and transport (the first six entries)
--headless=new
--user-data-dir={PROFILE}
--remote-debugging-pipe
--host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE 127.0.0.1
--no-proxy-server
--disable-component-update
# defaults that chromiumoxide passed in the M1 measurements (read back from /proc/<pid>/cmdline), minus its
# --remote-debugging-port=0, --disable-popup-blocking and --enable-features=NetworkService,NetworkServiceInProcess
--disable-background-networking
--disable-client-side-phishing-detection
--disable-component-extensions-with-background-pages
--disable-sync
--metrics-recording-only
--disable-prompt-on-repost
--disable-background-timer-throttling
--disable-hang-monitor
--mute-audio
--disable-renderer-backgrounding
--hide-scrollbars
--disable-default-apps
--enable-automation
--use-mock-keychain
--no-first-run
--disable-dev-shm-usage
--disable-extensions
--disable-breakpad
--enable-blink-features=IdleDetection
--disable-backgrounding-occluded-windows
--disable-ipc-flooding-protection
--password-store=basic
--noerrdialogs
--ozone-platform=headless
--ozone-override-screen-size=800,600
--use-angle=swiftshader-webgl
--disable-features=TranslateUI,MediaRouter,WebRtcHideLocalIpsWithMdns,IsolateSandboxedIframes,FedCm,WebPayments,ServiceWorkerPaymentApps
# determinism (section 5)
--force-device-scale-factor=1
--font-render-hinting=none
--force-color-profile=srgb
--disable-lcd-text
--disable-gpu
--disable-smooth-scrolling
--run-all-compositor-stages-before-draw
--lang=en-US
about:blank
```

  Three entries of `chromiumoxide`'s default set are **deliberately not carried over**: `--disable-popup-blocking` (popup blocking is
  what refuses a `window.open` without a user gesture, M21; section 3 item 7), `--remote-debugging-port=0` (the transport is a pipe),
  and **`--enable-features=NetworkService,NetworkServiceInProcess`**: `NetworkServiceInProcess` runs the network service inside the
  browser process, which weakens its sandbox, and nothing needs it (the pipe probes of the reviews and of `277r3/rs/pipe.rs` never passed it and Chrome 158
  loaded, navigated and screenshotted normally; **M2 was measured with it, so #285's re-measurement covers its removal**).
  `MediaRouter` is added to `--disable-features` so that Cast discovery, which uses multicast DNS from the browser process, is off;
  **whether the browser process sends any multicast with it off is unmeasured** (section 3, last paragraph). **#285 repeats the ten-shot,
  two-run and four-concurrent-run comparison of M2 with exactly this list before the first baseline is blessed**: M2 was measured with
  `chromiumoxide`'s own list, and M15 to M25 with shorter lists.
- **Environment: a builder, an allow-list, no `set_var`.** The launch builder is a pure function `chrome_command(chrome, profile,
  parent_env: &BTreeMap<String, String>) -> Command` and **takes the parent environment as a parameter**; the process environment is
  never read inside it and never modified (`std::env::set_var` is `unsafe` in edition 2024 and the workspace forbids `unsafe`).
  The child gets **exactly** `PATH` (copied from `parent_env`), `HOME` (the profile directory `<dir>/profile`), `TMPDIR` (**`<dir>/tmp`**, inside the
  per-browser directory `<dir>`), `FONTCONFIG_FILE` (`<dir>/fonts.conf`, section 5) and **`TZ=UTC`**: nothing else, no `LANG`, `LC_*`,
  `LANGUAGE`, `http_proxy` and its relatives, `DISPLAY` or `XDG_*`. (`TZ=UTC`, a constant and never copied from the parent, makes every
  time source Chrome reads from the system zone UTC, including `document.lastModified`, which the clock freeze also covers, #471:
  M23, `r1b_tz_utc.py`.) **The environment unit test asserts that the key set of the command's environment equals exactly `{PATH, HOME,
  TMPDIR, FONTCONFIG_FILE, TZ}`**, that `TZ` is `UTC`, and that `HOME`, `TMPDIR` and `FONTCONFIG_FILE` are inside the browser directory `<dir>`,
  for synthetic parent maps that hold `TZ=Pacific/Auckland`, `LANG`, `LC_ALL`, `LANGUAGE`, `http_proxy`, `https_proxy`, `all_proxy` and
  `HTTP_PROXY`. **Planted tests (c) and (d) of section 3 pass such synthetic maps to the builder** (and, for the live proxy check, to a
  child that is started with them); they never call `set_var`. (What a running Chrome shows in `/proc/<pid>/environ` is larger than
  the allow-list, because `/bin/sh` adds `PWD` and the wrapper adds its three variables: M15 measured `{HOME, PATH, PWD, TMPDIR}` for the
  real binary and the same plus the wrapper's three for `google-chrome`. The test is on what the builder passes.)
- **Runtime check of the command line: detects and kills; prevention is the exact-list test.** After the first protocol answer the
  harness reads `/proc/<chrome pid>/cmdline` (the pid `Command` returned), splits it on NUL **and drops the final empty element that the trailing NUL produces**, and **requires `argv[1..]` to equal the
  non-comment lines of `chrome-args.txt` exactly** (`{PROFILE}` substituted), the same comparison as the unit test and for the same
  reason: a presence check passed a duplicate `--host-resolver-rules` (the last one wins, so the catch-all was replaced) and an added
  `--remote-debugging-port=0` in the adversary's probe (`r4_cmdline_presence.py`, M24), while the exact comparison rejects those and
  `--proxy-server`, `--proxy-pac-url` and any other extra. A mismatch kills Chrome and fails the launch. **It assumes an exec chain from
  the wrapper**: `/bin/sh` `exec`s the wrapper, which `exec`s the binary, so the pid keeps its identity and its `cmdline` is the real
  Chrome's (M15: true for both the wrapper and the binary); a wrapper that forked instead would show its own command line and fail the
  check, which is the safe direction. It runs **after** Chrome started, so it detects and kills; it cannot prevent a first request,
  which is why the list is also tested before launch. (#991: a process that has only just started has an empty `cmdline` until the
  kernel has noted its arguments, so an empty one is read again for at most 5 s, within the guard of the launch; one that stays empty
  is a mismatch like any other.)
- **Profile and temp path: one pinned layout, and the Unix socket arithmetic.** A fresh directory per browser under a short base
  `<base>`, named `wl-e2e-<pid>-<random>` (`<pid>` up to 7 digits, the kernel's `pid_max` ceiling of 4 194 304; `<random>` exactly 8
  characters), `<dir> = <base>/wl-e2e-<pid>-<random>`, holding `profile/`, `tmp/`, `fonts.conf` and `harness.pid`, with `HOME` and
  `--user-data-dir` set to `<dir>/profile` and `TMPDIR` to `<dir>/tmp`. **`<dir>` is created exclusively and with mode 0700**
  (`tempfile::Builder` with `rand_bytes(8)` and `prefix("wl-e2e-<pid>-")`, which creates the directory with `mkdir` and fails if it
  exists, and sets permissions `0o700`; the result is taken out of the `TempDir` guard so that nothing else deletes it) **and is removed
  with `std::fs::remove_dir_all`** in the teardown below. **Chrome creates `<TMPDIR>/<prefix><XXXXXX>/SingletonSocket`**, and a Unix
  socket path must fit `sun_path`, which is **108 bytes including the terminating NUL, so at most 107**. The path is `len(TMPDIR) + 1 +
  len(prefix) + 6 + 1 + 15`. **Measured prefix:** `com.google.Chrome.` (18 bytes; M30, Google Chrome 158, where a base of 38 gave exactly 107).
  **Longest known prefix:** Chromium's `org.chromium.Chromium.` (22 bytes; **from the source, unmeasured here**, Chromium is not installed),
  so the cap is derived from 22: `len(TMPDIR) + 1 + 22 + 6 + 1 + 15 = len(TMPDIR) + 45 <= 107`, hence `len(TMPDIR) <= 62`; with `TMPDIR =
  <base>/wl-e2e-<pid>-<random>/tmp` that is `len(<base>) + 1 + 7 + 7 + 1 + 8 + 4 = len(<base>) + 28`, so **`len(<base>)` is at most 34**.
  The base is `std::env::temp_dir()` when its length is at most 34 bytes, otherwise `/tmp` (4); a unit test computes the socket path length
  for the longest `<pid>` and the 22-byte prefix and asserts 107 or less. (The round 1 failure, `Socket path too long`, M1, was a base of
  about 100 bytes; M30 shows bases of 34, 35 and 38 starting with the 18-byte prefix.) With the pipe the only sockets are those Chrome
  makes for itself, so this is the one path constraint.
- **Teardown is an explicit `async fn`, never `Drop`.** Every test ends with `browser.teardown().await`, called by `Fixture::run`, also after
  a panic of the test body (section 4), or by `Fixture::finish`. **`Drop` does best-effort work and nothing else**: it calls `Child::kill`
  (non-blocking), logs that teardown was not called, never waits, never calls `blocking_recv` or any other blocking call from a runtime thread, and **never panics** (ERR-1; a panic in `Drop`
  during unwinding aborts); whatever it could not do is left to the next run's start-up cleanup. **The teardown order (changed in #470 round 5):** (1) **kill Chrome at
  once**, SIGKILL of its process group (Chrome is spawned with `process_group(0)`; there is **no `Browser.close`**, which runs unload handlers and detaches sessions,
  M36 and M40); (2) wait for the child, up to 30 s (#898); (3) close the harness's pipe ends,
  join the stderr drain **and the writer thread** (each bounded by a 30 s guard, above); (4) **scan `/proc` until no process names the
  directory `<dir>` in its command line**; (5) remove `<dir>` with `std::fs::remove_dir_all` and **check that it is gone**, repeating
  the scan and the removal once if it is back; (6) **only then release the process-wide semaphore permit** (section 4). A permit released
  first would let the next test start while the previous Chrome still holds memory and its directory. **Failure is loud:** if the scan
  of step 4 reaches its 30 s expiry with a process still naming `<dir>`, or if `<dir>` still exists after the repeat, **the test fails and
  the message names the path** (and the surviving pids); **the existence check of step 5 is the real guard**, the scan only makes it
  likely to pass. **How the scan waits without a TEST-5 sleep in a test:** the polling loop lives in the **harness library**, not in a
  test, as a bounded guard loop (`tokio::time::timeout` around a loop that re-reads `/proc` and awaits `tokio::time::sleep` of 50 ms
  between rounds): TEST-5 allows a real clock as a hang guard, and a poll step inside a library whose total is bounded by the guard is
  that, not a test waiting for time to pass. Measured (M25, security `teardown3.py`): deleting the profile right after `kill` and
  `wait`, **with no scan, left the directory recreated in 1 of 3 runs here (2 of 3 in the review)**, by a helper process that was still
  writing; hence steps 4 and 5. M15: after kill, wait and the scan no process named the profile and the directory was gone.
- **Orphans: none for the browser, one leftover directory.** With a pipe Chrome exits when the harness is killed: M16 killed a harness
  with SIGKILL and 3 s later the main Chrome pid was gone and no process named the profile, for the wrapper and for the real binary
  (the round 2 TCP port design left Chrome running, adversary q2). A harness killed by SIGKILL cannot run `Drop`, so its
  `wl-e2e-<pid>-*` **directory stays in `<base>`**. **Start-up cleanup**, run once per process before the first launch:
  it considers only entries of `<base>` whose names start with `wl-e2e-`, that are **directories** (an `lstat`, never following a
  symlink, so a symlink named `wl-e2e-x` is skipped untouched) and that are **owned by the current uid**; an entry that cannot be read
  or removed (another user's, permission denied) is skipped, **never fatal**. **`harness.pid` holds the harness pid and its start time**
  (`starttime`, field 22 of `/proc/<pid>/stat`, counted after the **last** `)`: a command name may hold spaces and
  parentheses, #469): an entry is **live** only if that process exists **and** has the same start time, so a
  pid that the kernel has since reused for an unrelated process does not keep a dead harness's directory forever (and a reused pid never
  makes a live directory look dead). A live entry is left alone; a dead one is removed; **an entry with no `harness.pid` or an unreadable
  one is removed only if its modification time is older than 1 hour**. **Why a concurrent harness's directory is not deleted:** the
  directory is created with `mkdir`, so its modification time is "now"; the file is written (temp name, then rename) within
  milliseconds; between the two the entry has no pid file but is **younger than 1 hour**, so the age rule leaves it alone; after the
  rename it has a pid file with a live pid and start time. A harness writes its own `harness.pid` **before** it runs the cleanup, so it
  never judges its own directory. The remaining case, a harness that hangs for over an hour between `mkdir` and the pid file, would lose
  its directory: that is a stated residual, bounded by the test guard (minutes) being far below it.
- **Timeouts (hang guards, TEST-5 (a)):** launch to first protocol answer 60 s (measured 0.7 to 0.9 s cold in M15), each command 20 s,
  each wait 20 s (section 5, item 6), and **each test 60 s measured from the moment its semaphore permit is taken** (time spent
  queued behind the other tests is not charged to it, section 4).
  *Amended by #898:* the guards of the start and the end of Chrome were 5 s (`--version`), 8 s (launch, starting page) and 5 s (each
  teardown wait), and they ended tests on a host that was only busy (9 `--version` runs and one launch in the kept gate logs): a cold
  start reads about 250 MB of Chrome from a disk that others use, and TEST-5 (a) asks for 30 s at least. They are now 60 s, 60 s and 30 s. A guard of a
  test includes the start, so it is `START_GUARD` (180 s: the sum of the guards of the `--version` run, the launch and the starting page; the commands after
  them, which adopt the page, have the 20 s of any command and are not in it) **and** the
  test's own 60 s: a start that hangs then fails with its own message, which holds what Chrome wrote, and a slow one does not use up
  the time of the test. The guard of the launch covers its first command also, which had the 20 s of a command.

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
   proxy, bypassing the resolver rule (the adversary's first probe set, `adv277/*`, M9: their Chrome carried the catch-all rule but **neither** `--no-proxy-server`
   **nor** `--disable-component-update` and inherited the environment; the proxy was a fake on loopback that never forwarded, and the
   proxy variables were set only in the probe that tested them).
3. **Request interception** (`Fetch.enable` on every request): `http`/`https` requests to anything but the origin
   `http://127.0.0.1:<test port>` are failed with `BlockedByClient` and **logged**. `data:` and `blob:` URLs are not network
   requests and are allowed (the production CSP admits `data:` images and `blob:` media and images, ADR 0010 section 5); whether
   `Fetch` pauses them was **not measured**; every other scheme (`file:`, `ftp:`, `chrome:`, `chrome-extension:`, `filesystem:`,
   `about:` other than `about:blank` and `about:srcdoc`, the same-origin frames the production CSP admits, which are allowed) is logged as a
   violation (and failed). Interception does **not** see WebSockets (table above). **Nor does it see speculative network**: a
   `<link rel=preconnect|dns-prefetch|prefetch|preload|modulepreload|prerender>` to another origin opens a connection (and an `https` one sends a
   TLS ClientHello) that interception, the CSP and `webSocketCreated` all miss (M34). Two layers: the reporter script fails the test for every
   such link outside the page's own origin, however it gets into the document (markup, script, `setAttribute`, `rel`/`href` setters,
   `relList`: a `MutationObserver` from document start, wrapped setters, a scan at `DOMContentLoaded` and `load`), and the profile is started with
   `net.network_prediction_options = 2` ("Preload pages" off), written to `profile/Default/Preferences` before Chrome starts, which stopped the
   connections in the measurement. The reporter is **best effort** (a page that blinds it in a way not measured here would not be reported); the preference is the
   control. **Browser-process fetchers** (FedCM, payment manifests) are not seen by `Fetch` at all and are closed by disabled features (M38); **WebTransport** is
   denied and detected, not prevented by a switch (M37). Unload-time requests are never made: the browser is killed at the end of a test, not closed (M36).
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
7. **Every target is covered, not only the test's page, and the page is adopted, not created.** Per-page interception, the binding
   and the WebSocket log do not reach a popup, a `target=_blank` link or a worker: M21 (security `popup.py`, reviewer `popup_rv.py`)
   shows that with `--disable-popup-blocking` a `window.open` and an anchor click each opened a **second page target to another
   loopback port**, which received its request, with **nothing** in the page's interception log. The harness therefore:
   - (a) **adopts the command-line `about:blank` page as the test's own page.** Chrome starts with that page and a `browser_ui` target
     (`chrome://omnibox-popup.top-chrome/`) already present; a harness that also called `Target.createTarget` got a **second** page
     and attached it twice (M28, `277r4adv/autoattach_initial.py`: three attached targets before the harness's own page). **The harness
     never calls `Target.createTarget` and never `Target.attachToTarget`**: before auto-attach it lists `Target.getTargets`, requires
     **exactly one `page` target** and remembers its `targetId` (under load the page can appear late, so none yet is polled for up to the
     60 s launch guard; two or more fail at once; either failure names the list, #469); auto-attach then attaches it
     (already running, so not paused), the harness enables the layers on its session and **only then navigates it** to the test URL, so
     the init scripts apply to that navigation. Exactly **one session per target**;
   - (b) enables **browser-level auto-attach**, `Target.setAutoAttach { autoAttach: true, waitForDebuggerOnStart: true, flatten: true,
     filter: [{type: "browser", exclude: true}, {type: "tab", exclude: true}, {type: "browser_ui", exclude: true}, {}] }`, and repeats it
     on every attached session so children are attached too. **The filter is exclude-style and ends in a catch-all `{}`** (round 5 of this
     ADR, implemented by #470): `browser` and `tab` are Chrome's own defaults and `browser_ui` is the target Chrome starts with
     (`chrome://omnibox-popup.top-chrome/`, M28), so none of them is ever attached; **every other type, including one a later Chrome adds, is
     attached, paused, and refused by the allow-list of item (d)**, so the filter fails closed instead of silently never seeing a type (a
     list of five included types did not). M33: with this filter the starting Chrome attached exactly the adopted page.
   - (c) for **every attached target**, while it is paused at start, enables `Fetch`, `Network` logging (`webSocketCreated`) and the
     CSP binding with the init scripts of section 4 and item 8, **then** sends `Runtime.runIfWaitingForDebugger`; **`Page.enable` on every
     page session, and every `Page.windowOpen` event is recorded as a violation** (M21: the event reported the URL even when the
     popup blocker refused the call). **All of this is done by handlers that run on the CDP dispatcher task** (`Cdp::on_event`), which
     record before they return and spawn what has to be sent, never by a consumer that reads events in the test's own task: a popup that
     is paused holds `Input.dispatchMouseEvent` (the `mouseReleased` of its click) open, so a sequential consumer deadlocks (#469). The
     same inline order means that once any command is answered, everything Chrome sent before it has been recorded (the end-of-test
     check is one round trip on the browser connection and one on the page);
   - (d) applies an **allow-list, not a deny-list**: the adopted page and its `iframe` targets are allowed; **every other attached
     target fails the test** (type and URL in the message), whatever its type, so a type added in a later Chrome fails closed. (The
     production CSP has no `frame-src`, `default-src 'none'` applies, so iframes are same-origin `about:blank` or `srcdoc` at most.)
     **A refused target is failed closed, given the wrappers, resumed, and left open** (#470; #469 asked for a close instead of a resume, and
     M31 shows that a close does not work): `Fetch.enable` with every request of its session failed whatever its URL (without it the popup's
     navigation sent a request to the other loopback port); the binding, the reporter and the WebRTC wrapper run **in its first document at once**
     (`runImmediately`), because the opener can reach that document before anything else (`w.RTCPeerConnection`, M32); and
     `Runtime.runIfWaitingForDebugger`, because the opener's `window.open` waits for the popup and a paused one holds the opener's click open even
     after `Target.closeTarget` answered `success` (M31). It is **not closed**: a request that `Fetch` has paused and the harness has not answered
     yet is continued by Chrome when the target goes away, so closing right after the resume let `GET /popup` through in about one run in four
     (M31). It stays open, every request failed, until the browser is torn down. (A target with no session in its event, or one whose layers
     cannot be enabled, can only be closed. **A target that cannot be closed either, a dedicated worker, stays paused and is not inert** (M40): the moment the harness finds one (its layers failed on a
     non-page target, or `Target.closeTarget` errored) it records the violation **first** and then **kills Chrome at once**; the end-of-test check returns the recorded
     violations (a transport error of the dead browser never hides them). Targets that are announced (`Target.setDiscoverTargets`, `Target.targetCreated`) and never
     attached are recorded too. **Nothing navigates a page or closes the browser at the end of a test**: the end is the fence (round trips on the browser, the page and each
     refused session), the verdict of the report, and a SIGKILL of Chrome's process group; the teardown always kills. A SIGKILL runs no unload handler, so the unload-time
     requests of M36 are never made.)
   - (e) **keeps popup blocking on** (it drops `--disable-popup-blocking`, section 2) and **never turns it off to make a test pass**.
   M21: with popup blocking on, a script-only `window.open` (no user gesture) **returned `null`, the other listener received nothing
   because the popup blocker refused the call, not because of auto-attach**, and `Page.windowOpen` still reported the URL; a
   `target=_blank` click (a user gesture) created a new target which `Fetch` failed (`blocked: .../anchor`), the other listener received
   nothing and `Page.windowOpen` reported the URL. (The first reading of this measurement in round 4 credited auto-attach for the
   `window.open` case; it was the blocker.) **Interception inside workers and service workers is unmeasured** (they are attached and
   fail the test, but a fetch from a worker that the harness permitted was not probed); #285 measures it.
8. **WebRTC is wrapped, not removed.** ADR 0010 keeps WebRTC as a planned live transport (spike #341), so `RTCPeerConnection` stays. M22
   (adversary `r2_webrtc.py`): a page under the production CSP with the catch-all rule, interception, the WebSocket log and the binding
   all on, creating an `RTCPeerConnection` whose STUN server is `127.0.0.2`, sent **three UDP datagrams to `127.0.0.2`** and every
   harness log stayed empty (resolver rule, interception, `webSocketCreated` and the CSP `connect-src` do not see ICE). M27
   (`277r4adv/iframe_escape.py`, modes `ctor` and `remote`) shows the first wrapper design was **not enough**: obtaining the original
   constructor through `RTCPeerConnection.prototype.constructor` created a connection and sent 3 datagrams to `127.0.0.2`; a **remote
   candidate** at `127.0.0.2` given to `addIceCandidate` made Chrome send **10 datagrams** there, with every harness log empty. The
   wrapper therefore does all of the following, in **one init script registered separately from the clock and the reporter**. It is a
   plain function, not `class extends` (whose prototype chain hands out the original), and it **reads each value of an argument once,
   checks that copy and passes only the copy to Chrome** (#469: a getter that changed its answer on the second read sent 5 and 66
   datagrams past a wrapper that read twice; planted tests (g) and (h) and `each_argument_property_is_read_exactly_once`):
   - wraps `RTCPeerConnection` and `webkitRTCPeerConnection` and **also sets `RTCPeerConnection.prototype.constructor` (and the
     `webkit` one) to the wrapper**, so the original function cannot be reached through an instance or the prototype;
   - checks the **configuration** in the constructor and in `setConfiguration`: every `iceServers[].urls` entry (a string or an array;
     `stun:`, `stuns:`, `turn:`, `turns:`) whose **host is not `127.0.0.1` or `[::1]`** is a violation, and so is **a port that is not
     one the harness has registered** (`World::allow_ice_port`, an allow-list of harness-owned listeners that is **empty by default**; a
     TURN or STUN port of another local service, for example the NVR's own port, is refused; no port may be omitted either, since a
     default port is another local port); the violation is reported through the binding (it fails the test) and **the constructor
     throws** (`TypeError`), so no ICE agent exists;
   - checks **every candidate address** the page hands to Chrome: in `setRemoteDescription` the `a=candidate:` lines of the SDP (the
     fifth field is the connection address, the sixth the port) and any `c=` line, and in `addIceCandidate` the candidate string (also
     `candidate.address` when given): the address must be exactly `127.0.0.1` or `::1` and the port a registered one; otherwise a violation
     and the promise is rejected with a `TypeError`. **It fails closed on anything it cannot parse**: an `a=candidate` or `c=` line that
     does not match the grammar, a host that is a name (including an mDNS `.local` name), an unterminated field, an SDP that is not a string,
     and `null`/`undefined` where a description is required are all violations, never skipped. **The `c=IN IP4 0.0.0.0` that Chrome
     writes in its own SDP is refused too** (#469): no page uses WebRTC yet, so refusing costs nothing; #341 allows exactly that
     address, with a test, when a page has to pass on an SDP that Chrome made;
   - is **present in every realm that runs page script**: the init script is registered with `Page.addScriptToEvaluateOnNewDocument`,
     which runs in **every frame**, and M27 (mode `iframe`) shows it reached a same-origin `about:blank` iframe that the page script
     created (the clock freeze held there and the constructor threw `TypeError: wl: ice stun:127.0.0.2:<port>`, binding report sent, 0
     datagrams). Realms that do not get it are workers (no `RTCPeerConnection` in a dedicated worker in the probes' scope; **not
     measured**) and any frame created in a way the script mechanism does not cover (**not measured**); such a target is an unexpected
     target (item 7) and fails the test.
   The wrapper is **specified, M27 measured the escapes it closes, and planted tests (g) and (h) measure the wrapper itself**.
   **Remaining limits, handed to #341:** (1) with **no `iceServers`** Chrome still gathers **host candidates**. It does not
   multicast mDNS for them, because `WebRtcHideLocalIpsWithMdns` is disabled in the argument list (M35, measured with a candidate pool;
   pinned by a unit test of the list). That was chosen over a wrapper that rejects `setLocalDescription` (#469), and planted tests (g)
   and (h) do not call that method; (2) **TURN over
   TCP** to a registered port is allowed and not probed (the review's probe saw no TCP connection to its `127.0.0.2` TURN listener, but
   did not establish that none could occur); (3) whether **`--force-webrtc-ip-handling-policy`** (for example `disable_non_proxied_udp`)
   would stop the gathering of (1) is **unmeasured** and it is not in the argument list; (4) the wrapper is defence for
   tests, not a security boundary (a page can still reach other APIs); it must be redesigned with the transport. **#341 must revisit
   this item** when WebRTC is designed.

At the end of every test the harness fails it if any of these logs is non-empty (not at the first entry, so the message lists
all of them): blocked or disallowed requests, unexpected WebSockets, CSP violations. **This covers requests that a page makes and
that Chrome reports through CDP. It does not cover Chrome's own browser-process traffic** (below). A test that wants to show a block works
registers the expected entry and asserts it appears; it never turns a layer off.

**Planted tests #285 must contain** (each plants the behaviour in a fixture page served by the harness and asserts the failure
message names it): (a) a **foreign WebSocket** (`ws://127.0.0.2:<port>`); (b) a **WebSocket to another loopback port**, once under
the production CSP (blocked, violation reported) and once from a page served **without** CSP by the harness's own listener
(created, `webSocketCreated` reports it, the test fails); (c) a **proxy environment variable**: a synthetic parent-environment map holding `http_proxy` and `https_proxy` that point at a loopback
listener which records everything is handed to the launch builder (section 2; no `set_var`): the listener receives nothing, a real
Chrome started with that map loads the planted page, and the environment unit test passes;
(d) a **`TZ`/`LANG` variance check**: a synthetic parent map with `TZ=Pacific/Auckland` and `LANG=fi_FI.UTF-8` is handed to the builder,
and in the Chrome it starts the page's `new Date().toString()` equals the UTC rendering, `Intl.DateTimeFormat().resolvedOptions()` reports `UTC` and `en-US`, and
`navigator.language` is `en-US`; (e) a **CSP violation before navigation**: a page with an inline script that is then navigated away
from still fails the test (section 4); (f) a **popup**, three cases, each from the production-CSP fixture page to **another loopback
port**, **with popup blocking left on** (it is never turned off to make this pass): (f1) a **`window.open` inside a click handler**, the
click driven by `Input.dispatchMouseEvent` so that it carries a **user gesture**: a target is really created, auto-attach reports it, and the
test fails naming the target; (f2) a **script-only `window.open` with no gesture**: the blocker refuses it (M21) and the test fails through the
`Page.windowOpen` violation, not through a target; (f3) a **`target=_blank` anchor click**: a target is created and the test fails; in all three
the other listener receives no **request** (a bare TCP connection from Chrome's navigation preconnect is not a request, M31; the tests count connections that
sent a byte, after the browser is gone); (g) **WebRTC, configuration**: an `RTCPeerConnection` with `iceServers: [{urls:
'stun:127.0.0.2:3478'}]`, the same through `RTCPeerConnection.prototype.constructor`, and the same from a same-origin `about:blank` iframe
the page creates, must each throw, be reported and fail the test, and a recording UDP listener on `127.0.0.2` receives nothing, and the same through the first document of a popup the page opens in a click
(`new w.RTCPeerConnection(...)` on the returned window, M32), and with getters that answer differently on a second read (the wrapper copies every value
once and passes only its copy); (h)
**WebRTC, remote candidate**: `setRemoteDescription` with an SDP whose `a=candidate:` line is at `127.0.0.2`, and `addIceCandidate` with
such a candidate, each rejected, reported and failing the test, with the recording listener empty; plus an unparsable `a=candidate` line,
which must also fail closed.

**Not measured, stated as such: Chrome's browser-process traffic.** M9 shows that a Chrome with **no** catch-all rule and a proxy
reaches Google endpoints (accounts, update, gstatic, clients2); no packet capture was ever taken of a Chrome **with** the rule, the
switches and the cleared environment, so "the resolver rule stops it" is an expectation, not a measurement, and the end-of-test
assertions above cannot see it; multicast from the browser process is equally
unmeasured, except mDNS for WebRTC candidates (M35). **The measurement that was planned does not work on this host:** a network namespace that holds only the loopback interface
is not available to an unprivileged user here (`unshare -rn true` fails with `write failed /proc/self/uid_map: Operation not permitted`;
`/proc/sys/kernel/apparmor_restrict_unprivileged_userns` is `1`; `ip netns list` shows nothing usable), while `strace` is installed. A
`strace -f` of a Chrome on this host would let any attempt reach the network, which the standing constraints forbid. **So the browser-
process claim stays unmeasured**, and #285 or the owner picks another method on a host that allows it (a container or CI runner that
permits `unshare --net`, a root-run `ip netns exec` with only `lo`, or a machine with no route) and records the result. Until then **the
ADR's guarantees are limited to requests that pages make and that CDP reports.** `wss:` is also unmeasured (the loopback test server is
plain HTTP, which ADR 0009 section 8.1 allows on loopback). *#473 re-checked on 2026-12-10: `unshare -rn true` and `unshare -n true` still fail here (`Operation not permitted`), so the measurement is **still not
made**; no strace, no capture. The statement stands as written.*

### 4. The backend for pages

- **One router, one listener, one `World` and one fake clock per test**, on the test's own tokio runtime (`#[tokio::test]`),
  listening on `127.0.0.1:0` and dying with the test. Nothing mutable is shared between tests. (A server shared per file
  was rejected after round 1: the first `#[tokio::test]` runtime to finish takes the shared listener with it and every later
  test gets `ConnectionRefused`; and a shared `World` contradicts per-test state under parallel tests.) A `OnceLock` holds
  only **process-wide immutable data**: the bundle's file bytes, the parsed baselines index, the Chrome validation result.
  The router is the real `wardenlens-api` router built by `router_with_sessions`, served with **`axum::serve`** on a tokio
  `TcpListener` (axum is already locked; the hand-written accept loop of the `cli` crate, with its connection bounds, is **not**
  exercised). `ui: Some(UiAssets)`: the **shell** tests load the built bundle from `$WARDENLENS_UI_DIST` (section 1 for the path
  rule); **the planted and fixture pages are served through a synthetic `UiAssets::new(manifest, files)` bundle built per test router**
  (`UiAssets::new(manifest: &[u8], files: Vec<UiFile>)`, `crates/wardenlens-api/src/ui/assets.rs`), so they get the same CSP and headers
  as real pages without touching the real bundle. Because the router adds the CSP and the other headers (ADR 0010 section
  5), **every page in the suite is rendered under the production CSP**. A missing or invalid bundle fails the test with the
  `ui-build` command in the message.
- **Browsers: one Chrome per test, at most `E2E_BROWSERS = 2` at a time**, enforced by a process-wide `tokio::sync::Semaphore`
  the test takes before launching and releases **after** Chrome is killed, waited for and its directory deleted (section 2). Why 2
  and a constant: **one hardened Chrome holding a 2560 px page after a screenshot measured 370 MiB of proportional set size
  (Pss) over 16 processes, 1 338 MiB of Rss (which counts shared pages several times)** (M19); two Chromes are therefore about
  0.75 GiB of Pss on a host with 23 GiB of RAM and 4 cores whose gate shares them with cargo and other agents (load averages of 8 to
  10 were seen), and four concurrent ten-shot runs still produced byte-identical PNGs but took 2.6 s instead of 1 s each (M2): so
  determinism does not depend on the number, only wall time and memory do, and two keep the guards meaningful under load. A host with
  less memory lowers the constant by editing it; `E2E_BROWSERS` is one named constant in the harness, not an environment knob.
  **The per-test guard (60 s and `START_GUARD`, #898) starts when the permit is taken**, not when the test is queued.
- The server is plain HTTP on loopback, which ADR 0009 permits (TLS is mandatory off loopback only); the browser's `Origin`
  is `http://127.0.0.1:<port>`, the same as the `Host`, so the `Origin` rule (ADR 0009 R1) is exercised for real.
- **HTTP/1.1 only, so six connections per origin.** Browsers do not speak HTTP/2 without TLS, so the harness's plain loopback server is
  HTTP/1.1 and Chrome opens at most **six** connections to it. Every long-lived body (a live media response, ADR 0008 section 4, a
  WebSocket does not count against it) holds one. Measured (M18): with 4 or 5 never-ending bodies open, an ordinary API `fetch` on
  the same page still completed; **with 6 it never did** (not ready after 300 animation frames). **E2E live pages therefore open at
  most 4 simultaneous live tiles** (two connections stay free for the API and for the page's own assets). Production serves LAN
  clients HTTP/2 over TLS (ADR 0008 section 2), where this limit does not apply; **the harness does not test that path**.
  Follow-up F3: an h2 (TLS) variant of the harness once #295 (the TLS listener) lands.
- **State and users.** State is the in-memory fakes, seeded per test through a builder (`World::new().with_user("viewer-1",
  Role::Viewer)...`). **The users and cameras are synthetic** (inventory ids such as `cam-a`, names such as `Synthetic camera A`).
  **The seeded user's password hash is a committed, synthetic, precomputed PHC string** at `Cost::CURRENT` (the Argon2id cost of
  ADR 0009; the constant in `crates/wardenlens-api/src/password.rs` is authoritative), held by the fake `SessionUsers`.
  **Premise corrected:** `hash_new_password` and `verify_stored` are **public** (re-exported by `wardenlens-api`'s `lib.rs` as `pub use crate::password::{PasswordError, hash_new_password, verify_stored}` and defined
  in `password.rs`), so the e2e crate *could* hash at run time; it does not, because a run-time hash costs about 0.2 s per
  login and a committed constant is reviewable. Only `PasswordCodec` and `Cost` are `pub(crate)`. **Where the strings live: two
  committed files under `crates/wardenlens-api/fixtures/`, `synthetic-user.phc` and `synthetic-user.password`** (the documented synthetic
  password, a credential for nothing), because they are defined by the api crate's hasher and belong with it; **the e2e crate reads
  them** with `include_str!("../../wardenlens-api/fixtures/...")` (a build-time read, no dependency edge beyond the existing one to
  `wardenlens-api`), and the api tests read them from their own crate, so there is one copy of each string. **Trimming: both are read
  and exactly one trailing line ending (`\n` or `\r\n`) is removed; nothing else is trimmed**, so a password with spaces keeps them, and a
  test asserts the stored password has no other leading or trailing whitespace. **Login still goes through the real verify** in
  `wardenlens-api`: the page posts the synthetic password to the real login route and the real codec checks it against the constant.
  **No change to the `wardenlens-api` public surface.**
  - **Generation command**, documented in `crates/wardenlens-api/fixtures/README.md` and run by a maintainer, not by the gate: an
    `#[ignore]`d unit test in `wardenlens-api` (`password/tests.rs`) that hashes the password file with `hash_new_password` and prints
    the PHC string: `cargo test -p wardenlens-api --locked -- --ignored --nocapture prints_synthetic_phc`.
  - **Two ordinary unit tests in `wardenlens-api`** (both run in the normal gate and in CI): (1) the PHC string's algorithm and `m`, `t`,
    `p` equal `Cost::CURRENT` (visible to an in-crate test; a `Cost::CURRENT` change therefore **must** regenerate the constant, and the
    failure message prints the generation command); (2) **`verify_stored` accepts the documented password against the PHC string and
    rejects a different one**, so a string that matches the parameters but not the password, or a stale password file, fails the gate and
    not a browser test. #285 adds all three.
- **Clock.** `Clock` is a fake fixed at **2026-01-15T12:00:00Z** and moves only when the test calls `world.advance(d)` (the page's clock follows only `Fixture::advance(d)`, below). The page's time is
  frozen by a script registered with `Page.addScriptToEvaluateOnNewDocument` (in **every** target, section 3 item 7) that holds the
  instant in one variable and exposes a setter. **What the freeze covers:** `Date`, `Date.now()`, `new Date()` with no argument,
  **`Intl.DateTimeFormat`** (`format` and `formatToParts` with **no or `undefined` argument**, which read the system clock), and
  **`Temporal.Now.*`**; **`performance.timeOrigin` is defined as exactly the frozen instant** (as a number of milliseconds, on the
  `performance` object); **`performance.timing.navigationStart`** (a getter on `PerformanceTiming.prototype`) **returns the frozen
  instant**; and **`File`** is **replaced** (not wrapped: `File.prototype.constructor` is the replacement too, so `file.constructor` does not hand out
  the original) so that a `File` made without a `lastModified`, or with `lastModified: undefined`, gets the frozen instant (`File().lastModified`
  otherwise reads the real clock, M29); `Date` is replaced the same way (`Date.prototype.constructor`, and neither replacement has the original
  in its prototype chain). **Not covered, stated:** a `File` that the browser makes itself (`FormData.append(name, blob, filename)`, a file the
  user picks), `document.timeline.currentTime`, `Event.timeStamp` and `crypto.subtle` timestamps. **On `Fixture::advance` the setter also sets `performance.timeOrigin` to the new instant**, so
  `timeOrigin` always equals the current instant and `timeOrigin + performance.now()` is the instant plus the real milliseconds elapsed
  **since the navigation** (`performance.now()` counts from the document's own time origin, not from the moment the setter ran, and the
  setter does not reset it): the sum drifts upwards for as long as the document lives, which is part of the stated timer limit below, so
  **a page does not compute a date from `timeOrigin + performance.now()`**; `navigationStart` and a new `File`'s `lastModified` follow the
  same variable. **`performance.timing` (#471 round 2):** every field is frozen as an **offset** (the instant plus the real field minus the real
  `navigationStart`, a field not set yet stays 0), so the fields stay consistent with each other and `navigationStart` is exactly the instant;
  `performance.toJSON()`, `performance.timing.toJSON()` and `JSON.stringify(performance)` say the same (the serialisers read native values and
  are replaced; the live `timing` object inside `performance.toJSON()` is serialised through its own `toJSON`, never changed). **`document.lastModified` is frozen too**: Chrome answers the
  current time, in the local zone, as `MM/DD/YYYY HH:MM:SS` when the response has no `Last-Modified`; the harness answers the page clock's
  instant at the moment of the read, in UTC, in that format (a response **with** a `Last-Modified` header is also answered with the instant: the harness's
  server sends none). Not frozen, stated: `PerformanceNavigationTiming` and the other `PerformanceEntry` times (they are relative to the time origin and
  do not carry a date). **`performance.now()` is deliberately not frozen**: it stays monotonic, because
  `requestAnimationFrame` loops, the stability check and every wait depend on time moving forward. **`document.lastModified`, `performance.timing` and
  `File().lastModified` were a UI rule in the first design** (M23, M29); they are frozen now (above) and the self-test below measures each. Measured (M23, adversary `r1_clock_leak.py` and `r1b_tz_utc.py`): with only the
  `Date` freeze of M6, `Intl.DateTimeFormat().format()` with no argument, `formatToParts()`, `Temporal.Now`, `performance.timeOrigin +
  performance.now()` and `document.lastModified` all showed the **real** date, 2026-12-03 on the day of the run, while `Date.now()`
  showed 2026-01-15 (M29: `performance.timing.navigationStart` and `new File([], 'x').lastModified` showed the real time too). **A harness self-test (`tests/determinism_clock.rs`, #471) reads every frozen source and asserts each equals the instant**
  (`Date.now`, `new Date()`, `Date()`, `Intl.DateTimeFormat().format()` and `.formatToParts()`, `Temporal.Now.instant()` and
  `.plainDateTimeISO()`, **`performance.timeOrigin === instant` exactly**, `performance.timing.navigationStart === instant`, and `new
  File([], 'x').lastModified === instant`) and that **`performance.now()` is at least 0 and rises within a bounded poll (100 timer turns) after each frame**,
  before and after a `Fixture::advance` (the same assertions at the new instant). **The page clock follows the test's advance (`Fixture::advance`, #471)**: the harness, in the same call, moves the world's clock and,
  **in every target it follows** (an allowed target is followed from its set-up until it detaches), registers a new clock script at the new
  instant with `Page.addScriptToEvaluateOnNewDocument { runImmediately: true }` (a second run of the script in a document only moves the
  instant, through a setter that is on `window` only under a `Symbol.for` key; `runImmediately` runs the script in every same-origin frame of the document, measured: an iframe made
  before the advance followed with the setter's own walk of the frames removed) **and then** calls
  `Page.removeScriptToEvaluateOnNewDocument { identifier }` for the old one (the identifier is kept per target). **The order is add, then remove,
  and not the reverse:** a navigation between the two calls then runs at least one of them, and when it runs both the newer is last; remove
  first would leave a window with no clock script at all. `World::advance` alone moves only the server's clock; a test that wants the page
  to follow calls `Fixture::advance`. Calls for one target never interleave, and the sync repeats until the instant it applied is the current
  one, so an advance that lands during a registration is not lost; a target that detached meanwhile is not an error. A frame in another
  process (an out-of-process iframe) is its own target and is followed through the same registry; **unmeasured**: no test makes one.
  **The clock script, the WebRTC wrapper (section 3 item 8), the violation reporter and the random shim (section 5 item 8) are four separate
  registrations**; only the clock script is ever removed, so a replacement can never drop the reporter. The server and the page therefore never disagree by more than the call.
  **Timers and `requestAnimationFrame` are real, not virtualised** (CDP virtual time is experimental and ADR 0010 M1 found it flaky), so
  **a timer that reads `Date` sees a frozen clock between two `advance` calls**: a countdown or a "5 minutes ago" label updates only when
  the test advances and then waits for the DOM result, and a polling loop is not driven by elapsed time. That is a **known limit**; a
  test never asserts "after N ms".
- **Time zone and locale.** Chrome's locale comes from its environment, which the allow-list empties of `LANG` and `LC_*`, and its time
  zone is `TZ=UTC` from the allow-list (section 2); the harness also calls `Emulation.setTimezoneOverride { timezoneId: "UTC" }` and `Emulation.setLocaleOverride { locale: "en-US" }` on **every allowed target**,
  among the layers of its set-up (#471; a unit test pins both commands, and the browser self-test reads `Intl...resolvedOptions().timeZone`,
  `.locale`, `navigator.language` and `getTimezoneOffset()`; because the environment already says `TZ=UTC` and no `LANG`, **no browser test can
  tell the overrides from the environment**, so the commands themselves are what is pinned).
  Measured (M10): with the overrides alone, `LANG=fi_FI.UTF-8` still left `navigator.language` at `fi-FI`; with the cleared
  environment and the overrides, a `TZ=Pacific/Auckland` or `TZ=America/New_York` and `LANG=fi_FI.UTF-8` parent produced the
  UTC and `en-US` rendering.
- **Injections stay outside the page CSP, and a CSP violation fails the test.** CDP-registered scripts, `Runtime.addBinding` and
  inspector style sheets are not subject to the page's `Content-Security-Policy` (M6: neither the script nor the sheet produced a
  `securitypolicyviolation` event, and the positive control, an inline `<script>` planted on a second page, produced exactly
  one: `script-src-elem`). The harness therefore **never** calls `Page.setBypassCSP`. **Reporting survives navigation**:
  `Runtime.enable` and `Runtime.addBinding { name: "__wlReport" }` once **per attached target** (section 3 item 7), and the init script (which runs at the start of
  every new document) adds `document.addEventListener('securitypolicyviolation', e => __wlReport(JSON.stringify({d:
  e.violatedDirective, u: e.blockedURI})), true)`; the Rust side collects `Runtime.bindingCalled` events for the whole test (M11:
  a violation on a page that was then navigated away from was still reported, and so was a `connect-src` violation). **Any
  event fails the test** at its end, with the directive and blocked URI; a violation can only be expected by a test that
  registers it (the planted test (e) of section 3). This replaces the round 1 design (`window.__violations`, read at the end),
  which lost every violation on a page that had been navigated away from.

- **A test ends through `Fixture::run` (#471, #469).** `fixture.run(async |f| { ... })` runs the body against the fixture and **always** runs the end of the
  test afterwards (the layers' check, then the async teardown: Chrome killed, its directory deleted, the permit released), also when the body
  panics; a panic is then re-raised with its original payload, **after** the teardown, and wins over a violation that the check also found (that
  one is printed). A plain `#[tokio::test]` that panics before `finish` leaves only `Drop` to clean up, which cannot await: the directory is
  left for the next run's cleanup and the permit is released late. Measured with a panicking body (`tests/teardown_runner.rs`): Chrome gone and
  the directory deleted when the panic arrives.

### 5. Determinism

The harness sets all of the following before each shot; M2 measures each.

1. **Viewport and device scale factor.** `Emulation.setDeviceMetricsOverride { width, height: 800, deviceScaleFactor: 1,
   mobile: false }` plus the `force-device-scale-factor=1` flag. Screenshots are the viewport (`width x 800`), full-page only
   when a test asks.
2. **Theme.** `Emulation.setEmulatedMedia` with `prefers-color-scheme: light|dark`. The UI follows the media query by
   default; an explicit toggle, if it is ever added, gets its own test and sets `data-theme` (not decided here).
3. **Fonts: a bundled font set through a private fontconfig file.** The harness copies nothing at run time; it writes a
   `fonts.conf` into the browser's directory (the per-test temp directory, deleted with it) that lists **only** `crates/wardenlens-e2e/fonts/`
   (**#471: four faces: Liberation Sans regular and bold and Liberation Mono regular and bold**, SIL OFL 1.1, 1.4 MB, `LICENSE` with the
   Liberation notice and the licence text and `README` with the upstream version, 2.1.5, the source and the sha256 of each file beside them;
   a unit test pins each sha256; **no Narrow, no italics, no Serif**: the owner approved committing these four on 2026-12-03, and the host package ships
   Narrow under GPL-2), aliases `sans-serif` and `serif` (Liberation Serif is not bundled) to Liberation Sans and `monospace` to Liberation Mono, and **appends `Liberation Sans` as the last family of every pattern** so an unknown family falls back
   to a bundled font, then starts Chrome with `FONTCONFIG_FILE=<that file>` and a `cachedir` inside the browser's `tmp/` (`tmp/fontconfig`). The file has no
   system directory and no `<include>`, and the path text is XML-escaped, so a path cannot add configuration. **#471 measured** (M41,
   `tests/determinism_fonts.rs`): `CSS.getPlatformFontsForNode` and the width of a text run, for families that the host has installed and the
   harness does not bundle (`DejaVu Sans`, `Noto Sans`, `Nimbus Sans`, `Liberation Serif`, `Liberation Sans Narrow`, `Arial`, `Helvetica`,
   `system-ui`, `DejaVu Sans Mono`, `Courier New`, a name nobody has): Liberation Sans for all of them and for `sans-serif` and `serif`,
   Liberation Mono for `monospace`, the bold files for bold. Measured
   with `CSS.getPlatformFontsForNode`: with it, a page asking for `Noto Sans` got `Liberation Sans` and `monospace` got
   `Liberation Mono`; without it Chrome used the system `Noto Sans` and `DejaVu Sans Mono` (M3). Without the append, an
   unknown family fell to `Liberation Mono`, still host-independent but surprising; the append fixes it (measured, M3).
   A different system fontconfig also changed the pixels of the same family (M3), which is why the private file, not just
   the same font files, is part of the decision. Not measured: another distribution's fontconfig version.
   (Why not `@font-face` from the test server: the UI's CSS is the product's, and a test must render what ships; the
   harness changes the host's font resolution, not the page.)
4. **Animations frozen, in three layers, and a stability check behind them.** (a) `prefers-reduced-motion: reduce` is emulated, and
   **the UI's stylesheet must contain** `@media (prefers-reduced-motion: reduce) { *, *::before, *::after { animation: none !important;
   transition: none !important; } }` (a requirement on #283/#285, also correct for users); (b) after every navigation the harness
   creates an **inspector style sheet** (`CSS.createStyleSheet` + `CSS.setStyleSheetText`) with the same rule plus `caret-color:
   transparent` (a blinking caret is a timer), once the document has a root element, which a new one lacks for a moment (#991);
   (c) **immediately before every screenshot** (and once after the readiness wait) the
   harness freezes the **Web Animations**: `Animation.enable` and `Animation.setPlaybackRate { playbackRate: 0 }` once, then for every
   animation in `document.getAnimations()`: **`finish()` when its end time is finite, `pause()` and `currentTime = 0` when it is
   infinite** (`finish()` throws on an infinite animation; M12, M17). Measured (M12, M17): with (a) and (b) only, `element.animate()`
   animations still moved and three consecutive shots all differed; `setPlaybackRate 0` **alone** also left them differing; with (c)
   three shots were identical, with every `playState` `finished` or `paused`. **A harness test asserts, at every shot, that every
   animation is `finished` or `paused`, and that the page holds no SMIL element**: the walk covers the light DOM **and every open
   shadow root** and tests `localName` case-insensitively in the SVG namespace against `animate`, `animatetransform`, `animatemotion`,
   `set` and **`discard`** (M17: a naive selector missed camel-case names), and every `<svg>` root answers `animationsPaused()` after
   `pauseAnimations()`.
   **UI rules, binding on #283 onwards, #297 first:** (i) **no SMIL** in UI pages, in `<svg>` or in any SVG resource; (ii) **no
   animation-frame-driven canvas**; (iii) **no animated raster images** (animated GIF, APNG, animated WebP) **and no animated SVG
   resources** (an SVG used as `<img>`, a CSS `background`, a `mask` or a `use` target whose own CSS or SMIL animates): their
   animation lives in the image decoder or the resource document, outside `document.getAnimations()`, and the freeze cannot reach it
   (M17: a three-frame GIF and an SVG with its own CSS animation each gave four different shots in four, with the recipe applied
   in full); a **spinner is a CSS animation on a DOM element only**; (iv) **no closed shadow roots** (the SMIL walk cannot see
   into them); (v) **no read of a time source the freeze does not cover** (`document.lastModified` is covered since #471) (section 4, "Clock"). A UI that needs such a thing renders it behind a test-controlled switch and that page is not screenshotted while it
   runs.
   **The generic net: a stability check.** After the freeze the harness takes shot A, waits **12 animation frames** (counted, not timed,
   M17), takes shot B, and requires **A and B byte-identical**; otherwise the test fails with `page not static: two shots 12 frames
   apart differ (<n> bytes)` and writes both to `<target>/e2e/`. Shot B is the one compared with the baseline. It costs one extra
   screenshot (0.07 to 0.13 s, M2) and catches whatever (i) to (iv) did not name. Measured (M17): the static page gave four identical
   shots, every animated-resource page four different ones.
   A test that needs a hover or focus ring screenshots it after the `data-wl-ready` condition of item 6.
5. **GPU.** `disable-gpu` is passed. On this host omitting it gave the same bytes (M2); it is kept for hosts with a GPU and a
   different driver stack. Not measured on any other host.
6. **Waits: DOM conditions, never sleeps.** The harness has one primitive, `wait_for(js_condition)`: it evaluates, with
   `awaitPromise`, a promise that resolves when the condition is true, **checked now, on every `MutationObserver` callback and
   on every animation frame** (a `requestAnimationFrame` loop, not a timer: it is not a sleep, and it ends when the condition
   holds). The animation-frame re-check is needed because state set in a microtask after the last DOM change raises no
   mutation: the adversary's first-set mutation-only wait probe (`adv277/p4_wait.py`) hung to its guard although the condition had been true for 5 s (M13; with the
   animation-frame re-check the same page resolved). **The wait guard is 20 s** (a hang guard, TEST-5 (a)) and the per-test
   timeout 60 s and the start of Chrome (#898), so a wait that never resolves fails with its own message before the test timeout; the message lists the
   requests still in flight. The shell exposes readiness as **`data-wl-ready="<route>"` on `<html>`**, set after the route's
   first data load has rendered (#285 adds it to the UI, a plain attribute, which the CSP allows: only the `style` attribute is
   blocked, ADR 0010 M1).
   **The in-flight count is a set keyed by `requestId`, kept on the Rust side.** `Network.requestWillBeSent` **inserts** the id (a
   redirect repeats the event with the **same** id and a `redirectResponse`, so a counter would count it twice; M18 saw `/r` ->
   `/final` produce two events for one id), `Network.loadingFinished` and `Network.loadingFailed` **remove** it. **Long-lived requests
   are excluded**, because they never finish: by URL **path** (query ignored), `/api/v1/cameras/<id>/live` (the HTTP stream) and
   `/api/v1/cameras/<id>/live/ws`, `/api/v1/events/ws` and `/api/v1/ws` (ADR 0007 and ADR 0008 section 6), and by resource `type`
   `EventSource`, `WebSocket` and `Media`. The list is one constant in the harness; a new streaming route adds itself to it in the same
   change (M18: an EventSource and a streaming `fetch` both stayed in the set forever, and the round 2 counter broke on both).
   **One combined wait before every screenshot, and a re-wait that cannot race.** For every change of width or theme the harness does,
   **in this order**: (1) **remove `data-wl-ready`** from `<html>` (`Runtime.evaluate`) and **wait for that command's reply**; (2) only then
   send `Emulation.setDeviceMetricsOverride` and `Emulation.setEmulatedMedia`; (3) run the loop below. **The order matters (M26,
   `277r4adv/rewait_order_lag.py`):** with the removal sent *after* the Emulation calls, the UI's `resize` handler can run first and
   set the attribute again, and the removal then wipes the UI's signal; over 20 width changes the attribute was **never re-set in 1** (the
   wait would have hung to its guard) and re-set in 19. Removing first, and waiting for the reply, means any later `data-wl-ready` was set
   by the UI after the layout change. **The UI must set it again** once the new layout has rendered: the shell listens for `resize` and for
   changes of `prefers-color-scheme`, finishes its re-render and its fetches, and sets `data-wl-ready="<route>"` only **when no further
   work is scheduled for a later frame** (a UI rule, binding on #283 onwards). **The loop** runs one iteration at a time, an iteration being
   **one animation frame wait plus one protocol round trip** (so that queued `Network` events are delivered): in each it requires **all
   three** of (a) the readiness attribute present, (b) the Rust-side in-flight set empty, and (c) `document.fonts.status === 'loaded'`; any
   iteration in which one fails resets the count; **the loop ends after `K = 3` consecutive iterations in which all three hold** (and
   `await document.fonts.ready` is then evaluated once, separately, as its own awaited promise). **K = 3 is a margin, not part of the UI
   rule** (the UI rule is "set the attribute only when nothing is scheduled"; K covers the UI that breaks it by a frame or two). Why K = 3
   (M24, `277r4/k_rewait.py`, built on the adversary's `r3_rewait.py`, which showed that the round 3 sequence passed at once and the page
   then changed under the stability check): the probe's page re-renders in two steps, one frame-deferred fetch after the layout change and a
   second fetch a chosen number of **page frames** after the readiness attribute is set again; K counts **loop iterations**, each of which
   spans at least one frame. With a gap of 1 frame, **K = 1 ended the loop after 1 iteration with the intermediate text** (`rail`), K = 2, 3
   and 4 held until the final text; with a gap of 3 frames, **K = 1 and K = 2 both ended early** (text still `rail`), **K = 3 and 4 were
   correct**. K = 3 is the smallest value that was correct in both runs (one run per cell, so it is an estimate, not a proof); a UI whose
   ready attribute precedes deferred work by more than a few frames breaks the UI rule, and what remains is caught by the stability check
   that follows. **After the loop**
   the harness freezes the animations, takes shot A, waits 12 animation frames, takes shot B (item 4). Focus and keyboard tests also wait
   on the accessibility tree, not on time. **The matrix runs this whole sequence for each of its ten shots** (section 7), never one wait
   for ten shots.
7. **Video in screenshots.**
   - **The playback page** (a recorded clip, not a live tile): a `<video>` is **paused and seeked to a fixed time, and the harness
     waits for `seeked` plus `requestVideoFrameCallback`** before the shot: the callback is registered **before** the seek (a callback
     registered after the frame was presented never fires, M13) and the `seeked` listener likewise; if the video is already paused at
     the fixed time nothing is awaited. The fixed time for the section 8 fixture is **0.5 s (frame 5 of the 10 fps pattern)**.
     Measured (M14): a playing video gave three different shots (`currentTime` 0.11, 0.21, 0.30); with the pause, seek, `seeked` and
     callback, three identical shots at `currentTime` 0.5. **M14 used a `data:` URL on a page with no CSP, not the production path**
     (a `fetch` into MediaSource and a `blob:` URL under the CSP of ADR 0010 section 5, ADR 0008 section 4): **the MSE path is
     unmeasured, and #285 must measure it** before relying on the 0.5 s rule there.
   - **Live tiles are masked, not seeked, and the mask covers the whole tile box.** A live tile's container (the box that holds the
     `<video>`, its overlays, its label and its status badge) carries the attribute `data-wl-live`, **has a fixed size set by the UI's
     own CSS** (never the `<video>` default of 300x150, and never a size taken from the stream), and the inspector style sheet of
     item 4 adds `[data-wl-live] * { visibility: hidden !important; }` (the descendant selector, because a child that sets `visibility: visible` itself would otherwise show through a hidden parent) and `[data-wl-live] { background: #000 !important; }`, so the screenshot shows the container's own fixed-size box on a solid black background for
     that box, a placeholder, and nothing inside it (overlays, badges, a changing resolution) can vary. (M20 masked the `<video>`
     itself inside a fixed tile; masking the container is the same mechanism, not separately measured.) Measured (M20): with the masking sheet and a video playing, three shots were identical and the frames kept
     arriving. **Live playback is verified separately** by a frame-arrival assertion: `requestVideoFrameCallback` (or
     `getVideoPlaybackQuality().totalVideoFrames`) must advance by at least N frames within the 20 s wait guard; the test fails if it
     does not. A live page screenshotted at the widths of section 7 shows at most 4 tiles (section 4, HTTP/1.1 limit).
   *Amended by #473 r2 and r3 (#637):* the rules are `[data-wl-live] * { visibility: hidden !important; }` and `[data-wl-live] { background: #000 !important; }` (r2 hid the container itself, which let a regression in the tile's geometry go unseen: the box did not paint; now the box paints solid and only its contents are hidden). *Amended by #637:* the UI now sets it: the tile's `.tile-media` (the live `<video>` and the recap `<video>`) and the full-screen view's `.live-full-media` while it plays live (a recorded clip, `?t=`, is the playback page and stays unmasked; the picture only; the controls, the name and the close button stay outside, so a shot still shows them). Both are fixed by the UI's own CSS (a flex share of a fixed tile or of the window), never by the stream. The rule keeps the form above: the container paints its box black and hides what is inside it; hiding the container too (`[data-wl-live], [data-wl-live] *`) is the form r2 dropped, because a box that does not paint hides a geometry regression. M46 measures it.
   - Masking is not used on the playback page, and seeking is not used on live tiles.

8. **Random: a seeded shim (#471), not a UI rule.** `Math.random`, `crypto.getRandomValues` and `crypto.randomUUID` are replaced, in every
   allowed target, by one **seeded generator per document** (xoshiro128**, seeded through splitmix32 from the constant `0x5741524E`), registered
   as a script of its own that is never removed. The same values come out on every run and in every browser (`tests/determinism_random.rs`, the
   sequence is pinned: a screenshot of a page that shows a random value depends on it). **Why a shim and not the alternative, a UI rule with a
   source scan over `crates/wardenlens-ui`:** the UI is Rust compiled to wasm, so a scan of its source cannot see a dependency's call to
   a random source (a wasm `getrandom` backend reaches `crypto.getRandomValues`), and a rule that a scan cannot enforce is a rule that breaks silently;
   the shim needs no cooperation from the page, and it is hygienic in the way the reporter and the wrapper are (everything captured at document
   start, null-prototyped descriptors, no method called by name on a page-reachable object: a page that poisons `Object.prototype`, `Reflect`,
   `Function.prototype`, `Math.imul` and the typed-array getters draws the same values, measured). **The natives run first**: `getRandomValues`
   and `randomUUID` call the original and discard its result, so the receiver check, the argument checks and the quota error (`TypeMismatchError`
   for floats and a `DataView`, `QuotaExceededError` above 65 536 bytes, `TypeError` for a wrong receiver) are Chrome's own, and the generator
   then fills exactly the bytes of the view. **Limits, stated:** a **new document starts again from the seed**, so two documents of one test (a
   navigation, a same-origin iframe) draw the same values, and an id drawn in each can repeat; `crypto.subtle` (key generation) is not touched;
   workers are refused targets and get nothing; a page that wants real entropy can get it from a server. The values are not secret and the
   shim is for determinism only.

**As built in #494 (items 4 and 6; `crates/wardenlens-e2e/src/{inflight,waits,freeze}.rs`, `tests/determinism_{waits,animations}.rs`):**

- **Reduced motion** is emulated in every allowed target's set-up (`Emulation.setEmulatedMedia`), so the first document already has it,
  and is sent again with the colour scheme at every change of view (the call replaces the whole feature list). The shell's stylesheet
  carries the rule of item 4 (a), pinned by `crates/wardenlens-ui/tests/motion_and_ready.rs`.
- **The inspector sheet** holds the animation and transition rule **unconditionally** (not inside the `@media`), so it holds whatever the
  emulation state is, and `caret-color: transparent`. It carries `:root { --wl-e2e-sheet: 1 }`, which is how the harness knows the sheet is in
  **this** document (a navigation makes a new one): `Fixture::open` installs it, and every freeze installs it if it is missing, so it is
  never installed twice. `Animation.enable` and `Animation.setPlaybackRate 0` are sent at every freeze (idempotent), not once. The live-tile mask of
  item 7 is not in the sheet yet; it comes with the video work (#473).
- **The freeze and its read-only check run before every shot, B included** (the problems are listed, `Error::PageNotFrozen`): every animation
  `finished` or `paused`, no SMIL element, every outermost `<svg>` paused, in **every scope**: the document, every open shadow root and every same-origin
  iframe document, recursively (`document.getAnimations()` does not reach a shadow tree or another document; a closed root cannot be seen, UI rule (iv);
  **an iframe or frame whose document cannot be read** (sandboxed `srcdoc`, cross-origin, not loaded) **fails the freeze**, naming it, because its animations
  cannot be reached from here: the UI must not use sandboxed or cross-origin iframes in a screenshotted page). The walk is bounded (200 000 elements, 500 scopes, 16 levels): over a bound is a reported failure, never a pass.
- **The stability check** (freeze, shot A, 12 frames, freeze, shot B) compares the two PNGs as decoded bytes (an in-crate base64 decoder, no new dependency) and writes
  `<target>/e2e/<browser directory name>-a.png` and `-b.png` through `O_NOFOLLOW` on a failure. `Error::PageNotStatic` carries the count of differing bytes.
- **The in-flight set** is keyed by `(session, requestId)`, bounded at 10 000 with a **sticky per-session overflow** (a session that overflowed keeps the set non-empty until it detaches); a target that detaches, and every request of a refused target, leave it out. A repeat of an id
  with an excluded URL (a redirect to a stream) removes it. **Measured (#494): a `fetch` whose response body the page never reads stays in the set**
  (`Network.loadingFinished` does not arrive; six requests, six runs), so the wait fails and names the URL. The UI's client reads every body.
  **Amended (#908): a document that is replaced takes its requests with it.** Chrome sends neither `loadingFinished` nor `loadingFailed` for a request that
  was still open when its document went away, although the server had answered it; so on `Page.frameNavigated` the set drops what the frame had open (for the
  top frame: what the whole session had open), except the requests of the new document (`loaderId`) and one for a document that the frame is to show next.
  **Amended (#931): "is to show next" means a document that was not shown yet and was asked for after the one that is shown now.** A load that another one
  overtook gets no end from Chrome once its page was shown (measured), so it goes at the next `Page.frameNavigated`. It does not go when the later request is sent:
  a load that ends as a download or with 204 shows nothing, and the older page goes on loading (measured), so the page would look settled too early.
  A `keepalive` request or a beacon of the replaced document is dropped too although it goes on, so no wait sees it end; the UI sends neither.
- **The re-wait** is `Session::set_view(width, theme)`. The view applied last is kept per browser; when it is unknown (before the first call, or after a failed change) the page's own `innerWidth`, `innerHeight` and `prefers-color-scheme` are read first, and a page already at the view skips only the removal and the wait for the attribute (the Emulation calls are still sent: the probe cannot see the scale factor or reduced motion): a step that changes neither width nor theme sends no
  removal and no Emulation call and goes straight to the loop (#469); a change that failed half way is forgotten, so it is redone, never skipped.
  `wait_for` has a page-side deadline equal to the guard (so a failed wait leaves no frame loop running) and the harness cuts the answer off
  5 s later. The UI side is `crates/wardenlens-ui/src/ready.rs` (the pure decision, tested natively) and the settling after a `resize` or a
  `prefers-color-scheme` change: two animation frames without a further change (`SETTLE_FRAMES`).

### 6. Baselines, tolerance, blessing

- **Location.** `crates/wardenlens-e2e/baselines/<page>.<width>.<theme>.png`, for example `shell.360.light.png`, plus **one sidecar per baseline,
  `baselines/<page>.<width>.<theme>.chrome`**, a one-line text file holding the full version string of the Chrome that produced that PNG.
  Baselines are committed PNGs as Chrome produced them (no re-encoding, so the byte fast path works). There is **no set-wide version
  file**: a set-wide file would need a hook that runs after all tests to know when a bless was complete (a partial bless would leave
  it wrong); a sidecar is written in the same step as the PNG it describes (below). **The version rule is one rule, used here and in
  section 2: the sidecar holds the full version string, and the harness compares full strings for equality**; a difference never changes
  the verdict, only the failure message. **A missing sidecar is a failure** with its own message (`baseline <name>.png has no
  <name>.chrome; run the blessing command`), not a silent pass. **Unused files fail:** a harness unit test lists `baselines/` and fails on a
  `.png` that no test names and on a `.chrome` without its `.png` (and the reverse), so a renamed test cannot leave stale baselines or
  stale sidecars behind.
- **Comparison.** Same dimensions, else fail. If the bytes are equal: pass. Otherwise both are decoded to RGBA8 and a pixel
  **matches when every channel (R, G, B, A) differs by at most `CHANNEL_TOLERANCE = 2` (of 255)**; the test **fails if any
  pixel does not match** (`MAX_BAD_PIXELS = 0`). Both constants live in one module with a table test (delta 2 passes, delta 3
  fails, one bad pixel fails, a size difference fails, a blank image against a real one fails). The measured spread on this
  host is **0**: ten shots were byte-identical in two runs and under four concurrent runs (M2). The tolerance only absorbs a
  Chrome patch release; it is deliberately not a percentage, because a percentage would let a small real regression
  (a missing icon) pass.
- **Failure output.** On mismatch the harness writes `<target>/e2e/<name>.actual.png` and `<name>.diff.png` (`<target>` as in section 1) (mismatched pixels in
  red over a dimmed actual) and the message gives the count, the bounding box and the blessing command. A Chrome
  version string different from **that baseline's sidecar** does not change the verdict; it adds `baseline was blessed with Chrome
  158.0.8127.36, this is 159.0.1.2: re-bless if the diff is only anti-aliasing` to the failure.
- **Blessing.** `WARDENLENS_BLESS=1` (**exactly `1`**, the convention of the OpenAPI snapshot test, ADR 0004 section 3) rewrites
  a baseline **only when its comparison failed or it does not exist** (so Chrome noise inside the tolerance never churns a
  commit), writes atomically (temp file, rename), and prints each file it wrote. A bless writes the **PNG first and its sidecar last**, each by temp file and rename: a crash between the two
  leaves a new PNG with the **old** sidecar, which the next compare treats as a version-string difference (message only); the bless
  rule above leaves a baseline inside the tolerance alone, so that sidecar is corrected when the baseline is next re-blessed
  (or deleted so that a bless writes it); the reverse order would leave a new sidecar describing an old PNG. **A bless also deletes a sidecar whose PNG no longer
  exists** (an orphan). Partial blessing needs nothing special: each baseline is described by its own sidecar, so a set may mix Chrome
  builds and says so file by file. Without it a
  missing baseline fails and names the command; **the harness never writes a baseline otherwise.** Blessing is refused when
  `CI` is set to a non-empty value or `GITHUB_ACTIONS` is set at all (even to the empty string).

### 7. The matrix

Widths **360, 768, 1280, 1920, 2560** at height 800, device scale factor 1, **light and dark** (ten shots per page). A
`Shot::matrix(page, setup)` helper runs the ten in one browser in order, so one launch (0.2 to 0.3 s warm, up to 0.9 s cold, M1 and M15) is shared. Measured on the
synthetic page (M2): 10 shots in 0.98 s, 143 253 bytes of PNG for the five light shots and 145 095 for the dark ones, between
20 and 37 KB per shot. Pages beyond the shell and the login page add baselines only through their own tickets; the 360 px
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
  -video_track_timescale 90000 -movie_timescale 90000 \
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
is split into access units and fed as core frames); the fMP4 file serves playback and clip tests. *Amended by #309:* the fMP4 is written with a track and a movie timescale of 90 000 (the two flags above), the recorder's own, because the clip planner refuses any other (`ClipError::BadTimescale`); only the timescale fields and the `tfdt` and duration values differ from the first file, the pictures and the size (27 002 bytes) are the same, and the SHA-256 pinned in `live_tests.rs` is the new file's. The pin is the **committed
file's** hash, not a claim that regenerating gives the same bytes: the encoder is the host's `libx264` (core 165 in the
measured run), and another x264 build may differ. Regeneration is a manual, documented act, and a changed file is re-pinned in
the same commit. ffmpeg is a **tool for maintainers, not a gate dependency**: the gate only reads the committed files.

*Amended by #473:* `crates/wardenlens-e2e/fixtures/generate.sh <directory>` holds exactly the two commands above (a test with a fake ffmpeg pins
every flag) and writes into a directory other than the fixtures directory, printing each file's SHA-256 beside the committed one; it never
replaces a committed file. Run with ffmpeg 8.0.1 (Ubuntu 8.0.1-3ubuntu2) into `target/`, the MP4 was **byte-identical** to the committed file
(`026e0286...407f`) and the Annex B stream was 25 949 bytes as recorded in M8. **The `.h264` is not committed:** nothing reads it, because the
fake live source cuts the MP4 into fragments (`src/live.rs`), so the sentence above that makes it the source of truth for the fake live source
is superseded; `fixtures/README` says so. *Amended by #638:* the output directory must also be **empty** (new, or emptied by hand; a dotfile counts), so a hard link or a plain copy of the script, or a copy of the fixtures directory, is refused (exit 2) even though the comparison with the script's own directory (`-ef`) cannot see it; the rule was chosen over "refuse a directory holding a file with the pinned SHA" because a copy of the script carries no pin to compare with and an emptiness check needs no list of names.

### 9. How `scripts/gate` runs it, and the Chrome-missing policy

`scripts/gate-ui` already builds the bundle (ADR 0010 section 2, #284). **#285 adds one step after `scripts/ui-build`:**

```
export WARDENLENS_UI_DIST="$PWD/target/ui/dist"
cargo test -p wardenlens-e2e --locked --tests -- --ignored 2>&1     # then the guard below on its summary
```

**Zero-tests guard.** `cargo test` exits 0 when a filter matches nothing (`running 0 tests`), and a test binary that dies (an abort, a
stack overflow, an out-of-memory kill) prints **no summary at all**, so neither the exit code nor a sum of summaries is enough alone.
`gate-ui` runs `cargo test -p wardenlens-e2e --locked --tests -- --ignored` under `set -o pipefail`, **captures stdout and stderr together
(`2>&1`, because `error: test failed` and the abort text go to stderr)**, and **fails unless all of these hold**:

1. `cargo test` exited with status **0** (a SIGABRT shows as `process didn't exit successfully ... (signal: 6, SIGABRT)`, no summary, non-zero);
2. **every `running N tests` line (the singular `running 1 test` as well: the pattern is `^running [0-9]+ tests?$`) is followed by exactly one `test result:` line** before the next `running` line (equal counts, in
   order), so a binary that vanished mid-run leaves an unmatched `running` line;
3. no `test result:` line says anything but `ok.` and `0 failed`;
4. the **sum of the `passed` counts equals** (not merely reaches) the number in the committed file
   `crates/wardenlens-e2e/expected-tests.txt` (one line, a decimal integer), the number of `#[ignore]`d browser tests. The file changes
   in the same commit that adds or removes a test; an equal-or-greater rule would let a deleted test hide behind an added one, and a
   test that is silently skipped or deleted fails the gate instead of passing it.

Any failure exits 1 and prints which rule failed with the numbers. **The tooling test for `gate-ui` (#285, in `scripts/tests/`) uses canned
libtest output, including the adversary's second-set capture** (`adv277r2/guard/out.txt`: a crate whose `b_live` binary calls `std::process::abort()`): the
captured text is `running 0 tests`, a `test result: ok. 0 passed` line, `running 3 tests`, `test result: ok. 3 passed`, `running 2
tests`, then `error: test failed, to rerun pass '--test b_live'` and `process didn't exit successfully: ... (signal: 6, SIGABRT: process
abort signal)` with no summary for the last binary; the test expects exit 1 (rules 1 and 2), and also feeds 0 passed, N-1 passed, N+1
passed, one failed and a missing count file.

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
  there); follow-up F1 makes `gate-ui` export `WARDENLENS_REQUIRE_BROWSER=1` so it no longer skips inside the gate (**the export is in place; the script it targets does not exist yet**, so nothing reads the variable today).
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
a version that the baselines' sidecars accept or the owner accepts; whether a hosted runner image has Chrome was not checked.
Until then the local gate is the only runner of the browser tests; the PR's verification statuses (`verify/*`) are the second
line.

*Amended by #473 (what was built):* the guard is `scripts/libtest-guard <cargo-status> <count-file> [capture]` (a separate script, tested on canned
captures in `scripts/tests/libtest-guard.test.sh`: the abort capture, 0 passed, N-1, N+1, one failed, a missing, empty, two-line or malformed count file,
the singular `running 1 test`, unmatched, doubled and stray lines, a hostile line), and `gate-ui` step 5 pipes the merged output through `tee` into a
temporary capture and calls it; `gate-ui.test.sh` checks the exact command, that the step exports `WARDENLENS_UI_DIST` and
`WARDENLENS_REQUIRE_BROWSER=1` itself (the export of F1 is in place; ADR 0008's browser script does not exist yet, so nothing reads it), and that every guard failure fails the step with exit 1. Every rule failure prints
`gate-ui: e2e guard rule N: ...` with the numbers; all broken rules are listed. The count file must be one line holding a **positive** decimal integer of at most 6 digits, the exit status at most 3 digits (else exit 2) and each `passed` number at most 6 digits (a longer one is not `ok.`), so no bash arithmetic wraps at 2^64. `gate-ui` **refuses** (exit 1, a `gate-ui:` line naming the variable, before any build) a caller environment that sets `WARDENLENS_BLESS` or `WARDENLENS_WRITE_PNG_FIXTURE`, set at all: either would let the screenshot checks pass without comparing. The shell refusal sees only the environment of `gate-ui`; cargo's own configuration (an `[env]` table in the repository's `.cargo/config.toml`, in a parent directory's (every agent worktree under `.claude/worktrees/` sits inside the main checkout), in `~/.cargo/config.toml` or `$CARGO_HOME`, or `cargo --config env.X=...`) puts variables into the test process behind it, so **two further independent layers** close that channel: (a) `gate-ui` exports `WARDENLENS_E2E_GATE=1` around the run, and `bless_requested` and the PNG fixture writer of the crate **refuse whenever that variable is present, with any value** (`BaselineError::BlessInGate`, `FixtureWriteInGate`, the message names the variable): `[env]` cannot unset an inherited variable and a non-`force` entry cannot override one, so presence is the robust test; (b) `gate-ui` hashes every file under `crates/wardenlens-e2e` (baselines, `tests/fixtures`, `fixtures`, fonts, sources; with type, size and link target) before and after the run and **fails the step with a `gate-ui:` line if anything changed**, even when the guard said ok. The other variables the crate reads cannot weaken the run (`CI` and `GITHUB_ACTIONS` only make a bless refuse; `WARDENLENS_CHROME` picks a Chrome and an unusable one fails; `WARDENLENS_UI_DIST` is set by the step and **pinned (#638)**: the step passes it to cargo as `--config env.WARDENLENS_UI_DIST.value="$PWD/target/ui/dist"` (cargo does not accept an inline table there, hence the dotted key), which outranks a config file's table-valued `[env]` entry, forced or not, so the value cargo sets is the exported one. Two limits, both failing closed: cargo reads a `--config` argument as the path of a config file when that path exists relative to the working directory, so `gate-ui` refuses (a `gate-ui:` line, before cargo runs) when a file, directory or link exists at exactly that argument path; and a **plain-string** `[env] WARDENLENS_UI_DIST = "x"` entry in any config file does not merge with the table-valued pin, so cargo itself fails with "expected string, but found table" (the step fails, and a `gate-ui:` line after the run names the cause). `paths::ui_dist` itself refuses, with `Error::UiDistInGate` naming `WARDENLENS_E2E_GATE`, any path other than `<workspace root>/target/ui/dist` whenever the marker is present (a `..` is resolved by text only where the component it pops is not a symlink, because the kernel resolves it after following the link, and every component a `..` pops is checked, however many `..` there are; otherwise, and for any other spelling, both paths must resolve to the same directory, so a symlinked checkout path still passes), and when it accepts, it returns the expected path itself, never the caller's spelling; `CARGO_TARGET_DIR` is read for the diff images only (`<target>/e2e`) and cannot change what is compared; `PATH` and `TMPDIR` are read but harmless). **Outside the guard's threat model** (each needs deliberate tampering with the host, not a stray variable or config key): a forced cargo `[env]` entry (`force = true`) for `WARDENLENS_CHROME` (it picks a Chrome; an unusable one fails the run, and one that is a fake browser is the "fake browser" case below), a configured cargo runner (`CARGO_TARGET_<triple>_RUNNER`, `runner =`), `RUSTC_WRAPPER`, `BASH_ENV`, an exported `BASH_FUNC_cargo%%`, a fake `cargo` earlier on `PATH`, or a `WARDENLENS_CHROME` that points at a fake browser can all fake a passing run.
**Known-failing tests are behind a Cargo feature, not run and not counted.** Three `#[ignore]`d tests fail today because of an open product bug
(#529 the PNG decoder's per-block table rebuild, #571 a duplicate history entry, #586 a very large default font). They carry
`#[cfg(feature = "known-failing")]`, so `gate-ui` (no features) neither runs nor counts them, and the workspace clippy (`--all-features`) still compiles
them; the fix deletes the `cfg` line. `crates/wardenlens-e2e/tests/known_failing_473.rs` scans `src` and `tests` with a **small whole-file lexer and an attribute reader over its tokens**, not a reading of lines (#638: every line-based reading, rounds 1 to 3, failed open on some shape of comment, string or attribute). The lexer walks the file once and tells apart line comments (`//`, `///`, `//!`), block comments (nested, `/** */` and `/*! */` included), strings (`"..."` with escapes, `b"..."`, `c"..."`, raw `r"..."`, `r#"..."#` with any number of hashes, `br#"..."#`, `cr#"..."#`), char and byte literals (`'x'`, `'\''`, `'\u{..}'`, `b'x'`) apart from lifetimes and labels (`'a`, `'static`), raw identifiers, and code. Text inside a comment, string or char is inert: it opens no comment and holds no attribute or bracket. **Fail closed:** whatever the lexer cannot classify with certainty (an unterminated string, raw string, char or comment, a raw-string delimiter that does not match, a quote that is neither a char nor a lifetime, a character outside Rust source) makes the whole file one violation, reported at the line where the construct starts; so does an attribute whose `[` never closes. Attributes (`#[...]`, `#![...]`) are found by bracket matching over code tokens only, so an attribute may span lines. **Any** occurrence of the text `known-failing` anywhere in the file (a comment, a string, a macro) is a violation unless it lies inside the gate: the attribute whose source text is exactly `#[cfg(feature = "known-failing")]` (one line, that spacing; an inner `#![cfg]`, `all(...)`, `cfg_attr`, a multi-line or differently spaced cfg all fail). **Escaped spellings, file-wide (#638 round 5).** Every string token of the file (plain, byte, C or raw, in an attribute, as an argument of `cfg!` or `cfg_select!`, or anywhere else) is decoded the way rustc reads it (`\x..`, `\u{..}` with underscores, `\n` and the other one-letter escapes, and the string continuation: a backslash before a newline skips the whitespace after it; a raw string is taken as written). A token whose decoded value holds `known-failing`, or whose text does, is a violation unless it is the plain literal `"known-failing"` inside an accepted gate (the exact gate text admits no escape). A bare `cfg_select!` or `cfg!` that names the feature is a violation even unescaped, by the any-occurrence rule above. The older, stricter rule is kept on top: any `\` in a string inside a `cfg` or `cfg_attr` attribute is a violation. The gate must be attached, by tokens, to the first item after its contiguous attribute run (outer attributes with only whitespace and comments between them; an inner attribute ends the run), with visibility and `async`/`unsafe`/`const`/`extern` qualifiers skipped: a `use` passes; a `fn` passes when the run holds nothing but the gate and plain `ignore` attributes (a helper; plain means exactly the tokens `# [ ignore ]` or `# [ ignore = <string> ]`, so `#[ignore::test]` and `#[ignore(x)]` are test-like: a module or `use ... as ignore` can make the first a real test macro), or, when it holds **any** other attribute (a test: the scanner cannot know what an attribute macro adds, so `#[test]`, `#[tokio::test]`, `#[rstest]`, `#[allow]` and the rest all count), when the run also holds a single-line `#[ignore = "... #NNN ..."]` (a plain or raw string; a byte string, an escape-built `#` and `cfg_attr` do not count); a `mod`, an `impl`, any other item, a statement or the end of the file is always a violation. No test was deleted or silenced by name. **Lexer fidelity (#638 round 4).** A first line that starts `#!` is a shebang, a comment, unless the next token that is no whitespace and no plain comment is `[` (rustc_lexer's `strip_shebang`: a doc comment is a token, so `#! /** d */ [x]` is a shebang; `#![x]`, also with a plain comment between, is an inner attribute). Whitespace is exactly Unicode Pattern_White_Space (U+0009-000D, U+0020, U+0085, U+200E, U+200F, U+2028, U+2029); any other non-ASCII character outside an identifier, string or comment fails closed. `'\u{...}'` takes up to 6 hex digits and any number of underscores that do not lead (a longer or empty one fails closed). **Not covered, stated:** macros that generate tests or attributes (`macro_rules!` bodies are read as plain tokens), `include!`, attributes passed through by a `macro_rules!` (`$(#[$a])*` with a gated `fn`, or `m!(#[test])`), the crate's `#[path = "x_tests.rs"] mod tests;` pairs being read by the scanner (a `#[path]` other than a bare sibling `.rs` file name the scanner reads is refused, also inside `cfg_attr`, so a `.txt`, an out-of-tree file or the scanner's own, unscanned file `known_failing_473.rs` cannot be pulled in), a procedural attribute that adds a test, and items another file includes; none is used for gated tests today and the review rule below applies. **Shadowing, stated (#638).** The gate allows the exact `#[cfg(feature = "known-failing")]` on a helper `fn` or a `use` without an issue number, because neither is a test. With the feature on, such an item can **shadow a name a glob import provides** (`use common::*;` and a gated `fn helper`, or a gated `use` of the same name): an ungated test then calls the gated item. The scanner does not look for that. It is accepted, not closed, because the feature is off in every run that counts (`scripts/gate-ui` builds without it, so the shadowing item does not exist there and the ungated tests resolve the glob's name), and the workspace clippy's `--all-features` only compiles the feature-on build; restricting the gate to test fns would force every helper of a known-failing test to stay ungated and dead in the counted build. Review rule: a gated helper or `use` must not reuse a name a glob import of the same file provides. Comments and blank lines between the attributes are not tokens, so they cannot end the run and turn a test into a helper, as in rustc. The scanner excludes its own file by full path (a file of the same name elsewhere is scanned), and a separate test lexes every source of the crate, its own included; a self-check also asserts that no attribute in its own file names the feature. `expected-tests.txt` is **300** at #473. The harness caps the Chromes at
`E2E_BROWSERS = 2` itself (section 4), so `--test-threads` is left at libtest's default. **The whole run takes about 5 minutes, not "a few seconds"**
(M44), so section 9's "the step runs in `--quick` as well" now costs five minutes there.

### 10. Dependencies #285 will ask the owner to approve

None are added by this PR (`Cargo.lock` is unchanged). **Choosing the in-crate pipe client (section 2) removes the chromiumoxide list
that rounds 1 and 2 carried** (13 new crate names and 6 added copies: `chromiumoxide` and its three siblings, `async-tungstenite`,
`tungstenite`, `data-encoding`, `utf-8`, `futures-timer`, `dunce`, `ipnet`, `reqwest`, `which`, and new copies of `rand`, `rand_core`,
`getrandom`, `rand_chacha`, `sha1`, `tower-http`; M7 keeps the measurement as the cost that was avoided). The list for #285 is now:

- **Crates already in `Cargo.lock`, new only as dependencies of `wardenlens-e2e`** (no new package enters the lock, so no new
  licence): `serde_json` 1.0.154 (workspace crates `wardenlens-api`, `-index`, `-cli` already use it), `base64` 0.23.1 (`default-features
  = false`, feature `std`, as `wardenlens-api` and `wardenlens-onvif` use it), `tempfile` 3.27.0 (a workspace dependency), **`axum`
  0.8.9** (`axum::serve` for the test router; features `http1` and `tokio`, the set `wardenlens-api` and `wardenlens-cli` already use),
  **`sha2` 0.11.1** (the lock holds 0.10.9 and 0.11.1; the fixture pin uses the newer), `tokio` and `hyper` (existing features only
  where possible; a new feature is stated in the PR). `cargo deny` is expected to be unchanged; #285 shows its output and the
  `Cargo.lock` diff, which should be empty apart from the new crate's own entry.
- **A PNG decoder** (section 6): **the one open decision. Not fetched, not measured.** `png` is the usual choice; it brings a deflate
  implementation (`flate2` or `fdeflate`) and `crc32fast`, **none of which is in `Cargo.lock` today** (checked: no `png`, `image`,
  `flate2`, `miniz_oxide`, `fdeflate` or `crc32fast` entry); `bitflags`, which `png` also needs, **is** already locked (2.13.2). The
  alternative is an in-crate decoder (inflate plus the five PNG filters; **about 250 lines is an estimate, not a measurement**), tested
  against Chrome's own output; it needs no approval and costs reviewer time. **Either way the decoder reads the IHDR first and refuses an
  image before allocating anything** (SEC-2): width at most 4096, height at most 16384 and `width x height x 4` at most 256 MiB, else an
  error naming the numbers; a baseline or an actual screenshot is trusted only as far as those bounds, and the same bounds apply to a
  hostile baseline committed by mistake. #285 names its choice, and if it chooses a crate it measures it (`cargo tree`, licences,
  `cargo deny`) and asks the owner separately. #285 cannot meet its tolerance criterion without one of the two.
- **Font files** (SIL OFL 1.1, from the host's `fonts-liberation` package, whose `copyright` file states the licence; **not `LiberationSansNarrow`, which is GPL-2**): 4 files, about
  1.4 MB, committed under `crates/wardenlens-e2e/fonts/` with the licence text. Not a crate; the owner approves the asset and its
  licence.
- **Tools, not dependencies:** `ffmpeg` with `libx264` for maintainers regenerating the fixture (section 8); `strace` and `unshare`
  for the one-off browser-traffic measurement of section 3 (neither is a gate dependency).

## Measurements

All data is synthetic. **What touched the network, stated plainly.**

- **Round 1 (the first spike).** One crates.io fetch of `chromiumoxide` and its dependencies (`cargo search` and `cargo info` also read the
  index; `cargo search` ran before the scratch `CARGO_HOME` was set, so it may have written index cache under the default cargo home).
  **Several real Chrome launches of the round 1 spike ran without a catch-all resolver rule, with the inherited environment and
  without a proxy switch**: the `version` run, every `block` run in the `control` and `intercept` configurations (their rule mapped only
  `foreign.test`, or none), the runs made while the `.arg("--...")` dash bug (M1) silently discarded the rule, and the `args` run. Going by
  M9 (a Chrome with no catch-all rule contacted `accounts.google.com`, `www.google.com`, `www.gstatic.com`, `update.googleapis.com`,
  `redirector.gvt1.com` and `clients2.google.com` through a proxy), **those launches very likely contacted those Google endpoints
  directly; no packet capture was taken, so this is an inference, not a measurement.** In addition, **one control run of the first M1
  design tried a TCP connection to a TEST-NET-2 address (`198.51.100.7:81`) and may have sent a DNS query for a `.invalid` name through
  the host resolver**; it hung until it was killed and the design was replaced by the `127.0.0.2` stand-in (M1). The `shots`, `matrix`,
  `video` and `csp` runs of round 1, after the dash fix, did carry `MAP * ~NOTFOUND , EXCLUDE 127.0.0.1`.
- **The later probe sets, one by one.** Each is named by its scratchpad directory, never by a round number, because the review rounds and
  the fix rounds were numbered differently; all ran on loopback listeners with ephemeral ports, never a real proxy, never port 8080, the
  sandbox kept, a non-forwarding fake where a proxy was needed. **Which launch flags and environment each set had matters, because the
  claims in M9 to M13 rest on them:**
  - **`adv277/*` (the adversary's first set, behind M9, M10, M11 and the first halves of M12 and M13): the catch-all rule was present; the
    environment was inherited (`env=dict(os.environ)`); neither `--no-proxy-server` nor `--disable-component-update` was passed.** The
    only proxy variables were those that `p2_proxy.py` planted on purpose, pointing at a fake proxy on loopback that never forwarded; the
    parent environment held none.
  - **`277r2/d_wait*.py` (the second half of M13): inherited environment** (through `cdp2` without `clean=True`); the catch-all rule
    present.
  - **`277r2/a_env.py`: its last run dropped `--no-proxy-server` on purpose**, to show that the allow-list environment alone keeps a
    planted proxy variable from reaching Chrome; the catch-all rule was present and the proxy was the non-forwarding loopback fake.
  - **`277r2` with `clean=True` (`a_env.py`'s other runs, `b_anim.py`, `c_video_wait.py`, `e_ws_csp.py`, `f_mask.py`, `g_finish.py`),
    `adv277r2/*` (the adversary's second set: M17 to M19, `q2b` and the guard capture), `277r3/*` (`rs/pipe.rs`) and `277r4/k_rewait.py`:**
    the dashed catch-all rule, `--no-proxy-server`, `--disable-component-update` and the allow-list environment, all four.
  - **`sec277r3/*` and `adv277r3/*` (the security reviewer's and the adversary's third sets; M21 to M25), `rv277r4/*` and `277r4adv/*`
    (the reviewer's and the adversary's fourth sets; M26 to M30): all four of the above, with the sandbox kept, with these two
    exceptions: the `adv277r3/r4*` probes added `, EXCLUDE 127.0.0.2` to the resolver rule (a second loopback address for their
    stand-in listener), and the `sec277r3/*` probes ran with `--enable-features=NetworkService,NetworkServiceInProcess` (the
    argument list of that time; the current list drops it).**
  They drive Chrome over `--remote-debugging-pipe` (Python standard library, and a std-only Rust program in `277r3/rs/pipe.rs`). One
  fix round also fetched **only** `chromiumoxide-0.9.1.crate` (one file, no dependencies, from the crates.io static host) into a scratch
  directory to read its source, and deleted it. The last fix round re-ran the fourth-set probes and no crate was fetched; no cargo target
  directory exists in `/tmp` from this work.
- Nothing touched the live NVR, docker, `/srv/wardenlens`, `/etc/wardenlens`, port 8080 or a camera.

The round 1 scratch project lived under the session scratchpad (`.../scratchpad/277-spike`) with **its own `CARGO_HOME` and
`CARGO_TARGET_DIR`** and was **not** added to the workspace `Cargo.toml` or `Cargo.lock`; its target directory (830 MB) and cargo home were
**deleted** afterwards. One exception: Chrome needs a short profile path (M1), so profiles lived in a short directory under `/tmp` and
were deleted, but the `com.google.Chrome.*` directories that Chrome made beside them were not (a review counted 55; the harness keeps
them in `<dir>/tmp`, which the teardown removes). The spike's source (about 330 lines of Rust, four small HTML pages, a font config) was **not committed**; #285 builds the
permanent version, and the descriptions below are the recipe. Host: Linux 7.0.0-44, 4 cores, 23 GiB of RAM, Google Chrome 158.0.8127.36,
cargo 1.100.0, ffmpeg 8.0.1-3ubuntu2.

**M1. Does `chromiumoxide` drive Chrome 158?** Yes (round 1, **with `chromiumoxide`'s own launcher**; the transport was later rejected, M15). `cargo info chromiumoxide`: latest 0.9.1 (the crates.io index also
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
`chromiumoxide`); it is the largest single new name. **This is the cost that the in-crate pipe client avoids** (section 10).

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
| no proxy variable (a control: nothing is configured, so nothing can reach a proxy; it shows only that the fake proxy is quiet, not that anything was blocked) | nothing |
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

**M15. The pipe transport, without `unsafe`** (round 3; `277r3/rs/pipe.rs`, compiled with plain `rustc --edition 2024 -O`, std only). First, the
`chromiumoxide` 0.9.1 source (`chromiumoxide-0.9.1.crate` from `static.crates.io`, extracted in scratch and deleted): `grep -rn pipe src` finds
one unrelated line (`stderr(Stdio::piped())`); `src/conn.rs` has `Connection::connect(debug_ws_url)` over a WebSocket and nothing else;
`Browser::launch` runs `config.launch()` (`Command` with `cmd.envs(envs)` and no `env_clear`) and then `ws_url_from_output` on stderr;
`Browser::connect` with a URL starting `http` does a `reqwest` GET of `/json/version`. So a pipe, an environment clear and a URL-less
start all need changes inside the crate. The Rust program: `Command::new("/bin/sh").arg("-c").arg(r#"exec "$0" "$@" 3<&0 4>&1 </dev/null
>/dev/null"#).arg(<chrome>).args(<arguments>)`, `env_clear()` then `PATH`, `HOME` (the profile) and `TMPDIR` (`<profile>/tmp`), `stdin`, `stdout`
and `stderr` piped, a thread draining stderr, then `{"id":1,"method":"Browser.getVersion"}` plus a NUL written to the child's stdin and a
NUL-terminated frame read from its stdout. The arguments were `--headless=new --user-data-dir=<profile> --remote-debugging-pipe
--host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE 127.0.0.1 --no-proxy-server --disable-component-update --disable-background-networking
--disable-extensions --no-first-run --disable-gpu --force-device-scale-factor=1 about:blank` (a shorter list than section 2's). Results,
`/usr/bin/google-chrome` (the wrapper) and `/opt/google/chrome/chrome` (the ELF binary, first bytes `\x7fELF`) alike: `Chrome/158.0.8127.36`
in **0.71 to 0.88 s** (cold start included); `/proc/<pid>/cmdline` of the pid `Command` returned contained, as whole entries, the resolver rule
and `--no-proxy-server` and **no `--no-sandbox`**, its first entry being `/usr/bin/google-chrome` for the wrapper (`exec -a` keeps the
pid and the name) and `/opt/google/chrome/chrome` for the binary; environment keys of the Chrome process: wrapper `CHROME_VERSION_EXTRA,
CHROME_WRAPPER, GNOME_DISABLE_CRASH_DIALOG, HOME, PATH, PWD, SHLVL, TMPDIR`, binary `HOME, PATH, PWD, TMPDIR` (`PWD` and `SHLVL` come
from `/bin/sh`); the stderr thread drained 2 702 bytes; **teardown** (`child.kill()`, `wait()`, join, remove the directory): status
SIGKILL, directory gone, **0 processes naming the profile** immediately after.

**M16. Orphans with the pipe** (round 3; the Rust program of M15 in a mode that prints its profile and Chrome's pid and then sleeps,
killed with `kill -9` from outside; the adversary's `q2b_orphan_pipe.py` is the same probe in Python). Wrapper and binary alike: **3 s after
SIGKILL of the harness the main Chrome pid no longer existed and no process named the profile.** (Round 2's TCP debug port design kept
Chrome running after the same kill, which is why the pipe is required.) The profile directory itself stays on disk after such a kill.

**M17. Animated resources and the stability check** (adversary `adv277r2/q4_anim_images.py`, `q5_smil_sel.py`, and `277r2/g_finish.py`; all
with the catch-all rule, 200x60 or 360x60 viewport, `Animation.setPlaybackRate 0`, the inspector sheet, `getAnimations()` frozen, four
shots 12 animation frames apart). Animated GIF: 4 shots, **4 distinct** hashes; an SVG `<img>` whose own CSS animates: 4 distinct; an SVG
used as a CSS `background` whose own SMIL animates: 4 distinct; a static paragraph: 4 shots, **1** hash (`getAnimations()` is empty for
all of them: the resources are invisible to the freeze). SMIL scan (`q5`: light-DOM `animateTransform`, `animateMotion`, `set` and `discard`, a plain `<animate>` inside an **open shadow root**, and one in a
`<template>`): the round 2 selector `querySelectorAll('animate,animateTransform,animateMotion,set')` found **3**, missing `<discard>` and the shadow-root
`<animate>`; hence the shadow-root walk and `discard` in section 5 (template content is inert and is not part of the rendered page). With a finite 800 ms animation (`fill: forwards`) and an
infinite one: `finish()` for the first and `pause()` with `currentTime = 0` for the second gave three identical shots and `playState`
`["finished","paused"]`.

**M18. In-flight bookkeeping and the HTTP/1.1 limit** (adversary `q6_inflight.py`, `q7_h1_starve.py`; loopback listeners, catch-all rule on).
A page that fetches a 302 redirect, opens an `EventSource` and a streaming `fetch`: `Network.requestWillBeSent` fired **twice for the one id of
the redirect** (`/r` then `/final`), and the EventSource and the stream ids **never** received `loadingFinished`; a counter ended at 3, a
set keyed by id at 2 (exactly the two streams). A page that opens N never-ending chunked bodies and then one ordinary `fetch`: N = 4 ready after
1 frame, N = 5 ready after 0 frames, **N = 6 not ready after 300 frames**: six connections per origin over HTTP/1.1.

**M19. Memory per Chrome** (adversary `q8_mem.py`, sum of `Pss` and `Rss` from `/proc/<pid>/smaps_rollup` over every process naming the
profile, one hardened Chrome with a 2560x800 page after one screenshot): 16 processes, **Pss 370 MiB, Rss 1 338 MiB**. Host RAM 23 GiB.
Two Chromes are about 0.75 GiB of Pss.

**M20. Masked live tile** (`277r2/f_mask.py`; the M8 fixture as a looping `autoplay` `<video data-wl-live>` inside a fixed 320x180 tile, inspector
sheet `[data-wl-live]{visibility:hidden!important}`, a `requestVideoFrameCallback` loop counting frames): three shots 12 frames apart,
**1** distinct hash (`0a9c27f8..`); the frame counter went from 8 to 13 over 30 frames, so playback continued under the mask and the
frame-arrival assertion has something to read.

**M21. Popups and `target=_blank`** (security `sec277r3/popup.py` and `popup_fix.py`, reviewer `rv277r4/popup_rv.py`; the catch-all rule,
interception on the test page only, loopback listeners A (the page, with the production CSP) and B (another port)). With
`--disable-popup-blocking` (the earlier argument list): a page script `window.open('http://127.0.0.1:<B>/popup')` opened a **second
`page` target** and B received `/popup` (then `/favicon.ico`); an anchor `target=_blank` click did the same and B received `/anchor`; the
page's `Fetch` log held **nothing** in either case. **With popup blocking on** (`rv277r4/popup_rv.py`, with the current list): the
script-only `window.open` (no user gesture) **returned `null`**, B received nothing and the page's `Fetch` log was empty, **because the
popup blocker refused the call, not because of any auto-attach layer**, while **`Page.windowOpen` reported the URL**; the
`target=_blank` click created a target (`('page', '', waiting)` among the attached ones), the layers applied to it through auto-attach
failed its request (`blocked: http://127.0.0.1:<B>/anchor`), B received nothing and `Page.windowOpen` reported the URL. (`popup_fix.py` in
the third set had been read as showing that auto-attach stopped `window.open`; the reviewer's probe shows it was the blocker. A
`window.open` **with** a user gesture was not probed in that set; planted test (f1) is its measurement.) Worker and service-worker
interception was **not** probed.

**M22. WebRTC ICE** (adversary `adv277r3/r2_webrtc.py`; the production CSP, the catch-all rule, interception with the origin allow-list,
`webSocketCreated` logging and the CSP binding all on; mDNS host-candidate obfuscation switched off by the probe so nothing is multicast).
`RTCPeerConnection` with `iceServers: stun:127.0.0.2` and a TURN entry on `127.0.0.2`: **three UDP datagrams (STUN binding requests, type
`0x0001`, 20 bytes) reached a recording UDP socket on `127.0.0.2`**; the TCP listener standing for TURN received nothing in that run; the
harness logs (blocked requests, WebSockets, CSP violations) were all empty. The constructor wrapper of section 3 item 8 was not part of
the probe.

**M23. Clock sources** (adversary `adv277r3/r1_clock_leak.py` and `r1b_tz_utc.py`; page script: the M6 `Date` freeze, then each source).
`Date.now()`, `new Date()` and `Date()` returned `2026-01-15T12:00:00.000Z`; `Intl.DateTimeFormat().format()` returned `Dec 3, 2026, 1:48 AM`,
`formatToParts()` the year `2026` of the **real** date, `new Date(performance.timeOrigin + performance.now())` the real instant,
`Temporal.Now.instant()` the real instant, and `document.lastModified` the real time, in the host's zone (`03:48:43` in one run). With
`TZ=UTC` in the Chrome environment (`r1b`) `document.lastModified` read `01:48:44`, the real UTC time: still not frozen, but in a fixed
zone.

**M24. The combined re-wait and the `/proc` check** (`277r4/k_rewait.py`, built on `adv277r3/r3_rewait.py`; `adv277r3/r4_cmdline_presence.py`,
`r4b_control.py`, `r4c_order.py`). Re-wait: the table in section 5 item 6 (gap 1: K = 1 ended after 1 frame with the intermediate text,
K = 2, 3, 4 correct; gap 3: K = 1 and 2 ended early, K = 3 and 4 correct). The round 3 sequence (attribute still set, in-flight set empty at the
instant of the check) passed immediately and shot B, 12 frames later, differed from shot A (`'tab bar'` against `'rail with cameras'`).
`/proc`: a presence-only check of the four required entries passed a Chrome started with a **second** `--host-resolver-rules` (the last
one wins) and with an added `--remote-debugging-port=0`; the exact-equality check of section 2 rejects both (the probes' own words: control
and ordering runs).

**M25. EOF, helpers and teardown** (adversary `adv277r3/r5_eof.py`; security `sec277r3/teardown3.py`). After Chrome was killed from outside
(SIGKILL, then SIGSEGV), the harness's response pipe reached EOF in 0.04 s and 0.24 s (wrapper) and 0.03 s and 0.23 s (binary); with the
wrapper, its two `cat` helper pids were **still alive at the instant of EOF in the SIGKILL run** and gone in the SIGSEGV run; with the binary
there are none. (A review run saw EOF about 5 s late.) Teardown: `kill`, `wait`, then an immediate recursive delete of the profile, three
runs here: the directory **existed right after the delete in 1 of 3 runs** (and again after 1 s, with no process naming it); the review saw
it in 2 of 3. A bounded `/proc` scan before the delete, and a check afterwards, are therefore part of the teardown.

**M26. Order of the attribute removal** (adversary `277r4adv/rewait_order_lag.py`; a page whose `resize` handler re-sets `data-wl-ready`;
the removal sent after `Emulation.setDeviceMetricsOverride`): over 20 width changes the attribute was **never re-set in 1 and re-set in
19**; a lost signal would hang the wait to its guard. Removal first, then waiting for its reply, then the Emulation calls, is the order of
section 5 item 6.

**M27. WebRTC escapes of the first wrapper design** (adversary `277r4adv/iframe_escape.py`, a recording UDP socket on `127.0.0.2` standing for
a foreign STUN server; the production CSP, the catch-all rule, interception, the binding). Mode `top` (wrapper on the constructor): the page's
`new RTCPeerConnection({iceServers: [{urls: 'stun:127.0.0.2:<p>'}]})` threw `TypeError: wl: ice stun:127.0.0.2:<p>`, the binding reported it,
**0** datagrams. Mode `iframe` (a same-origin `about:blank` iframe created by page script): the init script **was present** in the iframe
(`initInIframe: true`, the frozen `Date.now()` equal in iframe and top), its constructor threw, the report was sent, **0** datagrams. Mode
`ctor` (the original constructor reached through the prototype's `constructor`): **`created`, no report, 3 datagrams** to `127.0.0.2`. Mode
`remote` (a remote candidate at `127.0.0.2`): no exception, no report, **10 datagrams** to `127.0.0.2`, sent because of `addIceCandidate`
(corrected by #469; first written as `setRemoteDescription`).

**M28. The initial tab and the browser UI target** (adversary `277r4adv/autoattach_initial.py`, the committed list launched exactly, the
real binary; reviewer `rv277r4/popup_rv.py` shows the same lists). Before `Target.setAutoAttach`: `[('browser_ui',
'chrome://omnibox-popup.top-chrome/'), ('page', 'about:blank')]`. After `setAutoAttach` **without a filter**: the initial `about:blank`
page, the `browser_ui` target and, when the harness also called `Target.createTarget`, **a second `about:blank` page**, the last one
waiting for the debugger; so a harness that creates its own page attaches two pages and the browser UI. Hence adoption of the initial page
and the `filter` of section 3 item 7. (The semantics of an unlisted type under a `filter` were not probed.)

**M29. More time sources** (adversary `277r4adv/clock_more.py`; the M6 `Date` freeze applied): `Date.now()` and `performance.timeOrigin` set
to the instant gave `2026-01-15T12:00:00.000Z`, while `performance.timing.navigationStart` and `new File([], 'x').lastModified` read the real
time (`2026-12-03T03:44:48Z` in the run): hence the `navigationStart` getter and the `File` wrapper of section 4.

**M30. The Unix socket path** (adversary `277r4adv/sunpath.py`, Chrome 158 over the pipe, the real binary, `about:blank` only, `TMPDIR` of
`<base> + 28` bytes): base 34 gave `TMPDIR` 62 and a `SingletonSocket` path of **103** bytes, base 35 gave 104, base 38 gave **107**, and
all three started and answered (`answer=ok`). The directory entry was `com.google.Chrome.XXXXXX` (the 18-byte prefix); the 22-byte Chromium
prefix of section 2 is from the source and is not measured here.

**M31. Refused popups** (#470, Chrome 158.0.8127.36, planted tests (f1) and (f3), a counting TCP listener on another loopback port, popup blocking on).
A `window.open` inside a click whose popup was **closed without a resume** (`Target.closeTarget` answered `success: true`): `Input.dispatchMouseEvent`
`mouseReleased` got no answer in 20 s (the handler is inside `window.open`, which waits for the popup). With `Fetch.enable` on the popup's session
(every request failed), then `Runtime.runIfWaitingForDebugger`, then `Target.closeTarget` straight away: the click returned, and **`GET /popup`
reached the listener in about one run in four** (the request was paused by `Fetch`, the harness had not answered yet, and Chrome continued it when the
target went away: no `Fetch.requestPaused` was ever seen by the harness in those runs). With the same steps and **no close**: no request in 14 runs of
(f1) and (f3) and in every later run of the full planted set (more than 40), and `Fetch.requestPaused` for `/popup` seen with its session refused every time it was looked at; with the `Fetch.enable` step removed a
request arrived every run. In every variant a **bare TCP connection** (no byte) may reach the listener: Chrome's navigation preconnect, which no
interception sees, so the planted tests count requests (connections that sent a byte), after the browser is gone.

**M32. The first document of a popup** (#470, planted test (g)): in a click handler, `w = window.open('about:blank'); new w.RTCPeerConnection({iceServers:
[{urls: 'stun:127.0.0.2:<port>'}], iceCandidatePoolSize: 1})` with the target closed after a resume and no wrapper in the popup's document **constructed
a connection and one datagram reached the recording socket**; with the reporter and the wrapper registered on the popup's session with `runImmediately`
before the resume, the constructor threw `TypeError: wl: ice stun:127.0.0.2:<port>`, the reporter's binding reported it and no datagram arrived.

**M33. The starting targets** (#470): with the exclude-style filter of section 3 item 7 (b) the starting Chrome attached the adopted `about:blank` page
and nothing else, in every run of the planted tests.

**M34. Speculative links** (#470 round 2, security probe, planted tests `speculative_links_*`): `<link rel=preconnect>` to `http://127.0.0.1:<a>` and
`https://127.0.0.1:<b>`, in markup and made by script, with the default profile: one connection to each listener, and the `https` one received a TLS
ClientHello (1 request); no `Fetch.requestPaused`, no CSP violation, no `webSocketCreated`. With `net.network_prediction_options` = 2 in
`profile/Default/Preferences`: **0 connections** to all three listeners, for every one of the six `rel` values in markup and from script. The
reporter fails the test for each of them (it is the only signal that sees them).

**M35. mDNS from a candidate pool** (#470 round 2, `ss -uanp` during `new RTCPeerConnection({iceCandidatePoolSize: 1})` for 4 s): with the old
`--disable-features` the browser process held two UDP sockets on `224.0.0.251:5353`; with `WebRtcHideLocalIpsWithMdns` added to the list, none.
The planted tests no longer use a candidate pool where they only pass a configuration through.

**M36. Teardown keepalive** (#470 round 3, planted tests `a_keepalive_*`, `a_beforeunload_*`): a `fetch(url, {keepalive: true})` fired by a `visibilitychange` handler
(or a `sendBeacon` / keepalive fetch in `pagehide`) while `Browser.close` ran was **continued by Chrome after the sessions went away** and reached another loopback
port in 4 of 4 runs of the security probe. The end-of-test check now navigates every page (the adopted one and each refused popup) to `about:blank` first,
while `Fetch` still answers: the request is failed and recorded, the test fails, and the listener got no connection and no byte (with the navigation removed the
same tests passed and the request arrived). A `beforeunload` dialog is accepted by a handler (`Page.javascriptDialogOpening`) so it cannot stop the navigation.
`check_layers` therefore **ends the page**.

**Round 5 supersedes the navigation.** That navigation itself released paused dedicated workers (M40), and a worker created a moment before it was never attached, so no
reading of "is anything not inert" taken before it could be race-free. The quiesce was **removed**: the end of a test is the fence, the verdict and a SIGKILL of the
process group (a real group kill since round 6: Chrome is spawned in a group of its own and the kill signals the group while the browser pid is not yet reaped, so a recycled
group id cannot be hit), and the teardown always kills (there is no `Browser.close`). The keepalive, `pagehide` and `beforeunload` planted tests now assert that **no request is made**
(0 connections and 0 bytes at the listeners, and the check passes: the handlers never run), instead of a recorded `BlockedRequest`.

**M37. WebTransport** (#470 round 3): `new WebTransport('https://127.0.0.1:<other>/wt')` from a page without a CSP sent QUIC datagrams (4) to the other loopback
port; no `Fetch` event, no `webSocketCreated`. `--disable-quic`, `--disable-features=WebTransport` and `--disable-blink-features=WebTransport` did not stop it.
Two layers: the reporter replaces the `WebTransport` constructor in every frame with one that reports and throws (0 datagrams), and `Network.webTransportCreated`
is a violation whatever its URL (the UI never uses WebTransport). Workers are refused targets and are not covered.

**M38. Browser-process fetchers and sandboxed frames** (#470 round 3): requests that the **browser process** makes are outside `Fetch` interception. Measured with
a TLS-ClientHello-counting listener: FedCM (`navigator.credentials.get({identity})`) made 2 connections and a `PaymentRequest` method manifest 1; with
`--disable-features=FedCm` the call is rejected (`NotSupportedError`) and with `WebPayments` (and, independently, `ServiceWorkerPaymentApps`) the manifest is not
fetched: 0 connections. **General rule: a browser-process fetcher is closed by a disabled feature, not by a layer; a new one found is added to the list.** Not
measured, so not claimed: favicon fetching, the Reporting API and NEL endpoints, DigitalGoods, Web App Manifest. Sandboxed `srcdoc` frames are isolated in their
own process by default and attach as `iframe` targets that are **not paused** (`waitingForDebugger: false`): the frame's script ran before any layer, with the
native `RTCPeerConnection` and a datagram reached the stand-in. `--disable-features=IsolateSandboxedIframes` keeps them in the page's process, where the page's
init scripts apply (the wrapper was present, 0 datagrams); `runImmediately` is also passed for the allowed targets' scripts, as for refused ones.

**M39. Hiding a report** (#470 round 3): a page that defines `Object.prototype.toJSON` (returning `undefined`) made the reporter's `JSON.stringify` payload
`undefined`, which the binding rejects and the reporter's `catch` swallowed: a CSP violation and a refused WebRTC configuration then left no entry. Both scripts now
capture their intrinsics at document start, build every payload by hand from strings, and on any failure send a fixed `{"k":"report-failed"}` that fails the test.
The CDP side is the authoritative signal for the CSP: `Audits.issueAdded` with a `ContentSecurityPolicyIssue` (not report-only) is a `CspIssue` entry, covered only
by one page-side report of the same directive, so a page that hides its report fails the test.

**M41. The bundled fonts (#471, Chrome 158.0.8127.36).** With the generated `fonts.conf` (one `<dir>`, no `<include>`), `CSS.getPlatformFontsForNode` answered
`Liberation Sans` for `sans-serif`, `serif`, `DejaVu Sans`, `Noto Sans`, `Nimbus Sans`, `Liberation Serif`, `Liberation Sans Narrow`, `Arial`, `Helvetica`, a name nobody has and `system-ui`
(the host has `DejaVu`, `Noto`, `Nimbus`, `Liberation Serif` and `Liberation Sans Narrow` installed), `Liberation Mono` for `monospace`, and the postscript names `LiberationSans-Bold` and `LiberationMono-Bold`
for bold. A run of 25 characters at 40 px was 510 px wide in Liberation Sans and 600 px in Liberation Mono (1229/2048 em per character). The control: with `<dir>/usr/share/fonts</dir>` added to
the file the same probes answered `DejaVu Sans` (574 px for the same text): the probe sees a host font when there is one. Mutants: no system directory (killed by both browser tests), the appended
fallback pattern removed (killed: `monospace` became the first font for every unknown family). `mode="append"` instead of `append_last` is indistinguishable here.

**M42. The frozen clock (#471, Chrome 158.0.8127.36).** `Temporal` exists in this Chrome. One probe reads, in the same task, `Date.now()`, `new Date()`, `Date()`,
`Intl.DateTimeFormat().format()` and `formatToParts()`, `Temporal.Now.instant()`, `.plainDateTimeISO()`, `.plainDateISO()`, `.plainTimeISO()`, `.zonedDateTimeISO()`, `performance.timeOrigin`,
`performance.timing.navigationStart` and `new File([], 'x').lastModified` (also through `file.constructor`): every one equals the instant (2026-01-15T12:00:00Z), in the page and in a same-origin
iframe, after `Fixture::advance(1 h)` in the current document, in a document loaded afterwards and in an iframe made before the advance; `performance.now()` is not negative and rises within a bounded poll (100 timer turns) after each
animation frame while `Date.now()` and `timeOrigin` do not move. A page that poisons `Object.prototype` descriptor keys, `Array.prototype[0]`, `Reflect.apply` and `construct`,
`Function.prototype.apply/call/bind`, `Object.defineProperty`, `getOwnPropertyDescriptor`, `create`, `WeakMap` and `Symbol.for` after the document started cannot move any of them. **Round 2:** `document.lastModified` read `01/15/2026 12:00:00` (`01/15/2026 13:00:00` after the advance); the `performance.timing` fields were within 7 ms after `navigationStart` (the real offsets) and `performance.toJSON()` and `JSON.stringify(performance)` said the instant. Serialising `performance` first made a later read of `performance.timing.navigationStart` wrong (2 * the instant minus the real value), because `performance.toJSON().timing` is the live object: the fix serialises through `PerformanceTiming.prototype.toJSON`, and the self-test reads it after the serialisation.

**M43. The seeded random source (#471).** The first values with the seed `0x5741524E`: `Math.random()` 0.13820281420392333, 0.680550626965763, 0.0278800821835139; the first `getRandomValues` bytes 183, 166,
64, 187; the first `randomUUID()` `176ce13a-1b73-4149-9a26-c18dd9d0b64d`. Two browsers and two documents of one browser drew the same sequence; the poisoned page of M42, plus `Math.imul` and the typed-array
`length` and `buffer` getters, drew the same values.

**M40. A refused dedicated worker** (#470 round 4, adversary r3 `adv470r3_*worker*`, 3 of 3 runs before the fix): a dedicated worker made from a `blob:` URL attaches
as a `worker` target, `waitingForDebugger: true`. On its session `Fetch.enable` answers `'Fetch.enable' wasn't found (code -32601)`; `Target.closeTarget` answers
`Specified target doesn't support closing` (code -32602). It then stays paused: with the page alive for 1.5 s, the listener had 0 connections. **When the end-of-test check
navigated the page to `about:blank`, the worker ran**: its WebSocket handshake reached another loopback port (1 request) and its WebTransport sent 2 QUIC datagrams, with
no `webSocketCreated` or `webTransportCreated` seen because `Network` was never enabled on that session. What releases it is the **navigation** of its owner page (its session
is torn down with the document and the paused start then proceeds); `Browser.close` without a navigation did not release it in the one run measured. The fix: `Network` and
`Runtime` first, any failure on a non-page target, or a `closeTarget` error, marks the target not inert, and the check then fences and kills Chrome without navigating
(0 requests and 0 datagrams in 3 of 3 runs for the dedicated and the shared worker cases). Not measured: whether the close of a **shared** worker target works.
**Round 5:** the round 4 design still navigated when nothing was listed yet, which the adversary showed releases a worker made 0 to 2 ms before the check (never attached, so never
listed; 4 of 5 runs) and one whose refusal was still in flight. The navigation is gone (see M36); a target found not inert kills Chrome immediately; and
`Target.setDiscoverTargets` records a worker that was created but never attached. With that, the race tests passed 5 of 5 runs each.
**Round 6:** a worker that is announced by `targetCreated` and never attached was recorded but not killed, so a navigation of its own page released it (the adversary: 4 of 15 runs);
a refused worker announced by `Target.targetCreated` now records its violation first and then kills Chrome at once, like one found not inert at attach.
Only **worker** types kill at announce: a `rel=prerender` target is `other`, attached and refused as before (killing for it cut a test short). Because a worker created and terminated in
the same task (its iframe removed at once) may never be announced, the reporter **watches** `Worker` and `SharedWorker` (every call is reported, then goes through to the original).
After a deliberate kill the adopted page's `Session` answers `null` (and `navigate` succeeds) instead of a transport error, so the verdict is the check's.

**M44. The whole e2e run (#473, Chrome 158, 4 cores, idle host).** `cargo test -p wardenlens-e2e --locked --tests -- --ignored` with the bundle built:
**300 passed, 0 failed, 50 test binaries, 5 min 7 s wall** (3 min 54 s user), the per-binary `finished in` times summing to 306.7 s; `gate-ui` as a whole
took the same 5 min 7 s on a warm build. Binaries run one after the other, tests inside one binary in parallel, at most two Chromes at once (section 4).

**M45. Video through MediaSource (#473, `tests/playback_309.rs`).** A clip played through the production path (`fetch` into MediaSource, a `blob:` URL,
320x180): (a) paused, with the `seeked` listener and the frame callback registered before the seek to 0.5 s, the video reported `paused`, not `seeking`,
`readyState` >= 2, `currentTime` 0.5, and three shots were byte-identical (`a_clip_paused_and_seeked_through_media_source_shoots_identically`); without the
`pause()` the same test failed (`paused` false, `currentTime` 0.5115 and moving), so the pause is what makes it stable. (b) With `data-wl-live` on the
video's container, the inspector sheet's `[data-wl-live] * { visibility: hidden !important; }` and `[data-wl-live] { background: #000 !important; }` (first written without the descendant selector; r2 also hid the container, r3 paints it black instead) hid the video with the container's box unchanged and painting, three
shots of the playing page were byte-identical and `currentTime` kept advancing after them (`a_playing_clip_under_the_live_mask_shoots_identically_while_it_keeps_playing`).
The UI attribute is #637 (M46); the older live-tile shots (`live-motion-*`, `live-full-*`) still hide the page first, so they take no picture of a stream and are unaffected by the mask.

**M46. Live tiles playing under the mask (#637, `tests/live_mask_637.rs`, Chrome 159).** The fixture hub serves 2 s and then holds the stream, so a picture
that must keep moving needs more: `LiveHub::endless()` keeps delivering the two fragments again, one every 900 ms, with the `tfdt` of fragment `n`
moved forward by `n / 2` periods of 180 000 ticks (the media timeline continues instead of being played over; a stalled playhead at 2.0 s was the
first measurement, before the hub did this). Two tiles (at most 4, section 4) at 1280 px: both `.tile-media` boxes carry `data-wl-live`, each
holding two `<video>`s; every box and every video box was identical with the attribute on and with it removed; three shots, each preceded by a wait
for the media of both pictures to move on and followed by another, were byte-identical (`live-playing.<width>.<theme>`, ten baselines, each cell
preceded by the same wait). "Moves on" is **new media and a playhead through it**: each picture's `buffered.end` is more than half a second beyond
where it was marked, its `currentTime` has passed the mark, the picture is not paused or seeking, **and it has played since its last seek** (frames presented
with no seek between them add up to at least 50 ms of media time; `tests/common/mod.rs`, `media_moved`). A rule of zero seeks since the mark was tried first and
cannot hold: on the endless hub the player hugs the live edge (`end - 0.15 s`), plays the 0.15 s, stalls until the next fragment and re-seeks, about five times a
second per picture while it plays (measured, probe of #637 r4), so the evidence is the playing after the seek, not the absence of seeks. A picture whose own clock was
stopped (native `playbackRate` 0, not paused) while its stream kept coming hopped to the edge by seeks only and plays nothing after the hop: it fails
(`adv_637_r3::a_picture_whose_clock_is_stopped_does_not_count_as_moving_on`).
Chrome's `getVideoPlaybackQuality().totalVideoFrames` was the evidence in the first version and is **not** evidence: the player's live-edge tick
re-seeks a playhead stuck at the end of a stalled stream about five times a second, and each seek decodes a frame again, so on the plain hub
(no media after 2 s) the count went from 8 to 28 over 120 animation frames (round 1 of the adversary; the stalled-stream rows in
`tests/adv_637_r1.rs` keep that: the new evidence does not hold on a stalled stream, and the whole bracket refuses it). At 360 px the grid holds one tile and `+1 more`, so the matrix check counts the tiles that are there
(1 or 2). A planted child and grandchild with `visibility: visible` set through the CSSOM inside a masked box computed `hidden`, the box itself `visible` on
`rgb(0, 0, 0)` and unmoved. The full-screen view at `/live/cam-sub` marks `.live-full-media` only **while it plays live** (it holds the video; the name and the close button are outside; a recorded clip, `?t=`, is the playback page and its box is not marked: `adv_637_r3::the_recorded_clip_on_the_playback_page_is_not_masked`, and `playback_309::a_clip_paused_and_seeked_through_media_source_shoots_identically` again measures a real picture, so the M45 measurement is not a black box),
with its box unchanged by the mask and three identical shots, each against one mark taken before the shot (new media and a playhead through it, checked again after the shot).
**What the mask changed in older baselines (#637).** The 30 `live-motion-*` baselines were re-blessed (Chrome 159; they had been blessed with 158) because the
tiles' picture boxes are now masked. `live-motion-active` and `-idle` (20 files) differ by 14 to 16 anti-aliased pixels in the 5-pixel band at the
tile's two bottom corners (the outline over the rounded clip: the `<video>` was its own layer, and now the box paints the black itself); the same
run with the attribute taken off the tile passed against the old baselines, so the difference is the mask and not Chrome. `live-motion-recent` (10 files) differs
by a whole picture, and the cause is a **choice**, not luck: `motion_326.rs` paused the recap on purpose and put it back at `currentTime = 0`, so the old shot
held a stable first frame (the colour bars and the timecode `00:00:00.000`) under the amber dashed outline. Under the mask that box is black. Masking it is
deliberate: the recap is a loop that moves inside the masked box, and a still frame of it was never what the shot was for; what the recap does is covered by the
`data-recap` assertions of the same test (`playing`, then `paused` after the page is hidden), which still run. The seek to the first frame, which only existed to
make the frame stable, was removed. The `live-full-*` baselines did not change (the page is hidden first there).

## Consequences

- Easier: the router, its headers, CSP and cookie rules under test are production code; screenshots are byte-stable on this host
  across runs and load; no Node, no chromedriver, no debug port, no new crate for the transport; a failed comparison produces a diff
  image; **what a page makes and Chrome reports through CDP fails the test that caused it**: HTTP(S) requests to a non-loopback host or another
  loopback origin, WebSockets, CSP violations, any popup, worker or service-worker target, and WebRTC ICE servers and candidate addresses whose host
  is not loopback or whose port is not a harness-owned listener (section 3). **Not covered, and unmeasured:** Chrome's own browser-process traffic, multicast from the browser process,
  WebRTC host-candidate gathering and TURN over TCP, and fetches made by workers; `WARDENLENS_BLESS=1` is the same convention as the OpenAPI
  snapshot.
- Harder: roughly 300 lines of CDP client to own and test (the price of avoiding 19 new packages); a PNG decoder decision (section 10); the host needs
  Chrome for the full gate; a Chrome update on the host can move pixels past the tolerance and force a re-bless (risk 1);
  `target/` grows (the scratch build alone was 830 MB in debug, all of it shared with the workspace build in practice); every
  baseline set adds about 290 KB per page to git history (more for real pages) on each re-bless.
- Must now be done: the tasks of "Downstream tasks"; the UI stylesheet needs the reduced-motion rule, and the shell must set and re-set
  `<html data-wl-ready>` after every resize and colour-scheme change (section 5). **UI rules this ADR adds, binding on #283 onwards**
  (section 5 item 4 and section 4): no SMIL; no animation-frame-driven canvas; **no animated raster images (GIF, APNG, animated WebP) and no
  animated SVG resources** (spinners are CSS animations on DOM elements only); **no closed shadow roots**; no
  un-frozen time source; live tiles are fixed-size containers marked `data-wl-live`; and the harness rules that constrain a page's
  behaviour: **no popups or `target=_blank` to another origin, and no WebRTC ICE server other than loopback in e2e pages** (the wrapper
  throws). #286 (human, after #285) gives CI the Chrome, wasm and e2e
  steps (section 9: CI does not run the gate today, so there is no ordering problem).

### Downstream tasks and what each takes from this ADR

| task | takes |
|---|---|
| #285 e2e harness (blocked by #283, which is merged) | everything above: the crate (section 1, `#[ignore]` browser tests, nothing depends on it), Chrome discovery and validation with the named-variable message (section 2, M5), Chrome started by the harness over the pipe with a cleared environment (`{PATH, HOME, TMPDIR, FONTCONFIG_FILE, TZ}`) and no `--no-sandbox`; **every switch written `--key[=value]`, the committed `chrome-args.txt` and its exact-equality unit test (and the same exact comparison against `/proc/<pid>/cmdline` at run time)**; the short-base layout and its socket-length test; the teardown order with the `/proc` scan; the start-up cleanup; auto-attach with the layers on every target, the popup and WebRTC rules and planted tests (f) to (h); the clock self-test; the combined re-wait with `K = 3`; the resolver rule, interception, `no-proxy-server`, `disable-component-update`, the environment allow-list, `webSocketCreated` logging and the end-of-test assertions, with the planted tests **(a) to (h)** of section 3, the router-over-fakes backend (one router, listener, `World` and clock per test, at most `E2E_BROWSERS = 2` Chromes, the committed PHC constant with its two `wardenlens-api` tests, `Date` following `world.advance`, UTC and `en-US` overrides, binding-based CSP reporting) (section 4), the bundled fontconfig and fonts, the three animation layers and the harness test for paused animations and no SMIL, `wait_for` with the animation-frame re-check, the Rust-side in-flight count and `data-wl-ready`, paused-and-seeked video (section 5), baselines, tolerance table test, diff images and `WARDENLENS_BLESS=1` (section 6), the ten-shot matrix for the shell (section 7), the video files, script and SHA pin (section 8), the `gate-ui` step, the libtest summary guard and `expected-tests.txt` (section 9), the **permanent CSP probe of ADR 0010 M1 and zero `securitypolicyviolation` events**, the deep-link reload of every root in `crates/wardenlens-api/ui-routes.txt` and the CSS-only styling rule of ADR 0010's #285 row, keyboard navigation through the accessibility tree, the in-crate pipe client (section 2) and its tests, the committed argument list and the exact-equality and environment tests, the runtime `/proc` check, teardown order, the stability check, the in-flight set and exclusions, the matrix re-wait, per-baseline sidecars, `expected-tests.txt`, the **browser-traffic measurement by a method that works on a host which allows it** (section 3: not possible on this host), the MSE measurement for video (section 5 item 7), the dependency list of section 10 and `cargo deny` output, and the owner approval of the PNG decoder choice (if a crate) and the fonts **before the first commit that adds them** |
| #297 login | e2e through the #285 harness against the fake API: wrong password shows the error, correct lands on Live, logout returns to login (the real login route and verify against the committed PHC constant, section 4; no SMIL and no animation-frame canvas on the login page, section 5; any page video is paused and seeked); a `401` from any API call returns to login and keeps the requested route (the fake `SessionStore` revokes the session mid-test); `autocomplete=current-password`; after login `localStorage` and `sessionStorage` are empty (`Runtime.evaluate` on `localStorage.length` and `sessionStorage.length`); the login page in the ten-shot matrix with committed baselines; the test password is a synthetic documented constant |
| #283 UI shell (merged) | amended in practice by #285: the reduced-motion rule and `data-wl-ready` are added to the shell by #285 (a small UI change in the same PR) |
| #286 CI (human; blocked by #285, so it comes after) | adds the steps CI lacks today (section 9): wasm32 target, `wasm-bindgen-cli`, UI build, a Chrome that starts with the sandbox, whose version the baselines' sidecars accept or the owner accepts, `WARDENLENS_CHROME` if it is not at a default path, and the e2e run; **#285 does not wait for it** |
| ADR 0008 browser script (follow-up F1) | `gate-ui` exports `WARDENLENS_REQUIRE_BROWSER=1` so the script never skips inside the gate (the export is done; the script does not exist in the tree yet) |

## Owner actions (one-time)

1. Approve, at #285, the PNG decoder choice of section 10 (only if it is a crate) and the four OFL font files. No Chrome-driver crate is requested any more.
2. Keep Google Chrome installed on the development host (it already is: 158.0.8127.36); after a Chrome major update expect a
   re-bless PR.
3. For CI (#286, after #285): provide a Chrome that can use its sandbox, or decide that the browser step is local-gate-only.

## Open risks and follow-ups

1. **Chrome updates move pixels.** The tolerance (2 per channel, zero bad pixels) absorbs rounding, not a layout or text rendering
   change; the message names the baseline's sidecar version and tells the developer to re-bless. Measured only on one Chrome build.
2. **Single-host measurement.** Byte-stability was shown on one host with the software rasteriser. A different host, GPU or
   distribution fontconfig may differ; the private fontconfig and `disable-gpu` are the mitigation and are unmeasured elsewhere.
3. **The in-crate CDP client** is code to own: framing, id matching, event dispatch, timeouts. It is small and every method it uses
   is exercised by the e2e tests themselves; a future switch to a maintained CDP crate that supports a pipe stays possible because the
   rest of the harness calls a handful of typed wrappers, not CDP JSON. The stability of Chrome's CDP surface across majors was not assessed.
4. **WebSockets to other loopback ports** are stopped only by the production CSP and detected by `webSocketCreated` and the violation
   binding (section 3, M11); a change that widens `connect-src` or serves a planted page without the CSP is caught only when the
   socket is actually created. A change that drops or alters the resolver rule fails the exact-list unit test of section 2, and a missing `--no-proxy-server` fails
   it too (and the runtime `argv` comparison); **a leaked proxy variable is caught by the builder's exact key-set test (the environment
   allow-list), not by the `/proc` check**, which sees only the command line.
5. **Chrome's own browser-process traffic is unmeasured** with the rule, the switches and the cleared environment (section 3); the
   network-namespace method does not work on this host, so #285 or the owner measures it where a loopback-only namespace is possible.
6. **Timers are real and `Date` is frozen between `advance` calls** (section 4): a timer that reads `Date` does not fire "after d";
   tests advance the clock and wait on the DOM result. No virtual time.
7. **Baseline size and churn.** About 290 KB per page and 10 shots at the measured size; PNGs are not re-compressed. If the set grows
   past a few MB, #285's follow-up moves them to a size budget check rather than a different store.
8. **F1** (section 9): the gate exports `WARDENLENS_REQUIRE_BROWSER=1` for ADR 0008's script (done; the script does not exist in the tree yet, so nothing reads it), and unify its Chrome lookup with
   section 2. Proposed ticket, not created here.
9. **F3** (section 4): an HTTP/2 (TLS) variant of the harness once #295 lands, so the h2 path and the six-connection limit's absence
   are tested; until then live pages are capped at 4 tiles. Proposed ticket, not created here.
10. **Memory per Chrome** is 370 MiB of Pss (M19); `E2E_BROWSERS = 2` is about 0.75 GiB and was chosen for core count and load as well
    (section 4). A host with much less memory edits the constant.
11. **A Chrome that never answers** is bounded by the 60 s launch guard (#898); a renderer that hangs after launch by the 20 s command and wait
    guards and the test guard. Neither was measured with a real hang.
12. **The MSE path for video** is measured by #473 (M45 and the `playback_309` tests). **Live-tile frame arrival** is measured by #637 (M46): the UI
    marks the tile picture boxes, and the full-screen picture box while it plays live (not a recorded clip, the playback page), with `data-wl-live`, and a page with two real tiles playing shoots byte-identically
    three times, with each picture's buffered media moving on and played through against one mark taken before the shot and checked again after it, and at the ten matrix cells with the same wait
    before each (new media past a mark, the playhead through it by playing after its last seek; not Chrome's frame counter, which a stalled stream's re-seeks also raise). The full-screen
    view has the same bracket around each of its three shots. What it does **not** measure:
    the picture is the 10 fps fixture on a paced fake hub (`LiveHub::endless`), not a camera, and the evidence is the media element's own state,
    not a pixel of the picture, so a hidden (masked) video that Chrome stopped painting is not seen; only that it keeps receiving and playing media. The
    browser-traffic measurement of risk 5 remains open.
13. **The leftover profile directory** after a SIGKILL of the harness (section 2) is removed by the next run's prefix-matched cleanup, not
    by the killed run.
14. **Workers and service workers** are attached and fail the test, but interception inside them is unmeasured (section 3 item 7).
15. **WebRTC**: host-candidate gathering without a candidate pool and TURN over TCP are unmeasured; the wrapper is measured by planted tests (g) and (h), and
    ADR 0010's planned WebRTC transport (#341) must revisit it (section 3 item 8).
16. **Un-frozen time sources**: those that section 4 states and any source it does not list (the self-test covers the listed ones).
17. **`reqwest` and the rest of the chromiumoxide tree** are not in the plan any more; if a later ticket adds `chromiumoxide` for another
    reason it must re-read section 2 first.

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
| CDP debug port is unauthenticated (security) | superseded in round 3: section 2 "Transport" (the pipe; there is no port, and the "Debug port exposure" paragraph and F2 no longer exist) |

### Round 3

| finding (source) | where it changed |
|---|---|
| Self-launch with dash-less `x=y` switches turns the resolver rule into a URL (reviewer blocker) | section 2: every switch `--key[=value]`; exact-list test against a committed file; runtime `/proc/<pid>/cmdline` check |
| Orphaned Chrome keeps an open debug port after SIGKILL (adversary); unauthenticated TCP port (security) | section 2: `--remote-debugging-pipe` required, an in-crate pipe client chosen over `chromiumoxide` (it has no pipe and no env clear), M15, M16, options A1 and 1b |
| `--user-data-dir`, `--remote-debugging-port`, stderr drain, teardown order (reviewer) | section 2: both in the list, the port gone; continuous bounded stderr drain; kill, wait, join, delete, then release the permit; orphan residual stated |
| Planted tests (c) and (d) need `set_var`, which is `unsafe` (reviewer) | section 2: the builder takes the parent environment as a parameter; the environment test asserts the exact key set; section 3 planted tests use synthetic maps |
| Round 1 runs had no catch-all rule and inherited environment (security major) | "Measurements" preamble; Consequences; section 3 limits the guarantee to page-originated requests and states that the netns measurement is not possible on this host (round 4) |
| `google-chrome` is a wrapper (adversary) | section 2 discovery prefers the real binary, runtime check of the command line, M15 |
| Animated GIF/SVG resources defeat the freeze (adversary) | section 5 item 4: UI rule (iii), the 12-frame stability check, `finish()` for finite and `pause()` for infinite animations, SMIL walk over shadow roots and `discard`; M17 |
| In-flight counter breaks on 302, streaming fetch and SSE (adversary) | section 5 item 6: a set keyed by `requestId`, an exclusion list by path and resource type; M18 |
| Live tiles unstable; 0.5 s seek on MSE unmeasured (adversary, reviewer) | section 5 item 7: seek on the playback page only, live tiles masked and checked by frame arrival, MSE path marked unmeasured; M20 |
| Six connections per origin over HTTP/1.1 (adversary) | section 4: measurement M18, cap of 4 live tiles, follow-up F3 (h2 once #295 lands); "the contract under test is the real one" removed |
| Zero-tests guard misses SIGABRT (adversary) | section 9: exit status, paired `running`/`test result` lines, exact count, `pipefail`, canned adversary output |
| `CHROME_VERSION` and partial bless (reviewer, adversary) | section 6: one sidecar per baseline, written with the PNG |
| The PHC test does not verify the password (adversary) | section 4: password file, two files read by both crates, a verify test accepting the right and rejecting a wrong password |
| The matrix has no re-wait; `UI_DIST` default; 60 s guard and the permit; risk numbering; clock script identifier; M9 row; ADR 0004 wording; Pss (minors) | section 5 item 6, section 1, section 4 (guard after permit, `Page.removeScriptToEvaluateOnNewDocument`), risks renumbered 1 to 14, M9, ADR 0004 table and diagram, M19 |

### Round 4

| finding (source) | where it changed |
|---|---|
| Honesty preamble overclaims which probes had which flags (reviewer, security, adversary) | "Measurements" preamble rewritten set by set; section 3 item 2 labels `adv277` as round 2 |
| #285 row says "dash-free"; stale text from earlier rounds (reviewer) | downstream row; Option C1; the 0.2 s launch time; the review-history row for the debug port; the "round 3 capture" in section 9 (now round 2); risk list |
| Popups and `target=_blank` escape per-page layers (security major) | section 3 item 7 (browser-level auto-attach on every target, `--disable-popup-blocking` dropped, planted test (f)), M21; workers unmeasured |
| WebRTC ICE to an IP literal bypasses every layer (adversary major) | section 3 item 8 (constructor wrapper, planted test (g)), M22, Consequences corrected, risk 15 |
| The clock freeze misses `Intl`, `Temporal`, `performance.timeOrigin`, `document.lastModified` (adversary major) | section 4 "Clock" (what is covered, `performance.now` stays monotonic, UI rule, `TZ=UTC` in the allow-list, self-test), M23 |
| The re-wait races (adversary major) | section 5 item 6: attribute removed, one combined loop of `K = 3` frames, M24 |
| The `/proc` check tests only presence (adversary, security, reviewer) | section 2: `argv[1..]` must equal `chrome-args.txt` exactly; wording "detects and kills", the exec-chain assumption; M24 |
| Discovery, `--version` environment, missing `/bin/sh`, early exit | section 2 discovery and validation |
| Writer, bounded channel, bounded stderr reader, bounded joins, `cat` helpers holding the pipe | section 2 client and the EOF bullet, M25 |
| Teardown, profile recreated | section 2 teardown order with the `/proc` scan and the existence check, M25 |
| Start-up cleanup safety | section 2 "Orphans" (uid, `lstat`, age rule, pid-write order) |
| Socket path arithmetic | section 2 "Profile and temp path": 107 bytes, base cap 34 from the longest known prefix (round 5); M30 |
| SEC-5 for `sh -c` | section 2 "`sh -c` and SEC-5" |
| PHC premise (`hash_new_password` and `verify_stored` are public); location; trimming | section 4 "State and users"; files under `crates/wardenlens-api/fixtures/` |
| `axum`, `sha2` 0.11.1, `bitflags`, the 250-line estimate, the IHDR cap, synthetic `UiAssets` | sections 10 and 4 |
| Argument list blocks, `NetworkService`, `MediaRouter`; netns not available here | section 2 list; section 3 last paragraph |
| Guard: `running 1 test`, `--tests`, `2>&1` | section 9 |
| Sidecar rule, ordering, unused files | sections 2 and 6 |
| Live tile mask and fixed size | section 5 item 7 |
| Consequences list of UI rules; fonts (no `LiberationSansNarrow`) | Consequences; sections 5 and 10 |

### Round 5

| finding (source) | where it changed |
|---|---|
| The harness's own `createTarget` page is attached twice and `browser_ui` is attached (reviewer major, adversary) | section 3 item 7 (a), (b): the command-line page is adopted, exactly one session per target, a `filter` of five types (exclude-style since #470); section 2 client bullet; M28 |
| Target rule is a deny-list (security minor) | section 3 item 7 (d): an allow-list (the adopted page and its iframes) |
| `Page.windowOpen`, popup tests, the M21 misreading (reviewer) | section 3 item 7 (c), (e); planted (f1) to (f3); M21 corrected |
| The re-wait removes the attribute after the Emulation call and can wipe the UI's signal (adversary major) | section 5 item 6: removal first, wait for the reply, then Emulation; "iterations"; K is a margin; M26 |
| WebRTC: prototype constructor, remote candidates, ports, fresh realms (adversary major) | section 3 item 8 (constructor, configuration, candidates fail closed, port allow-list, frames), planted (g) and (h), remaining limits for #341; M27 |
| Labels and first person; extra `EXCLUDE 127.0.0.2`; `NetworkServiceInProcess` in the third-set probes (reviewer, security) | "Measurements" preamble: sets named by directory |
| "five planted tests" | "(a) to (h)" in the downstream row |
| Line numbers for `password.rs` symbols | section 4 "State and users" |
| Socket cap from the longest prefix | section 2 "Profile and temp path": 34; M30 |
| `/proc` final empty element | section 2 runtime check |
| Clock: `timeOrigin` exactness, `navigationStart`, `File().lastModified`, what `timeOrigin` does on `advance` | section 4 "Clock"; M29 |
| Teardown: loud failures, polling without test sleeps, no `blocking_recv` in `Drop`, bounded writer join | section 2 "Teardown is an explicit `async fn`" |
| `<dir>` exclusive 0700 and `remove_dir_all`; the `--version` run's `TMPDIR` and `TZ` | section 2 "Profile and temp path"; Validation item 2 |
| Risk 4 and the proxy variable; start-up cleanup wording and reused pids | risk 4; section 2 "Orphans" |

