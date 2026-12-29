//! Unit tests of `events`: the fake store and feed, the logged-query parser, and the real events list and event socket over a
//! real loopback socket (no Chrome).

use std::net::{Ipv4Addr, SocketAddr};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use wardenlens_core::user::Role;

use super::*;
use crate::server::Server;
use crate::testkit::{Reply, http};
use crate::world::{START_UNIX_MS, World, password};

const T0: i64 = START_UNIX_MS;

fn seed(
    id: u64,
    camera: &'static str,
    kind: &'static str,
    start: i64,
    end: Option<i64>,
) -> EventSeed<'static> {
    EventSeed {
        id,
        camera,
        kind,
        started_at_ms: start,
        ended_at_ms: end,
    }
}

fn filter() -> EventFilter {
    EventFilter::new(None, &[], None, None).unwrap()
}

fn limit(n: usize) -> EventLimit {
    EventLimit::new(n).unwrap()
}

fn ids(page: &EventPage) -> Vec<u64> {
    page.items.iter().map(|e| e.id().get()).collect()
}

async fn list(
    e: &FakeEvents,
    f: &EventFilter,
    n: usize,
    cursor: Option<&EventCursor>,
) -> Result<EventPage, EventListError> {
    e.list(f, limit(n), cursor).await
}

// ---- the store ----

#[tokio::test]
async fn the_store_lists_newest_first_with_ties_by_id_and_pages_by_cursor() {
    let e = FakeEvents::new();
    for s in [
        seed(1, "cam-1", "motion", T0 - 300, Some(T0 - 200)),
        seed(2, "cam-1", "person", T0 - 100, Some(T0 - 50)),
        seed(3, "cam-2", "person", T0 - 100, None),
        seed(4, "cam-1", "vehicle", T0 - 500, Some(T0 - 400)),
    ] {
        e.store(&s, Verdict::None).unwrap();
    }
    let all = list(&e, &filter(), 100, None).await.unwrap();
    assert_eq!(
        ids(&all),
        [3, 2, 1, 4],
        "newest first, the tie by id descending"
    );
    assert!(all.next.is_none());
    let first = list(&e, &filter(), 3, None).await.unwrap();
    assert_eq!(ids(&first), [3, 2, 1]);
    let second = list(&e, &filter(), 3, first.next.as_ref()).await.unwrap();
    assert_eq!(ids(&second), [4]);
    assert!(second.next.is_none());
    // A cursor is bound to the filter it was issued for.
    let other = EventFilter::new(Some(CameraId::new("cam-1").unwrap()), &[], None, None).unwrap();
    assert_eq!(
        list(&e, &other, 3, first.next.as_ref()).await.unwrap_err(),
        EventListError::InvalidCursor
    );
    // And a made-up one is refused.
    let junk = EventCursor::from_token("zzz".to_owned()).unwrap();
    assert_eq!(
        list(&e, &filter(), 3, Some(&junk)).await.unwrap_err(),
        EventListError::InvalidCursor
    );
    // The filter selects by camera.
    assert_eq!(ids(&list(&e, &other, 100, None).await.unwrap()), [2, 1, 4]);
}

