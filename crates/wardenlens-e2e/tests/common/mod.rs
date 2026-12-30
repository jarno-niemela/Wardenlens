//! Helpers of the planted browser tests (ADR 0011 section 3). Every test here needs a Chrome, so it is
//! `#[ignore]`d and run by `scripts/gate-ui`. Loopback only, ephemeral ports (never 8080); "foreign" is a
//! stand-in listener on `127.0.0.2`, never a real address.

#![expect(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "each test binary uses some of these helpers; they are not #[test] fns, so clippy.toml's in-test allowances do not reach them"
)]

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use serde_json::{Value, json};
use wardenlens_core::live::ClientClass;
use wardenlens_core::user::Role;
use wardenlens_e2e::error::Error;
use wardenlens_e2e::{
    EventSeed, Fixture, LiveHub, Run, START_GUARD, START_UNIX_MS, Session, Theme, World, dist,
    password, synthetic_bundle,
};

/// Writes `contents` to `path` as an executable (mode 0755) so that a later `execve` of `path` cannot fail with
/// `ETXTBSY` ("Text file busy", `io::ErrorKind::ExecutableFileBusy`) (#697).
///
/// The race it removes: Linux refuses `execve` of an inode that any process holds open for writing. A test
/// binary runs its tests on parallel threads; while one thread has the script open for writing, another
/// thread's `fork` (a `Command` spawn, anywhere in the binary) gives the child a copy of that descriptor,
/// and the copy lives until the child's `exec` closes it (Rust's `std` opens every descriptor `O_CLOEXEC`,
/// which only closes it at that `exec`, not at the `fork`). Closing the file in the writing thread therefore
/// does not help if a sibling's child already holds a copy, and the window is a few hundred microseconds.
///
/// What does NOT fix it (measured in #697: about 5% of exec attempts failed under six threads spawning in a
/// loop): writing under a temporary name, closing, and renaming into place. A rename keeps the inode, and
/// the busy check is on the inode, not on the name, so a leaked copy still blocks the exec.
///
/// What this does: the descriptor open for writing belongs to a short-lived child (`sh -c 'cat > "$1"'`)
/// that is waited for before this function returns. No thread of the test binary ever holds the file open
/// for writing, so no later `fork` of ours can inherit it; the child's own descriptor is gone when it has
/// exited. It prevents `ETXTBSY` from this test binary's own descriptors for every file written through it
/// (0 of 3000 under the same load). It does not cover: a file written by other means (a plain
/// `std::fs::write` of a file that is later executed), a file that is rewritten while it is being executed
/// (the child's `cat >` then fails), or a descriptor opened for writing by an unrelated process.
///
/// Errors: a parent that cannot be created keeps the kind `create_dir_all` reports (the message names the
/// path); a destination that is an existing directory is `IsADirectory`, checked here before the child runs;
/// a failed spawn keeps its kind. Any other failure of the child (permission denied, a full disk, a busy
/// file) is `ErrorKind::Other` whose message holds the path, the exit status and the child's stderr: the
/// child's errno is not recovered.
pub(crate) fn write_executable(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            std::io::Error::new(
                e.kind(),
                format!("creating the parent of {}: {e}", path.display()),
            )
        })?;
    }
    if path.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::IsADirectory,
            format!("writing {}: it is a directory", path.display()),
        ));
    }
    let mut child = Command::new("/bin/sh")
        .args([
            "-c",
            r#"cat > "$1" && chmod 755 -- "$1""#,
            "write_executable",
        ])
        .arg(path)
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            std::io::Error::new(
                e.kind(),
                format!("spawning sh to write {}: {e}", path.display()),
            )
        })?;
    let fed = child
        .stdin
        .take()
        .map_or(Ok(()), |mut stdin| stdin.write_all(contents));
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err(std::io::Error::other(format!(
            "writing {} failed: {}: {}",
            path.display(),
            out.status,
            String::from_utf8_lossy(&out.stderr)
        )));
    }
    fed
}

/// [`write_executable`] with the text of a script.
pub(crate) fn write_script(path: &Path, text: &str) -> std::io::Result<()> {
    write_executable(path, text.as_bytes())
}

