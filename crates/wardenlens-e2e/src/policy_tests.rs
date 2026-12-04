//! Unit tests of `policy`: tables, with hostile spellings of the origin in every row.

use super::*;

const PORT: u16 = 41234;

fn allowed(v: &Verdict) -> bool {
    *v == Verdict::Allow
}

#[test]
fn requests_to_the_test_origin_are_allowed_and_nothing_else_over_http() {
    for url in [
        "http://127.0.0.1:41234/",
        "http://127.0.0.1:41234/assets/app.js",
        "http://127.0.0.1:41234/api/cameras?x=1#f",
        "http://127.0.0.1:41234/a/b/../c",
    ] {
        assert!(allowed(&judge_request(url, PORT)), "{url}");
    }
    for url in [
        // another port: the resolver rule cannot stop it, the layer must
        "http://127.0.0.1:41235/",
        "http://127.0.0.1:4123/",
        "http://127.0.0.1:412340/",
        "http://127.0.0.1/",
        // another host, an IP literal and a name
        "http://127.0.0.2:41234/",
        "http://foreign.test:41234/",
        "http://localhost:41234/",
        "http://[::1]:41234/",
        // the origin's text used as userinfo, a suffix, a path or a query
        "http://127.0.0.1:41234@127.0.0.2:41234/",
        "http://127.0.0.1:41234.evil.test/",
        "http://127.0.0.1:41234",
        "http://evil.test/http://127.0.0.1:41234/",
        "http://evil.test/?u=http://127.0.0.1:41234/",
        "http://127.0.0.1:41234\\@127.0.0.2/",
        // https, a different scheme case, a leading space
        "https://127.0.0.1:41234/",
        "HTTP://127.0.0.1:41234/",
        " http://127.0.0.1:41234/",
        "http:/127.0.0.1:41234/",
    ] {
        let v = judge_request(url, PORT);
        assert!(!allowed(&v), "{url} must be refused: {v:?}");
    }
}

#[test]
fn with_no_test_origin_set_no_http_request_is_the_tests_own() {
    for url in [
        "http://127.0.0.1:0/",
        "http://127.0.0.1:41234/",
        "http://127.0.0.1/",
    ] {
        assert!(!allowed(&judge_request(url, 0)), "{url}");
    }
}

#[test]
fn data_and_blob_and_the_blank_frames_are_not_network_requests() {
    for url in [
        "data:image/png;base64,AAAA",
        "data:,",
        "blob:http://127.0.0.1:41234/8f0c",
        "about:blank",
        "about:srcdoc",
    ] {
        assert!(allowed(&judge_request(url, PORT)), "{url}");
    }
}

#[test]
fn every_other_scheme_is_refused_and_named() {
    for (url, scheme) in [
        ("file:///etc/passwd", "file:"),
        ("ftp://127.0.0.1:41234/x", "ftp:"),
        ("chrome://settings/", "chrome:"),
        ("chrome-extension://abc/x.js", "chrome-extension:"),
        (
            "filesystem:http://127.0.0.1:41234/temporary/x",
            "filesystem:",
        ),
        ("about:config", "about:"),
        ("about:blank#x", "about:"),
        ("about:blankx", "about:"),
        ("view-source:http://127.0.0.1:41234/", "view-source:"),
        ("javascript:alert(1)", "javascript:"),
        ("ws://127.0.0.1:41234/", "ws:"),
        ("DATA:text/html,x", "DATA:"),
        ("Blob:x", "Blob:"),
    ] {
        match judge_request(url, PORT) {
            Verdict::Refuse(why) => assert!(why.contains(scheme), "{url}: {why}"),
            Verdict::Allow => panic!("{url} was allowed"),
        }
    }
}

#[test]
fn a_url_without_a_scheme_or_with_hostile_text_is_refused_not_skipped() {
    for url in [
        "",
        "/relative",
        "//127.0.0.1:41234/",
        "1http://x/",
        "ht tp://x/",
        "\u{202e}http://x/",
    ] {
        match judge_request(url, PORT) {
            Verdict::Refuse(_) => {}
            Verdict::Allow => panic!("{url:?} was allowed"),
        }
    }
}

#[test]
fn a_websocket_is_allowed_only_to_the_test_origin() {
    assert!(allowed(&judge_websocket(
        "ws://127.0.0.1:41234/api/live",
        PORT
    )));
    assert!(allowed(&judge_websocket("ws://127.0.0.1:41234/", PORT)));
    for url in [
        "ws://127.0.0.1:41235/",
        "ws://127.0.0.2:41234/",
        "ws://127.0.0.1:41234",
        "ws://127.0.0.1:412340/",
        "wss://127.0.0.1:41234/",
        "ws://foreign.test/",
        "ws://127.0.0.1:41234@127.0.0.2/",
        "http://127.0.0.1:41234/",
        "",
    ] {
        assert!(!allowed(&judge_websocket(url, PORT)), "{url:?}");
    }
    assert!(!allowed(&judge_websocket("ws://127.0.0.1:41234/", 0)));
}

#[test]
fn only_the_adopted_page_and_iframes_are_allowed_targets() {
    assert!(target_allowed("page", "P1", "P1"));
    assert!(target_allowed("iframe", "F9", "P1"));
    assert!(target_allowed("iframe", "P1", "P1"));
    for (kind, id) in [
        ("page", "P2"),
        ("page", ""),
        ("worker", "W1"),
        ("shared_worker", "W2"),
        ("service_worker", "W3"),
        ("browser_ui", "P1"),
        ("tab", "P1"),
        ("webview", "P1"),
        ("a_type_chrome_adds_later", "P1"),
        ("", "P1"),
        ("PAGE", "P1"),
        ("Iframe", "P1"),
    ] {
        assert!(!target_allowed(kind, id, "P1"), "{kind} {id}");
    }
    // Before the page is known nothing but an iframe is allowed, not even an empty id.
    assert!(!target_allowed("page", "", ""));
}
