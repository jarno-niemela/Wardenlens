//! Unit tests of `recordings`: the world's recorded segments, the listing the router asks for, the clip request
//! parser, and the real recordings and clip routes over a real loopback socket (no Chrome).

use std::net::{Ipv4Addr, SocketAddr};

use serde_json::Value;
use wardenlens_core::user::Role;

use super::*;
use crate::server::Server;
use crate::testkit::http;
use crate::world::{START_UNIX_MS, World, password};

fn camera() -> CameraId {
    CameraId::new("cam-1").unwrap()
}

fn recordings() -> Recordings {
    let r = Recordings::new();
    // Two runs: 4 segments starting 20 min before the start, 3 segments starting 10 min before.
    r.add_run(
        &camera(),
        START_UNIX_MS,
        Run {
            ago_ms: 1_200_000,
            segments: 4,
        },
    )
    .unwrap();
    r.add_run(
        &camera(),
        START_UNIX_MS,
        Run {
            ago_ms: 600_000,
            segments: 3,
        },
    )
    .unwrap();
    r
}

fn ts(ms: i64) -> Timestamp {
    Timestamp::from_unix_millis(ms)
}

fn starts(page: &SegmentPage) -> Vec<i64> {
    page.items
        .iter()
        .map(|s| s.record.started_at_ms.as_i64())
        .collect()
}

#[test]
fn the_time_text_the_page_writes_is_read_back_exactly() {
    let table: [(&str, Option<i64>); 16] = [
        ("2026-01-15T12:00:00.000Zx", None),
        (" 2026-01-15T12:00:00.000Z", None),
        ("2026-01-15T12:00:00.000Z", Some(START_UNIX_MS)),
        ("2026-01-15T12:00:00.001Z", Some(START_UNIX_MS + 1)),
        ("2000-01-01T00:00:00.000Z", Some(946_684_800_000)),
        ("2024-02-29T23:59:59.999Z", Some(1_709_251_199_999)),
        ("2026-01-15T12:00:00Z", None),
        ("2026-01-15 12:00:00.000Z", None),
        ("2026-13-15T12:00:00.000Z", None),
        ("2026-01-32T12:00:00.000Z", None),
        ("2026-01-15T24:00:00.000Z", None),
        ("2026-01-15T12:60:00.000Z", None),
        ("2026-01-15T12:00:60.000Z", None),
        ("2026-01-15T12:00:00.000z", None),
        ("2026-01-15T12:00:00.00\u{e9}Z", None),
        ("+026-01-15T12:00:00.000Z", None),
    ];
    for (text, want) in table {
        assert_eq!(parse_utc_ms(text), want, "{text}");
    }
}

#[test]
fn a_clip_request_is_read_from_the_logged_target() {
    let t = "2026-01-15T12:00:00.000Z";
    let u = "2026-01-15T12:01:00.000Z";
    let enc = |s: &str| s.replace(':', "%3A");
    let ok = |q: &str| ClipRequest::parse(&format!("/api/v1/cameras/cam-1/clip?{q}"));
    assert_eq!(
        ok(&format!("from={}&to={}", enc(t), enc(u))),
        Some(ClipRequest {
            camera: "cam-1".into(),
            from_ms: START_UNIX_MS,
            to_ms: START_UNIX_MS + 60_000,
            download: false,
        })
    );
    assert_eq!(
        ok(&format!("from={}&to={}&download=1", enc(t), enc(u))).map(|r| r.download),
        Some(true)
    );
    assert_eq!(
        ok(&format!("from={t}&to={u}")).map(|r| r.from_ms),
        Some(START_UNIX_MS),
        "an unescaped colon is read too"
    );
    let bad = [
        format!("from={t}"),
        format!("to={u}"),
        format!("from={t}&to={u}&download=0"),
        format!("from={t}&to={u}&download=2"),
        format!("from={t}&from={t}&to={u}"),
        format!("from={t}&to={u}&extra=1"),
        format!("from=nope&to={u}"),
        format!("from={t}&to=%zz"),
        format!("from={t}&to={u}&download"),
        String::new(),
    ];
    for q in bad {
        assert_eq!(ok(&q), None, "{q}");
    }
    for path in [
        "/api/v1/cameras/cam-1/live?from=1&to=2",
        "/api/v1/recordings?from=1",
        "/api/v1/cameras/cam-1/clip",
        "/api/v1/cameras//clip?x=1",
    ] {
        assert_eq!(ClipRequest::parse(path), None, "{path}");
    }
}