/// Copies `from` to `to` as an executable (mode 0755) in a child, for the same reason as
/// [`write_executable`]: `std::fs::copy` holds a write descriptor on the destination inside this process.
///
/// Errors: a missing source is `NotFound` and a destination that is an existing directory is `IsADirectory`
/// (both checked here before the child runs, and `cp -T` would refuse the directory anyway instead of copying
/// into it); a failed spawn keeps its kind; any other failure of the child is `ErrorKind::Other` with the
/// paths, the exit status and the child's stderr.
pub(crate) fn copy_executable(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Err(e) = std::fs::metadata(from) {
        return Err(std::io::Error::new(
            e.kind(),
            format!(
                "copying {} to {}: source: {e}",
                from.display(),
                to.display()
            ),
        ));
    }
    if to.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::IsADirectory,
            format!("copying to {}: it is a directory", to.display()),
        ));
    }
    let out = Command::new("/bin/sh")
        .args([
            "-c",
            r#"cp -T -- "$1" "$2" && chmod 755 -- "$2""#,
            "copy_executable",
        ])
        .arg(from)
        .arg(to)
        .output()
        .map_err(|e| {
            std::io::Error::new(
                e.kind(),
                format!("spawning sh to copy {}: {e}", from.display()),
            )
        })?;
    if out.status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "copying {} to {} failed: {}: {}",
            from.display(),
            to.display(),
            out.status,
            String::from_utf8_lossy(&out.stderr)
        )))
    }
}

/// `cmd.output()` for a command that runs a script the test wrote: a failure to start it panics naming the
/// `io::ErrorKind` (an `ExecutableFileBusy` is then recognisable at a glance) and the program.
pub(crate) fn run_output(cmd: &mut Command) -> Output {
    match cmd.output() {
        Ok(out) => out,
        Err(e) => panic!(
            "starting {} failed: kind {:?}: {e}",
            cmd.get_program().display(),
            e.kind()
        ),
    }
}

/// The per-test hang guard (TEST-5 (a)): 60 s for the test itself, and what a start of Chrome may take before it fails with its
/// own error (#898). It wraps the whole test, so it also bounds the wait for a
/// browser permit (at most `E2E_BROWSERS` run at once; the tests are short, so queueing is a few seconds).
/// A test that needs the guard to start only after the permit is taken uses `BrowserPermit::acquire`
/// first and `Fixture::start_with_permit` inside the guard.
pub(crate) const GUARD: Duration = START_GUARD.saturating_add(Duration::from_secs(60));

/// The one stylesheet of every planted page: `.hit` gives a click target a fixed size, so a click does not
/// depend on the width of a text run. The production CSP refuses `style=` attributes, so the size comes from
/// a linked stylesheet.
const CSS: &str = ".hit { display: block; width: 120px; height: 40px; }";

/// A page: `body` as the document body, and `script` as the one script it loads (so the production CSP,
/// `script-src 'self'`, admits it), with the stylesheet [`CSS`]. The router serves it with the real
/// headers.
pub(crate) fn page(body: &str, script: &str) -> wardenlens_api::UiAssets {
    page_with_css(body, script, CSS)
}

/// [`page`] with the stylesheet `css` instead of [`CSS`] (the production CSP refuses a `style` element and a
/// `style` attribute, so a page that needs a rule links it).
pub(crate) fn page_with_css(body: &str, script: &str, css: &str) -> wardenlens_api::UiAssets {
    synthetic_bundle(
        |paths| {
            format!(
                "<!doctype html><html><head><meta charset=\"utf-8\"><title>planted</title><link rel=\"stylesheet\" href=\"{}\"></head><body>{body}<script src=\"{}\"></script></body></html>",
                paths[1], paths[0]
            )
        },
        &[
            ("planted", "js", script.as_bytes()),
            ("planted", "css", css.as_bytes()),
        ],
    )
    .unwrap()
}

/// A fixture serving `page(body, script)` over a world with one synthetic user.
pub(crate) async fn fixture(body: &str, script: &str) -> Fixture {
    let world = World::new()
        .with_user("viewer-1", wardenlens_core::user::Role::Viewer)
        .unwrap();
    Fixture::start(world, page(body, script)).await.unwrap()
}

/// A fixture serving `page_with_css(body, script, css)` over a world with one synthetic user.
pub(crate) async fn fixture_with_css(body: &str, script: &str, css: &str) -> Fixture {
    let world = World::new()
        .with_user("viewer-1", wardenlens_core::user::Role::Viewer)
        .unwrap();
    Fixture::start(world, page_with_css(body, script, css))
        .await
        .unwrap()
}