#[test]
fn a_bad_seed_is_an_error_naming_what_is_wrong() {
    let e = FakeEvents::new();
    let table: [(EventSeed<'_>, &str); 5] = [
        (seed(0, "cam-1", "motion", T0, None), "an event id"),
        (
            seed(1, "Not A Camera!", "motion", T0, None),
            "an event camera",
        ),
        (seed(1, "cam-1", "teleport", T0, None), "an event kind"),
        (
            seed(1, "cam-1", "client_disconnect", T0, None),
            "an event kind",
        ),
        (seed(1, "cam-1", "motion", -1, None), "an event start"),
    ];
    for (bad, what) in table {
        let err = e.store(&bad, Verdict::None).unwrap_err().to_string();
        assert!(err.contains(what), "{err}");
    }
    e.store(&seed(1, "cam-1", "motion", T0, None), Verdict::None)
        .unwrap();
    assert!(
        e.store(&seed(1, "cam-1", "motion", T0, None), Verdict::None)
            .unwrap_err()
            .to_string()
            .contains("seeded twice")
    );
    // Opening needs an open seed and a fresh id; closing needs an open event.
    assert!(
        e.open(&seed(2, "cam-1", "motion", T0, Some(T0 + 1)), Verdict::None)
            .is_err()
    );
    assert!(
        e.open(&seed(1, "cam-1", "motion", T0, None), Verdict::None)
            .is_err()
    );
    assert!(
        e.close(99, T0)
            .unwrap_err()
            .to_string()
            .contains("not stored")
    );
    e.close(1, T0 + 5).unwrap();
    assert!(
        e.close(1, T0 + 6)
            .unwrap_err()
            .to_string()
            .contains("closed already")
    );
    assert!(e.close(1, -1).is_err());
}

#[tokio::test]
async fn the_feed_announces_in_order_and_a_subscription_starts_from_the_open_events() {
    let e = FakeEvents::new();
    e.store(&seed(1, "cam-1", "motion", T0 - 10, None), Verdict::None)
        .unwrap();
    e.store(
        &seed(2, "cam-1", "motion", T0 - 20, Some(T0 - 15)),
        Verdict::None,
    )
    .unwrap();
    let mut sub = e.subscribe();
    assert_eq!(sub.seq, 0);
    assert_eq!(sub.open.len(), 1, "only the open event is in the snapshot");
    assert_eq!(sub.open[0].id().get(), 1);
    assert_eq!(
        e.open(&seed(3, "cam-1", "person", T0, None), Verdict::None)
            .unwrap(),
        1
    );
    assert_eq!(e.close(3, T0 + 9).unwrap(), 2);
    let a = sub.feed.recv().await.unwrap();
    let b = sub.feed.recv().await.unwrap();
    assert_eq!(
        (a.seq, a.change, a.event.id().get()),
        (1, Change::Opened, 3)
    );
    assert_eq!(
        (b.seq, b.change, b.event.id().get()),
        (2, Change::Closed, 3)
    );
    assert!(b.event.ended_at().is_some());
    // A later subscription sees the new seq and the open set without the closed event.
    let later = e.subscribe();
    assert_eq!(later.seq, 2);
    assert_eq!(later.open.len(), 1);
}

#[test]
fn a_world_serves_events_only_once_asked_to() {
    let e = FakeEvents::new();
    assert!(!e.enabled());
    e.enable();
    assert!(e.enabled());
    assert!(World::new().events_port().is_none());
    assert!(World::new().with_events().events_port().is_some());
    let w = World::new()
        .with_event(&seed(1, "cam-1", "motion", T0, None))
        .unwrap();
    assert!(
        w.events_port().is_some(),
        "seeding history turns the routes on"
    );
}

// ---- the logged query ----

#[test]
fn a_logged_query_reads_back_and_anything_else_is_none() {
    let some = |s: &str| Some(s.to_owned());
    let table: [(&str, Option<EventQuery>); 10] = [
        ("/api/v1/events", Some(EventQuery::default())),
        ("/api/v1/events?", Some(EventQuery::default())),
        (
            "/api/v1/events?limit=50",
            Some(EventQuery {
                limit: some("50"),
                ..EventQuery::default()
            }),
        ),
        (
            "/api/v1/events?camera=cam-1&kind=person&from=2026-01-14T12%3A00%3A00.000Z&to=2026-01-15T12%3A00%3A00.000Z&limit=50&show=all&cursor=c50%3Aab",
            Some(EventQuery {
                camera: some("cam-1"),
                kind: some("person"),
                from: some("2026-01-14T12:00:00.000Z"),
                to: some("2026-01-15T12:00:00.000Z"),
                limit: some("50"),
                show: some("all"),
                cursor: some("c50:ab"),
            }),
        ),
        ("/api/v1/events/ws", None),
        ("/api/v1/cameras", None),
        ("/api/v1/events?camera=a&camera=b", None),
        ("/api/v1/events?unknown=1", None),
        ("/api/v1/events?camera", None),
        ("/api/v1/events?camera=%zz", None),
    ];
    for (input, want) in table {
        assert_eq!(EventQuery::parse(input), want, "{input}");
    }
}

// ---- the real routes over the fake ----

fn addr(s: &Server) -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, s.port()))
}

