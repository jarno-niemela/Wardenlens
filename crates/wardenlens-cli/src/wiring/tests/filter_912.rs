//! What the filter page asks of the whole service over real HTTP, with the session of a browser (#912): role, CSRF token,
//! conflict, and since when the events are counted.

use serde_json::{Value, json};
use wardenlens_core::time::Clock as _;
use wardenlens_core::user::Role;
use wardenlens_index::CameraRecord;

use super::sessions_447::{PASSWORD, add_user, cookie_pair, login, request};
use super::*;
use crate::wiring::SystemClock;

const PATH: &str = "/api/v1/cameras/cam-ok/motion-mask";

/// A signed-in browser.
struct Browser {
    addr: SocketAddr,
    cookie: String,
    csrf: String,
}

impl Browser {
    async fn new(addr: SocketAddr, user: &str) -> Self {
        let reply = login(addr, user, PASSWORD).await;
        assert_eq!(reply.status, 200);
        let csrf = reply.json()["csrf_token"].as_str().unwrap().to_owned();
        Self {
            addr,
            cookie: cookie_pair(&reply),
            csrf,
        }
    }

    async fn read(&self) -> Value {
        let reply = request(self.addr, "GET", PATH, &[("Cookie", &self.cookie)], "").await;
        assert_eq!(reply.status, 200);
        reply.json()
    }

    async fn write(&self, csrf: Option<&str>, body: &Value) -> (u16, Value) {
        let origin = format!("http://{}", self.addr);
        let mut headers = vec![
            ("Cookie", self.cookie.as_str()),
            ("Origin", &origin),
            ("Content-Type", "application/json"),
        ];
        headers.extend(csrf.map(|token| ("X-Wardenlens-Csrf", token)));
        let reply = request(self.addr, "PUT", PATH, &headers, &body.to_string()).await;
        (reply.status, reply.json())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_switch_of_the_page_needs_an_admin_the_token_and_the_newest_revision() {
    let site = Site::new();
    add_user(&site, "admin-1", Role::Admin);
    add_user(&site, "viewer-1", Role::Viewer);
    let mut index = Index::open(site.config.database_path()).unwrap();
    let id = CameraId::new("cam-ok").unwrap();
    let record = CameraRecord::new(
        id.clone(),
        ModelRef::new("acme", "c1").unwrap(),
        NonZeroU16::new(554).unwrap(),
        StreamSet::new(RtspPath::new("/one").unwrap(), None),
    );
    let now = UnixMs::new(1_700_000_000_000).unwrap();
    index.upsert_camera(&record, &[], now).unwrap();
    let of = index.get_camera(&id, &[]).unwrap().unwrap().registration();
    drop(index);
    let (_frames, source) = mpsc::unbounded_channel();
    let input = CameraInput {
        registration: Some(of),
        camera: camera("cam-ok", "192.0.2.10"),
        source: Fake::Live(Some(source)),
        sub: None,
    };
    let before = SystemClock.now().as_unix_millis();
    let svc = site.start(vec![input], quick()).await;
    let admin = Browser::new(svc.addr, "admin-1").await;
    let viewer = Browser::new(svc.addr, "viewer-1").await;

    let known = async {
        loop {
            let page = admin.read().await;
            if page["state"] != "loading" {
                return page;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let page = tokio::time::timeout(Duration::from_mins(1), known)
        .await
        .expect("a hang guard");
    let after = SystemClock.now().as_unix_millis();
    let since = page["counts"]["since"].as_i64().unwrap();
    assert!(
        (before..=after).contains(&since),
        "{before} {since} {after}"
    );
    assert_eq!(viewer.read().await, page, "a viewer reads the same");

    let edit = json!({
        "revision": page["revision"], "read_in_block": page["read_in_block"], "filter": false,
        "added": page["added"], "removed": page["removed"], "locked": page["locked"],
        "not_watched": page["not_watched"],
    });
    let refusals = [
        (viewer.write(Some(&viewer.csrf), &edit).await, "forbidden"),
        (admin.write(None, &edit).await, "csrf_failed"),
        (admin.write(Some(&viewer.csrf), &edit).await, "csrf_failed"),
    ];
    for ((status, error), code) in refusals {
        assert_eq!((status, &error["error"]), (403, &json!(code)), "{error}");
    }
    assert_eq!(admin.read().await, page, "nothing has changed");

    let (status, view) = admin.write(Some(&admin.csrf), &edit).await;
    assert_eq!((status, &view["filter"]), (200, &json!(false)), "{view}");
    let (status, error) = admin.write(Some(&admin.csrf), &edit).await;
    assert_eq!(
        (status, &error["error"]),
        (409, &json!("outdated")),
        "{error}"
    );
    svc.shutdown().await.1.unwrap();
}