/// The parent environment of the process reduced to the three variables the launch reads, plus `extra`.
pub(crate) fn parent_env(extra: &[(&str, &str)]) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for key in ["PATH", "WARDENLENS_CHROME", "TMPDIR"] {
        if let Some(v) = std::env::var_os(key) {
            env.insert(key.to_owned(), v.to_string_lossy().into_owned());
        }
    }
    for (k, v) in extra {
        env.insert((*k).to_owned(), (*v).to_owned());
    }
    env
}

/// Evaluates `expression` and waits for the promise it returns (`awaitPromise`), returning its value.
///
/// If the connection is gone (Chrome was **killed on purpose** because a refused target could not be held
/// inert, round 5) the page cannot answer: the result is `null`, and what the test asserts on is then what
/// the end-of-test check returns, not the page's value.
pub(crate) async fn evaluate_promise(session: &Session, expression: &str) -> Value {
    let result = match session
        .send(
            "Runtime.evaluate",
            json!({ "expression": expression, "awaitPromise": true, "returnByValue": true }),
        )
        .await
    {
        Ok(r) => r,
        Err(Error::Closed(_)) => return Value::Null,
        Err(e) => panic!("{expression:?} failed: {e}"),
    };
    assert!(
        result.get("exceptionDetails").is_none(),
        "{expression:?} threw: {result}"
    );
    result["result"]["value"].clone()
}

/// The page's `window.__done` promise: every planted script resolves it when its behaviour has played out
/// (a socket closed, a rejection settled), so no test sleeps.
pub(crate) async fn done(session: &Session) -> Value {
    evaluate_promise(session, "window.__done").await
}

/// Left-clicks the centre of the element `selector` with real input events (`Input.dispatchMouseEvent`),
/// so the click carries a user gesture. A click that opens a popup whose layers cannot be enabled never
/// returns (the opener waits for the popup, which is closed, not resumed); the failure then names what the
/// layers recorded, instead of leaving only a timeout.
pub(crate) async fn click(session: &Session, layers: &wardenlens_e2e::Layers, selector: &str) {
    let rect = session
        .evaluate(&format!(
            "(() => {{ const r = document.querySelector({selector:?}).getBoundingClientRect(); return [r.x + r.width / 2, r.y + r.height / 2]; }})()"
        ))
        .await
        .unwrap();
    let (x, y) = (rect[0].as_f64().unwrap(), rect[1].as_f64().unwrap());
    for kind in ["mouseMoved", "mousePressed", "mouseReleased"] {
        if let Err(e) = session
            .send(
                "Input.dispatchMouseEvent",
                json!({ "type": kind, "x": x, "y": y, "button": "left", "clickCount": 1 }),
            )
            .await
        {
            panic!(
                "{kind} failed: {e}; the layers recorded: {:?}",
                layers.report().entries()
            );
        }
    }
}

/// The failure message of an end-of-test check that must have failed.
pub(crate) fn failure(result: Result<(), Error>) -> String {
    match result {
        Err(e) => e.to_string(),
        Ok(()) => panic!("the test passed, but the layers must have failed it"),
    }
}

/// Asserts that every case of `r` named in `cases` was rejected by the wrapper with a `TypeError`.
pub(crate) fn assert_rejected(r: &serde_json::Value, cases: &[&str]) {
    for case in cases {
        let got = r[*case].as_str().unwrap();
        assert!(
            got.starts_with("TypeError: wl: "),
            "{case} was not rejected by the wrapper: {got}"
        );
    }
}