async fn signed_in(world: &World) -> (Server, String, String) {
    let ui = crate::bundle::synthetic_bundle(
        |paths| format!("<!doctype html><script src=\"{}\"></script>", paths[0]),
        &[("planted", "js", b"1")],
    )
    .unwrap();
    let server = Server::start(world, ui).await.unwrap();
    let origin = server.origin();
    let login = http(
        addr(&server),
        "POST",
        "/api/v1/session",
        &[
            ("Origin", origin.as_str()),
            ("Content-Type", "application/json"),
        ],
        json!({"username": "viewer-1", "password": password()})
            .to_string()
            .as_bytes(),
    )
    .await;
    assert_eq!(login.status, 200, "{}", login.text());
    let cookie = login
        .header("set-cookie")
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let csrf = serde_json::from_slice::<Value>(&login.body).unwrap()["csrf_token"]
        .as_str()
        .unwrap()
        .to_owned();
    (server, cookie, csrf)
}

async fn get(server: &Server, cookie: &str, csrf: &str, path: &str) -> Reply {
    http(
        addr(server),
        "GET",
        path,
        &[("Cookie", cookie), ("X-Wardenlens-Csrf", csrf)],
        b"",
    )
    .await
}

fn world() -> World {
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera("cam-1", "Door")
        .unwrap()
        .with_event(&seed(1, "cam-1", "motion", T0 - 3_000, Some(T0 - 2_000)))
        .unwrap()
        .with_event(&seed(2, "cam-1", "person", T0 - 2_000, Some(T0 - 1_000)))
        .unwrap()
        .with_event(&seed(3, "cam-1", "person", T0 - 1_000, None))
        .unwrap()
}

