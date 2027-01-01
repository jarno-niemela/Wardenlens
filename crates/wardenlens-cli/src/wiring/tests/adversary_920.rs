//! The change of a mask over HTTP, through the whole service, its index and a restart (#920).

use serde_json::{Value, json};
use wardenlens_core::user::Role;
use wardenlens_index::CameraRecord;

use super::*;

const PATH: &str = "/api/v1/cameras/cam-ok/motion-mask";

/// `method` on the mask with this token; the status and the body.
async fn ask(svc: &Running_, token: &str, method: &str, body: &Value) -> (u16, Value) {
    let body = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    let request = format!(
        "{method} {PATH} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(svc.addr).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await.unwrap();
    let text = String::from_utf8_lossy(&answer).into_owned();
    let status = text.split(' ').nth(1).unwrap().parse().unwrap();
    let body = text.split_once("\r\n\r\n").map_or("", |(_, body)| body);
    (status, serde_json::from_str(body).unwrap_or_default())
}

/// The mask as soon as it is known what is stored.
async fn known(svc: &Running_, token: &str) -> Value {
    let read = async {
        loop {
            let (status, view) = ask(svc, token, "GET", &Value::Null).await;
            assert_eq!(status, 200, "{view}");
            if view["state"] != "loading" {
                return view;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_mins(1), read)
        .await
        .expect("a hang guard")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_put_is_stored_by_the_whole_service_and_is_there_after_a_restart() {
    let site = Site::new();
    let admin = Token::generate().unwrap();
    let mut index = Index::open(site.config.database_path()).unwrap();
    index
        .insert_token(&NewToken {
            id: *admin.id(),
            digest: admin.secret().digest(),
            name: TokenName::new("admin").unwrap(),
            created_at: UnixMs::new(1_700_000_000_000).unwrap(),
            role: Role::Admin,
        })
        .unwrap();
    let id = CameraId::new("cam-ok").unwrap();
    let path = |text| RtspPath::new(text).unwrap();
    let record = CameraRecord::new(
        id.clone(),
        ModelRef::new("acme", "c1").unwrap(),
        NonZeroU16::new(554).unwrap(),
        StreamSet::new(path("/one"), None),
    );
    let now = UnixMs::new(1_700_000_000_000).unwrap();
    index.upsert_camera(&record, &[], now).unwrap();
    let of = index.get_camera(&id, &[]).unwrap().unwrap().registration();
    drop(index);
    let admin = admin.expose();

    let mut stored = Value::Null;
    for run in 0..2 {
        let (_frames, source) = mpsc::unbounded_channel();
        let input = CameraInput {
            registration: Some(of.clone()),
            camera: camera("cam-ok", "192.0.2.10"),
            source: Fake::Live(Some(source)),
            sub: None,
        };
        let svc = site.start(vec![input], quick()).await;
        let page = known(&svc, &admin).await;
        assert_eq!(
            (&page["state"], &page["cause"]),
            (&json!("not_analysed"), &json!("disabled"))
        );
        if run == 0 {
            let edit = json!({
                "revision": page["revision"], "read_in_block": page["read_in_block"], "filter": false,
                "added": [[31, 23]], "removed": [[0, 0]], "locked": [[5, 6], [6, 6]],
                "not_watched": [[9, 20], [10, 20]],
            });
            let (status, _) = ask(&svc, &svc.token, "PUT", &edit).await;
            assert_eq!(status, 403, "a viewer");
            assert_eq!(known(&svc, &admin).await["revision"], page["revision"]);
            let (status, view) = ask(&svc, &admin, "PUT", &edit).await;
            assert_eq!(status, 200, "{view}");
            for field in ["filter", "added", "removed", "locked", "not_watched"] {
                assert_eq!(view[field], edit[field], "{field}");
            }
            assert_ne!(view["revision"], page["revision"]);
            let (status, error) = ask(&svc, &admin, "PUT", &edit).await;
            assert_eq!(status, 409, "{error}");
            stored = view;
        } else {
            for field in [
                "filter",
                "added",
                "removed",
                "locked",
                "not_watched",
                "revision",
            ] {
                assert_eq!(page[field], stored[field], "{field}");
            }
        }
        svc.shutdown().await.1.unwrap();
    }
}