/// `<link rel=preconnect|dns-prefetch|prefetch|preload|modulepreload|prerender>` to another loopback port is
/// speculative network that interception, the CSP and `webSocketCreated` do not see. The reporter fails the
/// test for every such link outside the page's origin, however it gets into the document, and the profile's
/// network prediction is off (ADR 0011 M34), so the listeners get no connection and no byte (an `https`
/// preconnect would send a TLS `ClientHello`). Checked after Chrome is gone.
pub(crate) async fn assert_speculative_links_fail_and_reach_nobody(markup: bool) {
    use std::fmt::Write as _;
    use std::net::Ipv4Addr;
    use wardenlens_e2e::listeners::TcpRecorder;
    let http = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let https = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let (hp, sp) = (http.port().unwrap(), https.port().unwrap());
    let rels = [
        "preconnect",
        "dns-prefetch",
        "prefetch",
        "preload",
        "modulepreload",
        "prerender",
    ];
    let (body, script) = if markup {
        let links = rels.iter().fold(String::new(), |mut acc, rel| {
            write!(acc, "<link rel=\"{rel}\" href=\"http://127.0.0.1:{hp}/{rel}\"><link rel=\"{rel}\" href=\"https://127.0.0.1:{sp}/{rel}\">").unwrap();
            acc
        });
        (links, "window.__done = Promise.resolve(1);".to_owned())
    } else {
        let pairs = rels.iter().fold(String::new(), |mut acc, rel| {
            write!(acc, "['{rel}', 'http://127.0.0.1:{hp}/{rel}'], ['{rel}', 'https://127.0.0.1:{sp}/{rel}'],").unwrap();
            acc
        });
        // The same through the setters on a link that is already in the document, and `setAttribute`.
        let js = format!(
            "for (const [rel, href] of [{pairs}]) {{ const l = document.createElement('link'); l.rel = rel; l.href = href; document.head.append(l); }}\nconst m = document.createElement('link'); document.head.append(m); m.setAttribute('rel', 'preconnect'); m.href = 'https://127.0.0.1:{sp}/m';\nwindow.__done = Promise.resolve(1);"
        );
        (String::new(), js)
    };
    tokio::time::timeout(GUARD, async {
        let f = fixture(&body, &script).await;
        f.open("/").await.unwrap();
        done(&f.page()).await;
        let msg = failure(f.finish().await);
        for rel in rels {
            assert!(
                msg.contains(&format!(
                    "speculative link rel={rel} to http://127.0.0.1:{hp}/{rel}"
                )),
                "{rel}: {msg}"
            );
            assert!(
                msg.contains(&format!(
                    "speculative link rel={rel} to https://127.0.0.1:{sp}/{rel}"
                )),
                "{rel}: {msg}"
            );
        }
        for recorder in [&http, &https] {
            assert_eq!(
                recorder.connections(),
                0,
                "a speculative connection was opened: {msg}"
            );
            assert_eq!(
                recorder.requests(),
                0,
                "bytes reached a speculative target: {msg}"
            );
        }
    })
    .await
    .unwrap();
}

/// Teardown escape (security round 2, redesigned in round 5): a `fetch(..., {keepalive: true})` or a beacon
/// fired by a `visibilitychange`, `pagehide`, `unload` or `beforeunload` handler while the browser is
/// closed was continued by Chrome after the sessions were gone and reached another loopback port (4 of 4
/// runs, ADR 0011 M36). Round 3 navigated the page to `about:blank` first so that `Fetch` failed the request;
/// that navigation released paused workers, so round 5 **removed it**: the end of a test is the fence and a
/// SIGKILL, which runs no handler. The handlers never run, **no request is made** (so none is recorded: the
/// check passes), and the listener gets no connection and no byte.
pub(crate) async fn assert_unload_requests_are_never_made(handler: &str, expect_name: &str) {
    assert_unload_requests_are_never_made_with(handler, expect_name, false).await;
}

/// [`assert_unload_requests_are_never_made`], optionally after a real click on a button (a user gesture,
/// which Chrome needs before it would show a `beforeunload` dialog): there is no dialog now either.
pub(crate) async fn assert_unload_requests_are_never_made_with(
    handler: &str,
    expect_name: &str,
    gesture: bool,
) {
    use std::net::Ipv4Addr;
    use wardenlens_e2e::listeners::{PlainPage, TcpRecorder};
    use wardenlens_e2e::{Browser, BrowserPermit};
    let other = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let url = format!("http://127.0.0.1:{}/{expect_name}", other.port().unwrap());
    let button = if gesture {
        "<button id=\"g\" style=\"width:100px;height:40px\">x</button>"
    } else {
        ""
    };
    let html = format!(
        "<!doctype html><title>plain</title>{button}<script>{handler}</script><script>window.__done = Promise.resolve('ok');</script>"
    )
    .replace("URL", &url);
    tokio::time::timeout(GUARD, async {
        let permit = BrowserPermit::acquire().await.unwrap();
        let plain = PlainPage::start(&html).await.unwrap();
        let browser = Browser::launch(permit).await.unwrap();
        browser.layers().allow_origin_port(plain.port());
        browser.page().navigate(&plain.url()).await.unwrap();
        assert_eq!(done(&browser.page()).await, "ok");
        if gesture {
            click(&browser.page(), browser.layers(), "#g").await;
        }
        let verdict = browser.check_layers().await;
        browser.teardown().await.unwrap();
        // Nothing was made, so nothing is recorded: the handlers never ran.
        verdict.unwrap();
        assert_eq!(other.connections(), 0, "a connection was opened at the end");
        assert_eq!(other.requests(), 0, "bytes reached the listener at the end");
    })
    .await
    .unwrap();
}

