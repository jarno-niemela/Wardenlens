//! #919: every refusal before the password check leaves one sampled log line with its reason and the refused origin, and
//! never the name or the password; spaces around the name are ignored and the password is taken as it is.

use super::*;

const LINE: &str = "login refused before the password check";
const NAME: &str = "sentinel-name-919";
const SECRET: &str = "sentinel-pass-919 ";

/// The early-refusal lines about `peer` (each case has its own address: the capture is shared by all tests).
fn lines(peer: &str) -> Vec<String> {
    let ip = peer.rsplit_once(':').unwrap().0;
    crate::tests::captured()
        .lines()
        .filter(|l| l.contains(LINE) && l.contains(&format!("peer={ip} ")))
        .map(str::to_owned)
        .collect()
}

fn sentinel(origins: &[&str]) -> Req {
    let mut r = req(Method::POST, "/api/v1/session")
        .json(&format!(r#"{{"username":"{NAME}","password":"{SECRET}"}}"#));
    for o in origins {
        r = r.h("origin", *o);
    }
    r
}

struct Case {
    peer: &'static str,
    request: Req,
    status: StatusCode,
    /// The end of the log line.
    says: String,
}

fn case(peer: &'static str, request: Req, status: u16, says: impl Into<String>) -> Case {
    Case {
        peer,
        request: request.peer(peer),
        status: StatusCode::from_u16(status).unwrap(),
        says: says.into(),
    }
}

/// Sends each case to its own service (so that its line is the first of the sample) and checks its one line.
async fn check(cases: Vec<Case>, service: impl Fn() -> Harness) {
    crate::tests::capture();
    for c in cases {
        let h = service();
        let resp = send(&h, c.request).await;
        assert_eq!(resp.status(), c.status, "{}", c.says);
        assert_eq!(h.codec.verifications(), 0, "{}", c.says);
        let got = lines(c.peer);
        assert_eq!(got.len(), 1, "{}: {got:?}", c.says);
        assert!(got[0].contains("WARN"), "{got:?}");
        assert!(got[0].ends_with(&c.says), "{} in {got:?}", c.says);
        for secret in ["sentinel-name", "sentinel-pass"] {
            assert!(!got[0].contains(secret), "{got:?}");
        }
    }
}

#[tokio::test]
async fn a_refused_origin_is_logged_quoted_escaped_and_cut_and_the_others_have_their_own_words() {
    let long = format!("https://{}", "a".repeat(120)); // 128 characters: whole
    let longer = format!("{long}b");
    let slashes = "\\".repeat(200);
    let cases = vec![
        case(
            "203.0.113.1:1",
            sentinel(&["https://phone.example:8080"]),
            403,
            r#"reason=Origin origin="https://phone.example:8080""#,
        ),
        case(
            "203.0.113.2:1",
            sentinel(&[]),
            403,
            "reason=Origin origin=absent",
        ),
        case(
            "203.0.113.3:1",
            sentinel(&[ORIGIN_OK, "https://other.example"]),
            403,
            "reason=Origin origin=several",
        ),
        case(
            "203.0.113.4:1",
            sentinel(&["https://b\u{fc}ro.example"]),
            403,
            "reason=Origin origin=unreadable",
        ),
        // A header that says one of the words is told apart by its quotes.
        case(
            "203.0.113.5:1",
            sentinel(&["absent"]),
            403,
            r#"reason=Origin origin="absent""#,
        ),
        case(
            "203.0.113.6:1",
            sentinel(&[""]),
            403,
            r#"reason=Origin origin="""#,
        ),
        case(
            "203.0.113.7:1",
            sentinel(&["x\" reason=Body\torigin=\"y"]),
            403,
            r#"reason=Origin origin="x\" reason=Body\torigin=\"y""#,
        ),
        case(
            "203.0.113.8:1",
            sentinel(&[&long]),
            403,
            format!(r#"reason=Origin origin="{long}""#),
        ),
        case(
            "203.0.113.9:1",
            sentinel(&[&longer]),
            403,
            format!(r#"reason=Origin origin="{long}"..."#),
        ),
        case(
            "203.0.113.10:1",
            sentinel(&[&slashes]),
            403,
            format!(r#"reason=Origin origin="{}"..."#, "\\".repeat(256)),
        ),
        // No browser sends a user part; if a client does, it may hold the name and the password.
        case(
            "203.0.113.11:1",
            sentinel(&["https://sentinel-name-919:sentinel-pass-919@nvr.example"]),
            403,
            "reason=Origin origin=unreadable",
        ),
    ];
    check(cases, harness).await;
}

#[tokio::test]
async fn every_other_refusal_before_the_password_check_is_logged_with_its_reason() {
    let ok = format!("origin=\"{ORIGIN_OK}\"");
    let post = || req(Method::POST, "/api/v1/session").h("origin", ORIGIN_OK);
    let mut lying = without_length(sentinel(&[ORIGIN_OK])).h("content-length", "100");
    lying.body = vec![b'x'; 5000];
    let cases = vec![
        case(
            "203.0.113.20:1",
            post()
                .h("content-type", "text/plain")
                .h("content-length", "2"),
            415,
            format!("reason=ContentType {ok}"),
        ),
        case(
            "203.0.113.21:1",
            without_length(sentinel(&[ORIGIN_OK])),
            400,
            format!("reason=Length {ok}"),
        ),
        case(
            "203.0.113.22:1",
            without_length(sentinel(&[ORIGIN_OK])).h("content-length", "12x"),
            400,
            format!("reason=Length {ok}"),
        ),
        case(
            "203.0.113.23:1",
            without_length(sentinel(&[ORIGIN_OK])).h("content-length", "4097"),
            413,
            format!("reason=TooLarge {ok}"),
        ),
        case(
            "203.0.113.24:1",
            lying,
            413,
            format!("reason=TooLarge {ok}"),
        ),
        case(
            "203.0.113.25:1",
            post().json(&format!(r#"{{"username":"{NAME}","pass":"{SECRET}"}}"#)),
            400,
            format!("reason=BodyNotALogin {ok}"),
        ),
    ];
    check(cases, harness).await;
    let plain = vec![case(
        "203.0.113.26:1",
        sentinel(&["http://127.0.0.1:8080"]),
        403,
        r#"reason=Transport origin="http://127.0.0.1:8080""#,
    )];
    check(plain, plain_http_harness).await;
}

#[tokio::test(start_paused = true)]
async fn a_body_that_never_ends_and_one_that_breaks_are_logged_with_their_own_reason() {
    crate::tests::capture();
    let stalled = Body::new(PendingBody);
    let broken = Body::new(BrokenBody);
    for (peer, body, status, reason) in [
        ("203.0.113.30:1", stalled, 408, "reason=BodyTimeout"),
        ("203.0.113.31:1", broken, 400, "reason=BodyBroken"),
    ] {
        let h = harness();
        let mut r = login_req("alice", PW).peer(peer).build();
        *r.body_mut() = body;
        let resp = h.app.clone().oneshot(r).await.unwrap();
        assert_eq!(resp.status().as_u16(), status);
        let got = lines(peer);
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0].ends_with(&format!("{reason} origin=\"{ORIGIN_OK}\"")),
            "{got:?}"
        );
    }
}

/// One line for the first of 64, with a count of its own: refused origins do not use up the lines of failed logins,
/// throttle refusals and other early refusals, and those do not use up the lines of refused origins.
#[tokio::test]
async fn refused_origins_are_sampled_by_their_own_count() {
    crate::tests::capture();
    let h = harness();
    let refused = || sentinel(&["https://phone.example"]).peer("203.0.113.40:1");
    for _ in 0..64 {
        send(&h, refused()).await;
    }
    assert_eq!(lines("203.0.113.40:1").len(), 1, "the first of 64");
    assert!(h.svc.sample_failure(), "the first failed login is logged");
    assert!(
        h.svc.sample_refusal(),
        "the first throttle refusal is logged"
    );
    // The other reasons share one count, which the refused origins have not touched.
    let not_json = || {
        req(Method::POST, "/api/v1/session")
            .h("origin", ORIGIN_OK)
            .peer("203.0.113.43:1")
    };
    for _ in 0..64 {
        send(&h, not_json()).await;
    }
    assert_eq!(lines("203.0.113.43:1").len(), 1, "the first of 64");
    send(&h, refused()).await;
    assert_eq!(lines("203.0.113.40:1").len(), 2, "the 65th");
    send(&h, not_json()).await;
    assert_eq!(lines("203.0.113.43:1").len(), 2, "the 65th");

    let h = harness();
    assert!(h.svc.sample_failure() && h.svc.sample_refusal());
    send(&h, not_json().peer("203.0.113.44:1")).await;
    send(&h, refused().peer("203.0.113.41:1")).await;
    assert_eq!(lines("203.0.113.41:1").len(), 1);
}

#[tokio::test]
async fn an_accepted_login_leaves_no_refusal_line() {
    crate::tests::capture();
    let h = harness();
    let peer = "203.0.113.42:1";
    let resp = send(&h, login_req("alice", PW).peer(peer)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(lines(peer), Vec::<String>::new());
}

#[tokio::test]
async fn spaces_and_line_breaks_around_the_name_are_ignored_and_inside_it_are_not() {
    for (name, status) in [
        (" alice", 200),
        ("alice ", 200),
        (r"\r\n\tAlice\n", 200),
        ("\u{a0}alice\u{2003}", 200),
        ("al ice", 401),
        (" ", 401),
    ] {
        let resp = send(&harness(), login_req(name, PW)).await;
        assert_eq!(resp.status().as_u16(), status, "{name:?}");
    }
}

#[tokio::test]
async fn the_password_is_never_trimmed() {
    for pw in [format!(" {PW}"), format!("{PW} "), format!(r"{PW}\n")] {
        let resp = send(&harness(), login_req("alice", &pw)).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{pw:?}");
    }
}

/// Spelling the name with other spaces around it does not give more guesses, also when the spaces alone are longer than
/// the throttle's key.
#[tokio::test]
async fn the_throttle_counts_a_name_with_spaces_around_it_as_the_name() {
    let h = harness();
    let wide = " ".repeat(100);
    for name in [
        "alice",
        " alice",
        "alice  ",
        r"\talice\n",
        &format!("{wide}alice"),
    ] {
        let resp = send(&h, login_req(name, "wrong-password-1")).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{name:?}");
    }
    let resp = send(&h, login_req("alice", PW)).await;
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
}
