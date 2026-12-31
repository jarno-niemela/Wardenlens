//! "Not a false alarm" over the whole service and the real index (ticket #841): the route reaches the store, every socket is told,
//! and the event stays shown after a reload, a restart and the deletion of the older false alarms.

use wardenlens_core::events::{
    Change, EndReason, Event, EventEnd, EventId, EventKind, EventParts, EventSource, EventSources,
    FilterReason, Transition, Verdict,
};
use wardenlens_ingest::InstantClock;

use super::super::events::{EventInput, EventInputs};
use super::events_315::{Scripted, Ws, start_events};
use super::*;

/// Closed `motion` events of one second, a minute apart from `start` on.
fn store(site: &Site, start: i64, events: impl IntoIterator<Item = (u64, Verdict)>) {
    let batch: Vec<Transition> = (0..)
        .zip(events)
        .map(|(n, (id, verdict))| {
            let at = |ms: i64| UnixMs::new(start + n * 60_000 + ms).unwrap();
            let event = Event::new(EventParts {
                id: EventId::new(id).unwrap(),
                camera: CameraId::new("cam-ev").unwrap(),
                kind: EventKind::Motion,
                sources: EventSources::of(EventSource::Onvif),
                started_at: at(0),
                end: EventEnd::Closed {
                    at: at(1_000),
                    reason: EndReason::Stopped,
                },
                updated_at: at(1_000),
                verdict,
            });
            Transition {
                seq: id,
                change: Change::Closed,
                event: event.unwrap(),
            }
        })
        .collect();
    let mut index = Index::open(site.config.database_path()).unwrap();
    index.apply_events(&batch).unwrap();
}

/// A token of an admin; the one of the site is a viewer's.
fn admin(site: &Site) -> String {
    let token = Token::generate().unwrap();
    let mut index = Index::open(site.config.database_path()).unwrap();
    index
        .insert_token(&NewToken {
            id: *token.id(),
            digest: token.secret().digest(),
            name: TokenName::new("admin").unwrap(),
            created_at: UnixMs::new(1_700_000_000_000).unwrap(),
            role: wardenlens_core::user::Role::Admin,
        })
        .unwrap();
    token.expose()
}

/// The status and the body.
async fn not_a_false_alarm(svc: &Running_, token: &str, id: u64) -> (u16, String) {
    let mut s = TcpStream::connect(svc.addr).await.unwrap();
    let body = r#"{"verdict":"real"}"#;
    let request = format!(
        "POST /api/v1/events/{id}/verdict HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {token}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    s.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    s.read_to_string(&mut answer).await.unwrap();
    let status = answer.split(' ').nth(1).unwrap().parse().unwrap();
    let body = answer.split_once("\r\n\r\n").unwrap().1.to_owned();
    (status, body)
}

async fn start(site: &Site) -> Running_ {
    let none = EventInputs::new(InstantClock::new(), Vec::<EventInput<Scripted>>::new());
    let svc = start_events(site, Vec::new(), none).await;
    eventually("the service answers", || async {
        svc.get("/api/v1/events?limit=1").await.0 == 200
    })
    .await;
    svc
}

async fn listed(svc: &Running_, show: &str) -> Vec<u64> {
    let (status, body) = svc.get(&format!("/api/v1/events?show={show}")).await;
    assert_eq!(status, 200);
    let events = body["events"].as_array().unwrap();
    events.iter().map(|e| e["id"].as_u64().unwrap()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_correction_reaches_every_socket_and_outlives_a_restart_and_the_deletion_of_older_ones() {
    let site = Site::new();
    let admin = admin(&site);
    let streak = Verdict::Filtered(FilterReason::Streak);
    let start_ms = now_ms() - 24 * 3_600_000;
    // As many false alarms as are kept, and one much later: a start shows the last again, because nobody watched to its end.
    store(&site, start_ms, (1..=20).map(|id| (id, streak)));
    store(&site, start_ms + 3_600_000, [(21, streak)]);

    let svc = start(&site).await;
    let mut sockets = Vec::new();
    for token in [&svc.token, &admin] {
        let mut ws = Ws::connect(svc.addr, token).await;
        ws.until("snapshot").await;
        sockets.push(ws);
    }
    assert_eq!(
        not_a_false_alarm(&svc, &svc.token, 1).await.0,
        403,
        "a viewer"
    );
    assert_eq!(not_a_false_alarm(&svc, &admin, 99).await.0, 404);
    assert_eq!(listed(&svc, "shown").await, [21]);

    let (status, body) = not_a_false_alarm(&svc, &admin, 1).await;
    assert_eq!(status, 200, "{body}");
    let answer: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(answer["event"]["verdict"], "real");
    for ws in &mut sockets {
        let told = ws.until("event").await;
        assert_eq!(told["change"], "updated");
        assert_eq!(told["event"], answer["event"]);
    }
    assert_eq!(listed(&svc, "shown").await, [21, 1], "after a reload");
    svc.shutdown().await.1.unwrap();

    // More of them: the next start deletes the oldest false alarms.
    store(
        &site,
        start_ms + 7_200_000,
        (22..=26).map(|id| (id, streak)),
    );
    store(&site, start_ms + 10_800_000, [(27, streak)]);
    let svc = start(&site).await;
    eventually("the oldest false alarms are deleted", || async {
        !listed(&svc, "filtered").await.contains(&5)
    })
    .await;
    assert_eq!(listed(&svc, "shown").await, [27, 21, 1]);
    assert_eq!(listed(&svc, "filtered").await.len(), 20);
    svc.shutdown().await.1.unwrap();
}