/// The JavaScript that reads where the buffered media of a `<video>` ends (`-1` when nothing is buffered).
const MEDIA_END: &str =
    "const mediaEnd = (e) => (e.buffered.length > 0 ? e.buffered.end(e.buffered.length - 1) : -1);";

/// The JavaScript that tracks, on the element itself (`__wl`), how much media was **played** since its last seek: every
/// presented frame (`requestVideoFrameCallback`) with no seek since the previous one adds the media time between them
/// (under half a second, so a jump is not counted), and a `seeking` event resets it to zero. Installed once per element, by
/// the first mark that sees it.
const TRACK: &str = "const track = (e) => { if (e.__wl === undefined) { const s = { played: 0, prev: null }; e.__wl = s; e.addEventListener('seeking', () => { s.prev = null; s.played = 0; }); const tick = (_n, m) => { if (!e.seeking && s.prev !== null && m.mediaTime > s.prev && m.mediaTime - s.prev < 0.5) { s.played += m.mediaTime - s.prev; } s.prev = m.mediaTime; e.requestVideoFrameCallback(tick); }; e.requestVideoFrameCallback(tick); } return e.__wl; };";

/// The evidence that the pictures at `selector` really play (task #637, ADR 0011 risk 12): **new media arrived and the
/// playhead went through it by playing**. [`media_mark`] records where each picture's buffered media ends (and starts the
/// per-element tracker of [`TRACK`]); [`media_moved`] holds once every one of them (at least `min`, none paused or seeking)
/// has buffered more than half a second beyond that mark, its `currentTime` has passed the mark, **and it has played
/// frames since its last seek** (at least 50 ms of media time between presented frames with no seek in between).
///
/// What it refuses: a stalled stream (its buffer does not grow, and the player's live-edge tick re-seeks a playhead stuck
/// at the end of the media; each seek re-decodes a frame, so `getVideoPlaybackQuality().totalVideoFrames` rises on a stall and
/// proves nothing), and a picture whose own clock is stopped while the stream keeps coming (its playhead only hops to the
/// live edge by seeks, and nothing plays after the hop). Seeks themselves are **not** refused: on the endless hub the player
/// hugs the live edge and re-seeks every few hundred milliseconds even while it plays (measured, ADR 0011 M46), so "no seek
/// since the mark" can never hold there. Returns the buffered ends.
pub(crate) fn media_mark(selector: &str) -> String {
    format!(
        "(() => {{ {MEDIA_END} {TRACK} const v = [...document.querySelectorAll({selector:?})]; v.forEach(track); window.__media = v.map(mediaEnd); return window.__media; }})()"
    )
}

/// See [`media_mark`]: the condition that holds once the pictures at `selector` (at least `min` of them) moved on past the
/// last mark and played since their last seek.
pub(crate) fn media_moved(selector: &str, min: usize) -> String {
    format!(
        "(() => {{ {MEDIA_END} const v = [...document.querySelectorAll({selector:?})]; const m = window.__media || []; return v.length >= {min} && v.length === m.length && v.every((e, i) => m[i] >= 0 && e.__wl !== undefined && e.__wl.played >= 0.05 && !e.paused && !e.seeking && e.readyState >= 2 && mediaEnd(e) > m[i] + 0.5 && e.currentTime > m[i]); }})()"
    )
}

/// What [`media_moved`] looks at, for a failure message and for a stalled-stream test: per picture its buffered end, its
/// playhead, whether it is paused, and Chrome's frame counter (shown only: it is not evidence).
pub(crate) fn media_state(selector: &str) -> String {
    format!(
        "(() => {{ {MEDIA_END} return [...document.querySelectorAll({selector:?})].map((e) => ({{ end: mediaEnd(e), t: e.currentTime, paused: e.paused, frames: e.getVideoPlaybackQuality().totalVideoFrames }})); }})()"
    )
}