#[test]
fn a_run_is_back_to_back_segments_with_their_own_ids() {
    let r = recordings();
    let page = r.list(&camera(), ts(0), ts(i64::MAX), 100, None).unwrap();
    let want: Vec<i64> = (0..4)
        .map(|i| START_UNIX_MS - 1_200_000 + i * SEGMENT_MS)
        .chain((0..3).map(|i| START_UNIX_MS - 600_000 + i * SEGMENT_MS))
        .collect();
    assert_eq!(starts(&page), want);
    let ids: Vec<u64> = page.items.iter().map(|s| s.id.as_u64()).collect();
    assert_eq!(ids, vec![1, 2, 3, 4, 5, 6, 7]);
    assert!(page.next.is_none());
    assert!(
        page.items
            .iter()
            .all(|s| s.record.duration_ms == 2000 && s.tier == Tier::Hot)
    );
}

#[test]
fn the_listing_is_ordered_by_start_whatever_order_the_runs_were_added_in() {
    let r = Recordings::new();
    for ago_ms in [600_000, 1_200_000, 900_000] {
        r.add_run(
            &camera(),
            START_UNIX_MS,
            Run {
                ago_ms,
                segments: 2,
            },
        )
        .unwrap();
    }
    let page = r.list(&camera(), ts(0), ts(i64::MAX), 100, None).unwrap();
    let got = starts(&page);
    let mut sorted = got.clone();
    sorted.sort_unstable();
    assert_eq!(got.len(), 6);
    assert_eq!(got, sorted);
    // The ids stay in the order the runs were added: ordered by start, not by id.
    assert_ne!(
        page.items.iter().map(|s| s.id.as_u64()).collect::<Vec<_>>(),
        vec![1, 2, 3, 4, 5, 6]
    );
}