#[tokio::test]
async fn the_real_list_route_serves_the_worlds_events_and_the_log_records_the_query() {
    let world = world();
    let (server, cookie, csrf) = signed_in(&world).await;
    let page = get(&server, &cookie, &csrf, "/api/v1/events?limit=2").await;
    assert_eq!(page.status, 200, "{}", page.text());
    let body: Value = serde_json::from_slice(&page.body).unwrap();
    let got: Vec<u64> = body["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_u64().unwrap())
        .collect();
    assert_eq!(got, [3, 2]);
    assert!(body["events"][0]["ended_at"].is_null() && body["events"][0]["end_reason"].is_null());
    let cursor = body["next_cursor"].as_str().unwrap().to_owned();
    let next = get(
        &server,
        &cookie,
        &csrf,
        &format!(
            "/api/v1/events?limit=2&cursor={}",
            cursor.replace(':', "%3A")
        ),
    )
    .await;
    assert_eq!(next.status, 200, "{}", next.text());
    let body: Value = serde_json::from_slice(&next.body).unwrap();
    assert_eq!(body["events"].as_array().unwrap().len(), 1);
    assert!(body["next_cursor"].is_null());
    // The rule the page must keep: a kind with no bounds is refused by the real route.
    let bad = get(&server, &cookie, &csrf, "/api/v1/events?kind=person").await;
    assert_eq!(bad.status, 400, "{}", bad.text());
    let queries = world.event_queries();
    assert_eq!(queries.len(), 3, "{queries:?}");
    assert_eq!(queries[0].limit.as_deref(), Some("2"));
    assert_eq!(queries[1].cursor.as_deref(), Some(cursor.as_str()));
    assert_eq!(queries[2].kind.as_deref(), Some("person"));
    server.stop().await;
}

#[tokio::test]
async fn a_world_without_events_answers_503_on_the_list() {
    let world = World::new().with_user("viewer-1", Role::Viewer).unwrap();
    let (server, cookie, csrf) = signed_in(&world).await;
    assert_eq!(
        get(&server, &cookie, &csrf, "/api/v1/events").await.status,
        503
    );
    server.stop().await;
}

/// Reads one server text frame (unmasked, FIN) from `stream`: the two length forms a message under 64 KiB uses.
async fn text_frame(stream: &mut tokio::net::TcpStream) -> String {
    let work = async {
        let mut head = [0_u8; 2];
        stream.read_exact(&mut head).await.unwrap();
        assert_eq!(head[0], 0x81, "a final text frame");
        let len = match head[1] {
            n @ 0..=125 => usize::from(n),
            126 => {
                let mut ext = [0_u8; 2];
                stream.read_exact(&mut ext).await.unwrap();
                usize::from(u16::from_be_bytes(ext))
            }
            n => panic!("an unexpected length byte {n}"),
        };
        let mut body = vec![0_u8; len];
        stream.read_exact(&mut body).await.unwrap();
        String::from_utf8(body).unwrap()
    };
    tokio::time::timeout(std::time::Duration::from_secs(20), work)
        .await
        .expect("no frame within the hang guard")
}

/// The real event socket over the fake: hello, then the snapshot of the open events, then a message for each change a test
/// makes, in order.
#[tokio::test]
async fn the_real_event_socket_sends_hello_the_snapshot_and_each_change() {
    let world = world();
    let (server, cookie, _csrf) = signed_in(&world).await;
    let mut stream = tokio::net::TcpStream::connect(addr(&server)).await.unwrap();
    let request = format!(
        "GET /api/v1/events/ws HTTP/1.1\r\nHost: {}\r\nOrigin: {}\r\nCookie: {cookie}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
        addr(&server),
        server.origin()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut head = Vec::new();
    let mut byte = [0_u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).await.unwrap();
        head.push(byte[0]);
    }
    assert!(
        String::from_utf8_lossy(&head).starts_with("HTTP/1.1 101"),
        "{}",
        String::from_utf8_lossy(&head)
    );
    let mut types = Vec::new();
    let mut snapshot = None;
    // hello, then the camera and storage snapshot frames, then the events snapshot: stop at the snapshot.
    while snapshot.is_none() {
        let v: Value = serde_json::from_str(&text_frame(&mut stream).await).unwrap();
        types.push(v["type"].as_str().unwrap().to_owned());
        if v["type"] == "snapshot" {
            snapshot = Some(v);
        }
    }
    assert_eq!(types.first().map(String::as_str), Some("hello"));
    let snapshot = snapshot.unwrap();
    assert_eq!(
        snapshot["events"].as_array().unwrap().len(),
        1,
        "only the open event"
    );
    assert_eq!(snapshot["events"][0]["id"], 3);
    assert_eq!(snapshot["more"], false);
    // A change made after the snapshot arrives as an event message with the next seq.
    let seq = world
        .open_event(&seed(4, "cam-1", "vehicle", T0, None))
        .unwrap();
    loop {
        let v: Value = serde_json::from_str(&text_frame(&mut stream).await).unwrap();
        if v["type"] == "event" {
            assert_eq!(
                (
                    v["seq"].as_u64(),
                    v["change"].as_str(),
                    v["event"]["id"].as_u64()
                ),
                (Some(seq), Some("opened"), Some(4))
            );
            break;
        }
    }
    let seq = world.close_event(4, T0 + 7_000).unwrap();
    loop {
        let v: Value = serde_json::from_str(&text_frame(&mut stream).await).unwrap();
        if v["type"] == "event" {
            assert_eq!(
                (
                    v["seq"].as_u64(),
                    v["change"].as_str(),
                    v["event"]["ended_at"].as_i64()
                ),
                (Some(seq), Some("closed"), Some(T0 + 7_000))
            );
            break;
        }
    }
    server.stop().await;
}

/// #823: a verdict changes as the service lets it, also after the close, and the change is stored and announced.
#[tokio::test]
async fn a_judged_event_is_stored_and_announced_and_an_impossible_change_is_refused() {
    use wardenlens_core::events::FilterReason;
    let filtered = Verdict::Filtered(FilterReason::Streak);
    let e = FakeEvents::new();
    let s = seed(1, "cam-1", "motion", T0 - 20, Some(T0 - 15));
    e.store(&s, Verdict::Pending).unwrap();
    let mut feed = e.subscribe().feed;
    assert_eq!(e.judge(1, filtered).unwrap(), 1);
    let told = feed.recv().await.unwrap();
    assert_eq!(
        (told.change, told.event.verdict()),
        (Change::Updated, filtered)
    );
    assert!(!told.event.is_open());
    e.judge(1, Verdict::Real).unwrap();
    assert!(e.judge(1, filtered).is_err());
    assert!(e.judge(9, filtered).is_err());
    let id = EventId::new(1).unwrap();
    assert_eq!(
        e.get(id).await.unwrap().map(|e| e.verdict()),
        Some(Verdict::Real)
    );
    e.delete(1);
    assert!(e.get(id).await.unwrap().is_none());
    // Only a motion event is judged.
    let person = seed(2, "cam-1", "person", T0, None);
    assert!(e.open(&person, Verdict::Pending).is_err());
}