/// The condition that holds once at least `min` pictures at `selector` have something buffered (and none is empty). A mark
/// taken before that is `-1` for the empty picture, and [`media_moved`] refuses such a mark.
pub(crate) fn media_buffered(selector: &str, min: usize) -> String {
    format!(
        "(() => {{ const v = [...document.querySelectorAll({selector:?})]; return v.length >= {min} && v.every((e) => e.buffered.length > 0); }})()"
    )
}

/// Marks the pictures at `selector` and waits until they moved on (see [`media_mark`]). It first waits until every picture
/// has something buffered, so the mark is never `-1`.
///
/// # Errors
///
/// [`Error::WaitTimeout`] when they do not move on within the harness's 20 s guard (a stalled stream, or a picture that
/// does not play).
pub(crate) async fn media_advance(
    session: &Session,
    selector: &str,
    min: usize,
) -> Result<(), Error> {
    session.wait_for(&media_buffered(selector, min)).await?;
    session.evaluate(&media_mark(selector)).await?;
    session.wait_for(&media_moved(selector, min)).await
}

/// One shot of pictures that must be playing: wait until they moved on, **take the mark**, run `shot`, then wait until they
/// moved on past that same mark, so a stream that stopped by the end of the shot fails. Returns what `shot` returned.
///
/// # Errors
///
/// The error of the waits or of `shot`.
pub(crate) async fn shoot_playing<T>(
    session: &Session,
    selector: &str,
    min: usize,
    shot: impl Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    media_advance(session, selector, min).await?;
    session.evaluate(&media_mark(selector)).await?;
    let taken = shot.await?;
    session.wait_for(&media_moved(selector, min)).await?;
    Ok(taken)
}

// The live-grid helpers of the keyboard-pin tests (#619, #706, #734): a signed-in live page of the three-camera world, keys
// through CDP, the focused tile. Shared by `keyboard_pin_706` and `adv_706_r1`.

pub(crate) const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";

pub(crate) const PAGE: &str = "document.getElementById('live-page')";

pub(crate) const MIN: i64 = 60_000;

pub(crate) const T0: i64 = START_UNIX_MS;

pub(crate) const ACTIVE: &str = "(() => { const a = document.activeElement; return a?.closest?.('.live-tile')?.dataset.cameraId ?? (a?.id || a?.tagName); })()";

/// Tiles in visual order (by `data-position`).
pub(crate) const VISUAL: &str = "[...document.querySelectorAll('.live-tile')].sort((a, b) => Number(a.dataset.position) - Number(b.dataset.position)).map((t) => t.dataset.cameraId)";

pub(crate) fn three_world() -> World {
    let run = Run {
        ago_ms: 10 * MIN,
        segments: 30,
    };
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera_and_sub("cam-sub", "Front door")
        .unwrap()
        .with_camera("cam-main", "Garage")
        .unwrap()
        .with_camera("cam-yard", "Back yard")
        .unwrap()
        .with_recordings("cam-main", &[run])
        .unwrap()
        .with_recordings("cam-yard", &[run])
        .unwrap()
        .with_events()
}

pub(crate) fn open_motion(f: &Fixture, eid: u64, camera: &str) {
    f.world()
        .open_event(&EventSeed {
            id: eid,
            camera,
            kind: "motion",
            started_at_ms: T0 - MIN,
            ended_at_ms: None,
        })
        .unwrap();
}

pub(crate) async fn sign_in(f: &Fixture) {
    f.open("/login").await.unwrap();
    f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
    let body = json!({ "username": "viewer-1", "password": password() }).to_string();
    let status = f
        .page()
        .evaluate_awaited(&format!(
            "fetch('/api/v1/session', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {body:?} }}).then((r) => r.text().then(() => r.status))"
        ))
        .await
        .unwrap();
    assert_eq!(status, 200, "the login");
}