#[test]
fn the_listing_follows_the_rule_of_the_real_index_and_pages_by_cursor() {
    let r = recordings();
    let first = START_UNIX_MS - 1_200_000;
    // started_at < to && ended_at > from.
    let table: [(&str, i64, i64, Vec<i64>); 6] = [
        ("to equal to a start excludes it", 0, first, vec![]),
        ("to one past a start includes it", 0, first + 1, vec![first]),
        (
            "from equal to an end excludes the segment",
            first + SEGMENT_MS,
            first + 2 * SEGMENT_MS,
            vec![first + SEGMENT_MS],
        ),
        (
            "from one before an end includes it",
            first + SEGMENT_MS - 1,
            first + SEGMENT_MS + 1,
            vec![first, first + SEGMENT_MS],
        ),
        (
            "nothing in a gap",
            first + 8 * SEGMENT_MS,
            START_UNIX_MS - 600_000,
            vec![],
        ),
        (
            "after everything",
            START_UNIX_MS,
            START_UNIX_MS + 1_000,
            vec![],
        ),
    ];
    for (name, from, to, want) in table {
        let page = r.list(&camera(), ts(from), ts(to), 100, None).unwrap();
        assert_eq!(starts(&page), want, "{name}");
    }
    // Paging: limit 3 gives 3, 3, 1 and a cursor on all but the last.
    let mut seen = Vec::new();
    let mut cursor = None;
    let mut sizes = Vec::new();
    for _ in 0..5 {
        let page = r
            .list(&camera(), ts(0), ts(i64::MAX), 3, cursor.as_ref())
            .unwrap();
        sizes.push(page.items.len());
        seen.extend(starts(&page));
        match page.next {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    assert_eq!(sizes, vec![3, 3, 1]);
    assert_eq!(seen.len(), 7);
    assert!(seen.windows(2).all(|w| w[0] < w[1]), "in order, no repeat");
    // A cursor that is not a position is refused; another camera has nothing.
    for token in ["", "x", "-1", "1.5", "99999999999999999999999"] {
        let bad = SegmentCursor::from_token(token.to_owned());
        assert_eq!(
            r.list(&camera(), ts(0), ts(i64::MAX), 3, Some(&bad))
                .unwrap_err(),
            SegmentListError::InvalidCursor,
            "{token:?}"
        );
    }
    let other = CameraId::new("cam-2").unwrap();
    assert!(
        r.list(&other, ts(0), ts(i64::MAX), 3, None)
            .unwrap()
            .items
            .is_empty()
    );
    // A cursor past the end is an empty last page.
    let past = SegmentCursor::from_token("100".to_owned());
    let page = r
        .list(&camera(), ts(0), ts(i64::MAX), 3, Some(&past))
        .unwrap();
    assert!(page.items.is_empty() && page.next.is_none());
}

#[test]
fn every_segment_file_is_the_fixture_in_the_recorders_shape() {
    let r = recordings();
    let file = Recordings::segment_file().unwrap();
    // Init segment and two fragments; the trailing mfra of the committed file is left out.
    assert!(file.len() < FIXTURE_MP4.len());
    assert!(!file.windows(4).any(|w| w == b"mfra"));
    let parsed = Fixture::parse(&file).unwrap();
    assert_eq!(parsed.fragments.len(), 2);
    let files = r.files();
    for id in 1..=7_u64 {
        let opened = files.open_segment(SegmentId::new(id)).unwrap();
        assert_eq!(opened.len(), u64::try_from(file.len()).unwrap(), "{id}");
    }
    assert!(matches!(
        files.open_segment(SegmentId::new(8)),
        Err(SegmentOpenError::NotFound)
    ));
}

#[test]
fn a_run_that_cannot_be_represented_is_refused_not_wrapped() {
    let r = Recordings::new();
    for (name, run) in [
        (
            "before the recorder's range",
            Run {
                ago_ms: START_UNIX_MS,
                segments: 1,
            },
        ),
        (
            "an overflowing start",
            Run {
                ago_ms: i64::MIN,
                segments: 1,
            },
        ),
    ] {
        assert!(
            matches!(
                r.add_run(&camera(), START_UNIX_MS, run),
                Err(Error::World(_))
            ),
            "{name}"
        );
    }
    assert!(
        r.list(&camera(), ts(0), ts(i64::MAX), 10, None)
            .unwrap()
            .items
            .is_empty()
    );
}

#[test]
fn recordings_need_a_seeded_camera() {
    let w = World::new();
    let run = [Run {
        ago_ms: 60_000,
        segments: 1,
    }];
    assert!(matches!(
        w.clone().with_recordings("cam-1", &run),
        Err(Error::World(_))
    ));
    assert!(matches!(
        w.clone().with_recordings("not a camera id", &run),
        Err(Error::World(_))
    ));
    let w = w.with_camera("cam-1", "Door").unwrap();
    assert!(w.with_recordings("cam-1", &run).is_ok());
}

fn addr(s: &Server) -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, s.port()))
}

