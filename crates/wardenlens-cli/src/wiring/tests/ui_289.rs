//! The UI bundle through the real accept loop (#289): `GET /` serves the synthetic bundle, and a
//! refused or missing bundle never stops the API or the recording.

use super::ui::tests::{Capture, INDEX, JS, bundle, js_name};
use super::*;
use std::os::unix::fs::symlink;

/// Tests that read the log hold this: tracing caches per call site whether anyone listens, and
/// two tests that log the same call site concurrently, one with a scoped subscriber and one
/// without, can see each other's cache.
static LOGS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The log lines about the UI bundle only (the other tasks log too).
fn ui_lines(c: &Capture) -> Vec<String> {
    c.text()
        .lines()
        .filter(|l| l.contains("UI bundle") || l.contains("assets_dir"))
        .map(str::to_owned)
        .collect()
}

/// An unauthenticated `GET`: the status, the head and the body bytes.
async fn raw_get(addr: SocketAddr, path: &str) -> (u16, String, Vec<u8>) {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let req = format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
    s.write_all(req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    s.read_to_end(&mut buf).await.unwrap();
    let at = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&buf[..at]).into_owned();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, head, buf[at + 4..].to_vec())
}

async fn started(site: &Site) -> Running_ {
    site.start(
        vec![CameraInput {
            registration: None,
            camera: camera("cam-ok", "192.0.2.10"),
            source: Fake::Fails,
            sub: None,
        }],
        quick(),
    )
    .await
}

#[tokio::test(flavor = "current_thread")]
async fn get_root_returns_the_bundle_index_through_the_accept_loop() {
    let _serial = LOGS.lock().await;
    let capture = Capture::default();
    let _guard = tracing::subscriber::set_default(capture.subscriber());
    let ui = bundle();
    let site = Site::with_ui(Some(ui.path()));
    let svc = started(&site).await;

    let (status, head, body) = raw_get(svc.addr, "/").await;
    assert_eq!(status, 200, "{head}");
    assert_eq!(body, INDEX);
    assert!(
        head.to_lowercase().contains("content-type: text/html"),
        "{head}"
    );
    let (status, head, body) = raw_get(svc.addr, &format!("/assets/{}", js_name())).await;
    assert_eq!(status, 200, "{head}");
    assert_eq!(body, JS);
    // A client route is the index too; an unlisted asset is 404; the API is unchanged.
    assert_eq!(raw_get(svc.addr, "/live").await.2, INDEX);
    assert_eq!(
        raw_get(svc.addr, "/assets/nope-0123456789abcdef.js")
            .await
            .0,
        404
    );
    assert_eq!(raw_get(svc.addr, "/api/v1/health").await.0, 200);
    assert_eq!(raw_get(svc.addr, "/api/v1/storage").await.0, 401);

    let lines = ui_lines(&capture);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains("INFO") && lines[0].contains("files=2"),
        "{lines:?}"
    );
    let (_, result) = svc.shutdown().await;
    result.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn a_symlinked_entry_is_refused_logged_without_the_path_and_the_api_answers() {
    let _serial = LOGS.lock().await;
    let capture = Capture::default();
    let _guard = tracing::subscriber::set_default(capture.subscriber());
    let ui = bundle();
    let elsewhere = tempfile::tempdir().unwrap();
    fs::write(elsewhere.path().join("planted"), JS).unwrap();
    fs::remove_file(ui.path().join(js_name())).unwrap();
    symlink(elsewhere.path().join("planted"), ui.path().join(js_name())).unwrap();
    let site = Site::with_ui(Some(ui.path()));
    let svc = started(&site).await;

    assert_eq!(raw_get(svc.addr, "/api/v1/health").await.0, 200);
    let (status, head, _) = raw_get(svc.addr, "/").await;
    assert_eq!(status, 404, "no UI is served from a refused bundle");
    assert!(
        head.to_lowercase().contains("cache-control: no-store"),
        "{head}"
    );
    // The API with a token still answers.
    assert_eq!(svc.get("/api/v1/storage").await.0, 200);

    let lines = ui_lines(&capture);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains("ERROR") && lines[0].contains("file_unreadable"),
        "{lines:?}"
    );
    let text = capture.text();
    for hidden in [
        elsewhere.path().to_str().unwrap(),
        ui.path().to_str().unwrap(),
        js_name().as_str(),
        "planted",
    ] {
        assert!(!text.contains(hidden), "the log names {hidden}: {text}");
    }
    let (_, result) = svc.shutdown().await;
    result.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn a_dotdot_manifest_entry_is_refused_and_the_api_answers() {
    let _serial = LOGS.lock().await;
    let ui = bundle();
    let mut m: serde_json::Value =
        serde_json::from_slice(&fs::read(ui.path().join("manifest.json")).unwrap()).unwrap();
    m["files"][1]["name"] = serde_json::json!("../app-0123456789abcdef.js");
    fs::write(
        ui.path().join("manifest.json"),
        serde_json::to_vec(&m).unwrap(),
    )
    .unwrap();
    let site = Site::with_ui(Some(ui.path()));
    let svc = started(&site).await;
    assert_eq!(raw_get(svc.addr, "/api/v1/health").await.0, 200);
    assert_eq!(raw_get(svc.addr, "/").await.0, 404);
    let (_, result) = svc.shutdown().await;
    result.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn a_missing_assets_dir_starts_the_service_and_health_answers() {
    let _serial = LOGS.lock().await;
    let parent = tempfile::tempdir().unwrap();
    let site = Site::with_ui(Some(&parent.path().join("absent")));
    let svc = started(&site).await;
    let (status, _, body) = raw_get(svc.addr, "/api/v1/health").await;
    assert_eq!(status, 200);
    assert!(String::from_utf8_lossy(&body).contains("\"ok\""));
    assert_eq!(raw_get(svc.addr, "/").await.0, 404);
    let (_, result) = svc.shutdown().await;
    result.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn recording_continues_when_the_bundle_is_refused() {
    let _serial = LOGS.lock().await;
    let (tx, rx) = mpsc::unbounded_channel();
    let parent = tempfile::tempdir().unwrap();
    let site = Site::with_ui(Some(&parent.path().join("absent")));
    let svc = site
        .start(
            vec![CameraInput {
                registration: None,
                camera: camera("cam-ok", "192.0.2.10"),
                source: Fake::Live(Some(rx)),
                sub: None,
            }],
            quick(),
        )
        .await;
    for f in frames(0, 22, now_ms() - 3_600_000) {
        tx.send(f).unwrap();
    }
    eventually("a segment is listed", || async {
        let (status, body) = svc.get("/api/v1/recordings?camera=cam-ok").await;
        status == 200 && body["segments"].as_array().is_some_and(|s| !s.is_empty())
    })
    .await;
    let (_, result) = svc.shutdown().await;
    result.unwrap();
}

/// A load that never finishes must not delay the stop signal (injected stall, no real mount).
#[tokio::test(flavor = "current_thread")]
async fn a_stalled_bundle_load_does_not_delay_shutdown() {
    let _serial = LOGS.lock().await;
    let site = Site::new();
    let svc = site
        .start(
            vec![CameraInput {
                registration: None,
                camera: camera("cam-ok", "192.0.2.10"),
                source: Fake::Fails,
                sub: None,
            }],
            Tuning {
                stall_ui_load: true,
                ..quick()
            },
        )
        .await;
    // Let the service reach the stalled load: the recorders start first.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (took, result) = svc.shutdown().await;
    assert_eq!(result.unwrap(), Stopped::Clean);
    assert!(took < Duration::from_secs(10), "stopped in {took:?}");
}