pub(crate) async fn open_live(f: &Fixture, width: u32, n: usize) {
    // Headless Chrome gives the page no system focus, and then `focus()` fires no focus events; emulate a focused window.
    f.page()
        .send(
            "Emulation.setFocusEmulationEnabled",
            json!({ "enabled": true }),
        )
        .await
        .unwrap();
    f.open("/live").await.unwrap();
    f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
    f.set_view(width, Theme::Light).await.unwrap();
    f.wait_for(&format!("{PAGE}?.dataset.motionFeed === 'synced'"))
        .await
        .unwrap();
    f.wait_for(&format!(
        "(() => {{ const g = document.getElementById('live-grid'); return !!g && innerWidth === {width} && g.dataset.total === '{n}' && document.querySelectorAll('.live-tile').length === Number(g.dataset.visible); }})()"
    ))
    .await
    .unwrap();
    f.page()
        .evaluate(
            "(() => { const g = document.getElementById('live-grid'); for (const [id, where] of [['before', 'beforebegin'], ['after', 'afterend']]) { const b = document.createElement('button'); b.id = id; b.textContent = id; g.insertAdjacentElement(where, b); } return true; })()",
        )
        .await
        .unwrap();
}

/// CDP modifiers: Alt 1, Ctrl 2, Meta 4, Shift 8.
pub(crate) async fn press_mod(page: &Session, key: &str, vk: u32, modifiers: u32) {
    for kind in ["rawKeyDown", "keyUp"] {
        page.send(
            "Input.dispatchKeyEvent",
            json!({ "type": kind, "key": key, "code": key, "windowsVirtualKeyCode": vk, "modifiers": modifiers }),
        )
        .await
        .unwrap();
    }
}

pub(crate) async fn press(page: &Session, key: &str, vk: u32, shift: bool) {
    press_mod(page, key, vk, if shift { 8 } else { 0 }).await;
}

pub(crate) async fn active(page: &Session) -> Value {
    page.evaluate(ACTIVE).await.unwrap()
}

pub(crate) async fn wait_active(f: &Fixture, expect: &str) {
    f.wait_for(&format!("{ACTIVE} === {}", json!(expect)))
        .await
        .unwrap();
}

pub(crate) async fn focus(f: &Fixture, selector: &str) {
    f.page()
        .evaluate(&format!(
            "document.querySelector({}).focus()",
            json!(selector)
        ))
        .await
        .unwrap();
}

pub(crate) fn link_of(camera: &str) -> String {
    format!(".live-tile[data-camera-id=\"{camera}\"] .tile-open")
}

pub(crate) async fn centre(page: &Session, selector: &str) -> (f64, f64) {
    let at = page
        .evaluate(&format!(
            "(() => {{ const b = document.querySelector({}).getBoundingClientRect(); return [b.left + b.width / 2, b.top + b.height / 2]; }})()",
            json!(selector)
        ))
        .await
        .unwrap();
    (
        at.get(0).and_then(Value::as_f64).unwrap(),
        at.get(1).and_then(Value::as_f64).unwrap(),
    )
}

pub(crate) async fn tiles(page: &Session) -> Value {
    page.evaluate("[...document.querySelectorAll('.live-tile')].map((t) => t.dataset.cameraId)")
        .await
        .unwrap()
}

/// At 360 px (one tile shown) a keyboard user Tabs onto the only tile, then motion on an overflow camera arrives: the pin keeps
/// the focused tile. Returns (the focused, pinned camera, the mover waiting in the overflow).
pub(crate) async fn keyboard_pin_one_tile(f: &Fixture) -> (String, String) {
    open_live(f, 360, 3).await;
    let page = f.page();
    let visible = page
        .evaluate("Number(document.getElementById('live-grid').dataset.visible)")
        .await
        .unwrap();
    assert_eq!(visible, json!(1), "precondition: one tile shown at 360 px");
    let shown = page.evaluate(&format!("{VISUAL}[0]")).await.unwrap();
    let shown = shown.as_str().unwrap().to_owned();
    focus(f, "#before").await;
    press(&page, "Tab", 9, false).await;
    wait_active(f, &shown).await;
    let mover = if shown == "cam-yard" {
        "cam-main"
    } else {
        "cam-yard"
    }
    .to_owned();
    open_motion(f, 7, &mover);
    // Barrier: an older event on the focused camera, sent after the mover's; the socket keeps order.
    f.world()
        .open_event(&EventSeed {
            id: 8,
            camera: &shown,
            kind: "motion",
            started_at_ms: T0 - 5 * MIN,
            ended_at_ms: None,
        })
        .unwrap();
    f.wait_for(&format!(
        "document.querySelector('.live-tile[data-camera-id=\"{shown}\"]')?.dataset.motion === 'active'"
    ))
    .await
    .unwrap();
    assert_eq!(
        active(&page).await,
        json!(shown),
        "precondition: the pin holds"
    );
    (shown, mover)
}