/// A server over a world with five segments of `cam-1` (starting ten minutes before the world's start), and a signed-in
/// caller: the cookie and the CSRF token the page sends, through the real login route.
async fn signed_in() -> (World, Server, [(&'static str, String); 2]) {
    let world = World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera("cam-1", "Door")
        .unwrap()
        .with_recordings(
            "cam-1",
            &[Run {
                ago_ms: 600_000,
                segments: 5,
            }],
        )
        .unwrap();
    signed_in_with(world).await
}

/// [`signed_in`] over `world`, which must hold the user `viewer-1`.
async fn signed_in_with(world: World) -> (World, Server, [(&'static str, String); 2]) {
    let ui = crate::bundle::synthetic_bundle(
        |paths| format!("<!doctype html><script src=\"{}\"></script>", paths[0]),
        &[("planted", "js", b"1")],
    )
    .unwrap();
    let server = Server::start(&world, ui).await.unwrap();
    let origin = server.origin();
    let login = http(
        addr(&server),
        "POST",
        "/api/v1/session",
        &[
            ("Origin", origin.as_str()),
            ("Content-Type", "application/json"),
        ],
        serde_json::json!({"username": "viewer-1", "password": password()})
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
    (
        world,
        server,
        [("Cookie", cookie), ("X-Wardenlens-Csrf", csrf)],
    )
}

async fn get(
    server: &Server,
    headers: &[(&'static str, String); 2],
    path: &str,
) -> crate::testkit::Reply {
    let headers = [
        (headers[0].0, headers[0].1.as_str()),
        (headers[1].0, headers[1].1.as_str()),
    ];
    http(addr(server), "GET", path, &headers, b"").await
}

/// The real recordings route over the world's recordings: five segments in the window, in order, with the fields the
/// timeline reads.
#[tokio::test]
async fn the_real_recordings_route_lists_the_worlds_segments() {
    let (_world, server, headers) = signed_in().await;
    let start = START_UNIX_MS - 600_000;
    let list = get(
        &server,
        &headers,
        "/api/v1/recordings?camera=cam-1&from=2026-01-15T11%3A00%3A00.000Z&to=2026-01-15T12%3A00%3A00.000Z&limit=1000",
    )
    .await;
    assert_eq!(list.status, 200, "{}", list.text());
    let body: Value = serde_json::from_slice(&list.body).unwrap();
    let segments = body["segments"].as_array().unwrap();
    assert_eq!(segments.len(), 5);
    assert_eq!(segments[0]["started_at"], start);
    assert_eq!(segments[0]["ended_at"], start + SEGMENT_MS);
    assert!(body["next_cursor"].is_null());
    server.stop().await;
}

/// The real clip route: from 3 s into the run for 4 s it starts at the fragment that holds `from` (a 1 s fragment, so 3 s)
/// and is a complete MP4 with its length declared; a range in the gap before the run is `404`; the request log has both,
/// in order, as the browser tests read them.
#[tokio::test]
async fn the_real_clip_route_serves_a_complete_mp4_and_the_log_records_what_was_asked() {
    let (world, server, headers) = signed_in().await;
    let start = START_UNIX_MS - 600_000;
    let clip_path = "/api/v1/cameras/cam-1/clip?from=2026-01-15T11%3A50%3A03.000Z&to=2026-01-15T11%3A50%3A07.000Z&download=1";
    let clip = get(&server, &headers, clip_path).await;
    assert_eq!(clip.status, 200, "{}", clip.text());
    assert_eq!(clip.header("content-type"), Some("video/mp4"));
    assert_eq!(
        clip.header("content-length").map(str::to_owned),
        Some(clip.body.len().to_string())
    );
    assert!(
        clip.header("content-disposition")
            .unwrap()
            .starts_with("attachment")
    );
    assert_eq!(
        clip.header("wardenlens-clip-start-ms").map(str::to_owned),
        Some((start + 3_000).to_string())
    );
    assert_eq!(clip.body.get(4..8), Some(b"ftyp".as_slice()));

    let none = get(
        &server,
        &headers,
        "/api/v1/cameras/cam-1/clip?from=2026-01-15T11%3A00%3A00.000Z&to=2026-01-15T11%3A00%3A30.000Z",
    )
    .await;
    assert_eq!(none.status, 404, "{}", none.text());

    let asked = world.clip_requests();
    assert_eq!(asked.len(), 2);
    assert_eq!(
        asked[0],
        ClipRequest {
            camera: "cam-1".into(),
            from_ms: start + 3_000,
            to_ms: start + 7_000,
            download: true,
        }
    );
    assert!(!asked[1].download);
    assert!(
        world.requests().iter().any(|r| r == clip_path),
        "the log holds the target as it was sent: {:?}",
        world.requests()
    );
    server.stop().await;
}

// ---- the archive tier and its outage (task #310) ----

/// A world with a hot run (ten minutes ago, four segments) and an archive run (two days ago, four segments) of `cam-1`.
fn tiered_world() -> World {
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera("cam-1", "Door")
        .unwrap()
        .with_recordings(
            "cam-1",
            &[Run {
                ago_ms: 600_000,
                segments: 4,
            }],
        )
        .unwrap()
        .with_archive_recordings(
            "cam-1",
            &[Run {
                ago_ms: 172_800_000,
                segments: 4,
            }],
        )
        .unwrap()
}

const ARCHIVE_CLIP: &str = "/api/v1/cameras/cam-1/clip?from=2026-01-13T12%3A00%3A00.000Z&to=2026-01-13T12%3A00%3A04.000Z&download=1";
const HOT_CLIP: &str = "/api/v1/cameras/cam-1/clip?from=2026-01-15T11%3A50%3A00.000Z&to=2026-01-15T11%3A50%3A04.000Z&download=1";

#[tokio::test]
async fn an_archive_run_is_listed_on_the_archive_tier_and_its_clip_is_served() {
    let (_world, server, headers) = signed_in_with(tiered_world()).await;
    let list = get(
        &server,
        &headers,
        "/api/v1/recordings?camera=cam-1&from=2026-01-13T00%3A00%3A00.000Z&to=2026-01-16T00%3A00%3A00.000Z&limit=1000",
    )
    .await;
    assert_eq!(list.status, 200, "{}", list.text());
    let body: Value = serde_json::from_slice(&list.body).unwrap();
    let tiers: Vec<&str> = body["segments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["tier"].as_str().unwrap())
        .collect();
    assert_eq!(
        tiers,
        [
            "archive", "archive", "archive", "archive", "hot", "hot", "hot", "hot"
        ]
    );
    let clip = get(&server, &headers, ARCHIVE_CLIP).await;
    assert_eq!(clip.status, 200, "{}", clip.text());
    assert_eq!(clip.body.get(4..8), Some(b"ftyp".as_slice()));
    server.stop().await;
}

/// The hook: with the archive down a clip that reaches an archive segment is the real route's `503` with no `Retry-After`;
/// a hot clip and the listing are unaffected; bringing the archive back makes the same clip `200`.
#[tokio::test]
async fn with_the_archive_down_a_clip_over_it_is_503_without_retry_after_and_nothing_else_changes()
{
    let (world, server, headers) = signed_in_with(tiered_world()).await;
    world.set_archive_available(false);
    let down = get(&server, &headers, ARCHIVE_CLIP).await;
    assert_eq!(down.status, 503, "{}", down.text());
    assert_eq!(down.header("retry-after"), None);
    let hot = get(&server, &headers, HOT_CLIP).await;
    assert_eq!(hot.status, 200, "{}", hot.text());
    let list = get(
        &server,
        &headers,
        "/api/v1/recordings?camera=cam-1&from=2026-01-13T00%3A00%3A00.000Z&to=2026-01-16T00%3A00%3A00.000Z&limit=1000",
    )
    .await;
    assert_eq!(list.status, 200, "the index does not need the volume");
    world.set_archive_available(true);
    let up = get(&server, &headers, ARCHIVE_CLIP).await;
    assert_eq!(up.status, 200, "{}", up.text());
    // The default is up.
    let (_w, server2, headers2) = signed_in_with(tiered_world()).await;
    assert_eq!(get(&server2, &headers2, ARCHIVE_CLIP).await.status, 200);
    server.stop().await;
    server2.stop().await;
}

#[test]
fn archive_recordings_need_a_seeded_camera_and_a_run_that_fits() {
    let run = [Run {
        ago_ms: 60_000,
        segments: 1,
    }];
    let w = World::new();
    assert!(matches!(
        w.clone().with_archive_recordings("cam-1", &run),
        Err(Error::World(_))
    ));
    assert!(matches!(
        w.clone().with_archive_recordings("not a camera id", &run),
        Err(Error::World(_))
    ));
    let w = w.with_camera("cam-1", "Door").unwrap();
    assert!(matches!(
        w.clone().with_archive_recordings(
            "cam-1",
            &[Run {
                ago_ms: i64::MIN,
                segments: 1
            }]
        ),
        Err(Error::World(_))
    ));
    assert!(w.with_archive_recordings("cam-1", &run).is_ok());
}

#[tokio::test(start_paused = true)]
async fn wait_for_path_count_ignores_sibling_routes_and_counts_queries() {
    let log = RequestLog::default();
    log.push("/api/v1/cameras/cam-1/live", false);
    log.push("/api/v1/cameras/cam-1/recap", false);
    // Siblings that share the prefix do not meet the wait.
    let pending = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        log.wait_for_path_count("/api/v1/cameras", 1),
    )
    .await;
    assert!(pending.is_err(), "a sibling route met the exact-path wait");
    log.push("/api/v1/cameras?x=1", false);
    log.wait_for_path_count("/api/v1/cameras", 1).await;
    let two = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        log.wait_for_path_count("/api/v1/cameras", 2),
    )
    .await;
    assert!(two.is_err());
    log.push("/api/v1/cameras", false);
    log.wait_for_path_count("/api/v1/cameras", 2).await;
}

/// #666: the request log records whether each request carried the CSRF header, in order, and never its value.
#[test]
fn the_request_log_keeps_whether_each_request_carried_the_csrf_header() {
    let log = RequestLog::default();
    log.push("/api/v1/cameras", false);
    log.push("/api/v1/session", true);
    log.push("/api/v1/cameras/c/clip?x=1", true);
    assert_eq!(
        log.all_with_csrf(),
        [
            ("/api/v1/cameras".to_owned(), false),
            ("/api/v1/session".to_owned(), true),
            ("/api/v1/cameras/c/clip?x=1".to_owned(), true),
        ]
    );
    assert_eq!(
        log.all(),
        [
            "/api/v1/cameras",
            "/api/v1/session",
            "/api/v1/cameras/c/clip?x=1"
        ]
    );
}

/// #666: the server's logging layer reads the header off the wire: a request with it is logged `true`, one without `false`.
#[tokio::test]
async fn the_server_logs_the_csrf_header_of_each_request_it_sees() {
    let (world, server, headers) = signed_in().await;
    let with = get(&server, &headers, "/api/v1/session").await;
    assert_eq!(with.status, 200, "{}", with.text());
    let cookie_only = [(headers[0].0, headers[0].1.as_str())];
    let without = http(addr(&server), "GET", "/api/v1/cameras", &cookie_only, b"").await;
    assert_eq!(without.status, 200, "{}", without.text());
    let seen = world.requests_with_csrf();
    let flag = |path: &str| {
        seen.iter()
            .rev()
            .find(|(target, _)| target == path)
            .map(|(_, csrf)| *csrf)
    };
    assert_eq!(flag("/api/v1/session"), Some(true));
    assert_eq!(flag("/api/v1/cameras"), Some(false));
    // The login that opened the session carried none.
    assert_eq!(seen.first().map(|(_, csrf)| *csrf), Some(false));
}