/// Enter on the focused tile link: a key down that carries the text, so the browser activates the link (a click with no
/// pointer behind it).
pub(crate) async fn press_enter(page: &Session) {
    let down = json!({ "type": "keyDown", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13, "text": "\r" });
    let up =
        json!({ "type": "keyUp", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13 });
    for params in [down, up] {
        page.send("Input.dispatchKeyEvent", params).await.unwrap();
    }
}

pub(crate) async fn two_frames(page: &Session) {
    page.evaluate_awaited(
        "new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(true))))",
    )
    .await
    .unwrap();
}

/// Runs `body` against a signed-in live page of the three-camera world, under the hang guard.
pub(crate) async fn with_live(body: impl AsyncFnOnce(&Fixture)) {
    with_live_world(three_world(), body).await;
}

/// [`with_live`] against `world`.
pub(crate) async fn with_live_world(world: World, body: impl AsyncFnOnce(&Fixture)) {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(world, dist::load_default().unwrap(), live)
            .await
            .unwrap();
        f.run(async |f| {
            sign_in(f).await;
            body(f).await;
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A mouse event of `kind` with `button` ("left", "middle", "right") at (x, y).
pub(crate) async fn mouse_at(page: &Session, kind: &str, x: f64, y: f64, button: &str) {
    let buttons = match (kind, button) {
        ("mouseReleased", _) => 0,
        (_, "left") => 1,
        (_, "right") => 2,
        _ => 4,
    };
    page.send(
        "Input.dispatchMouseEvent",
        json!({ "type": kind, "x": x, "y": y, "button": button, "buttons": buttons, "clickCount": 1 }),
    )
    .await
    .unwrap();
}

pub(crate) async fn wait_full(f: &Fixture, camera: &str) {
    f.wait_for(&format!(
        "location.pathname === {} && !!document.getElementById('live-full')",
        json!(format!("/live/{camera}"))
    ))
    .await
    .unwrap();
}

pub(crate) async fn wait_closed(f: &Fixture) {
    f.wait_for("location.pathname === '/live' && !document.getElementById('live-full')")
        .await
        .unwrap();
}

/// Moves the page clock to `ms` (backwards as well, which `Fixture::advance` never does: a wall clock stepped back by NTP or a
/// user), and waits for the page's motion clock to read exactly that instant.
pub(crate) async fn set_page_clock(f: &Fixture, ms: i64) {
    f.page()
        .evaluate(&format!(
            "globalThis[Symbol.for('wardenlens.clock.set')]({ms}); true"
        ))
        .await
        .unwrap();
    f.wait_for(&format!("Number({PAGE}?.dataset.motionNow) === {ms}"))
        .await
        .unwrap();
}

pub(crate) async fn advance_and_tick(f: &Fixture, by: Duration) {
    f.advance(by).await.unwrap();
    let now = f
        .page()
        .evaluate("Date.now()")
        .await
        .unwrap()
        .as_i64()
        .unwrap();
    f.wait_for(&format!("Number({PAGE}?.dataset.motionNow) >= {now}"))
        .await
        .unwrap();
}

pub(crate) async fn now(page: &Session) -> i64 {
    page.evaluate("Date.now()").await.unwrap().as_i64().unwrap()
}

pub(crate) async fn wait_first_tile(f: &Fixture, camera: &str, why: &str) {
    f.wait_for(&format!(
        "document.querySelector('.live-tile')?.dataset.cameraId === {}",
        json!(camera)
    ))
    .await
    .unwrap_or_else(|e| panic!("{why}: {camera} never shown: {e}"));
}

/// Records every `.live-tile` added to or removed from the grid, by camera, in `window.__tiles`.
pub(crate) async fn watch_tiles(page: &Session) {
    page.evaluate(
        "(() => { window.__tiles = []; const g = document.getElementById('live-grid'); new MutationObserver((ms) => { for (const m of ms) { for (const n of m.addedNodes) { const t = n.closest?.('.live-tile') ?? n.querySelector?.('.live-tile'); if (t) window.__tiles.push(['+', t.dataset.cameraId]); } for (const n of m.removedNodes) { const t = n.matches?.('.live-tile') ? n : n.querySelector?.('.live-tile'); if (t) window.__tiles.push(['-', t.dataset.cameraId]); } } }).observe(g, { childList: true, subtree: true }); return true; })()",
    )
    .await
    .unwrap();
}
