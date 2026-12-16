//! Adversary round 1 for #283: the API client's URL building and request shape, and the router against the
//! server's pass-list rule (ADR 0010 sections 5 and 7). Public API only.

#![cfg(not(target_arch = "wasm32"))]
#![expect(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test code: a failing helper must fail the test loudly"
)]

use std::cell::RefCell;
use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use wardenlens_ui::api::client::{
    ApiError, CSRF_HEADER, Client, Request, Response, Transport, TransportError,
};
use wardenlens_ui::api::ops::{GET_CAMERA, HEALTH, LIST_RECORDINGS, Method, OPS, Op, OpKind};
use wardenlens_ui::api::spec::{build_url, path};
use wardenlens_ui::api::types::Health;
use wardenlens_ui::routes::{Route, Section, resolve};

fn block_on<F: Future>(fut: F) -> F::Output {
    let mut fut = pin!(fut);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(out) = fut.as_mut().poll(&mut cx) {
            return out;
        }
    }
}

struct Fake {
    seen: RefCell<Vec<Request>>,
}

impl Transport for &Fake {
    fn send(&self, req: Request) -> impl Future<Output = Result<Response, TransportError>> {
        self.seen.borrow_mut().push(req);
        std::future::ready(Ok(Response {
            status: 200,
            body: br#"{"status":"ok","remote":"up"}"#.to_vec(),
            retry_after: None,
        }))
    }
}

/// Decodes `%XX` sequences; panics on anything malformed.
fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(&b[i + 1..i + 3]).expect("ascii");
            out.push(u8::from_str_radix(hex, 16).expect("hex"));
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

#[test]
fn adv_query_values_round_trip_and_never_carry_a_delimiter() {
    let mut values: Vec<String> = (0_u32..0x300)
        .filter_map(char::from_u32)
        .map(String::from)
        .collect();
    values.extend(
        [
            "a&limit=1",
            "#frag",
            "x?y",
            "\r\n",
            "\u{202e}rtl",
            "e\u{301}",
            "\u{1F600}",
            "/../",
            "%2e%2e",
        ]
        .map(str::to_owned),
    );
    for v in &values {
        let url = build_url(&LIST_RECORDINGS, &[], &[("camera", v)]).expect("builds");
        let q = url
            .strip_prefix(&format!("{}?camera=", path(&LIST_RECORDINGS)))
            .expect("prefix");
        assert!(
            q.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._~%".contains(&b)),
            "{v:?} -> {q}"
        );
        assert_eq!(percent_decode(q), v.as_bytes(), "{v:?}");
    }
}

#[test]
fn adv_every_method_carries_the_csrf_header() {
    for m in [
        Method::Get,
        Method::Post,
        Method::Put,
        Method::Patch,
        Method::Delete,
    ] {
        let fake = Fake {
            seen: RefCell::new(Vec::new()),
        };
        let op = Op {
            kind: OpKind::Http(m),
            ..HEALTH
        };
        let client = Client::new(&fake).with_csrf("tok".into());
        let _: Health = block_on(client.get(&op, &[], &[])).expect("ok");
        let seen = fake.seen.borrow();
        assert_eq!(seen[0].method, m);
        assert_eq!(
            seen[0]
                .headers
                .iter()
                .filter(|(k, _)| *k == CSRF_HEADER)
                .count(),
            1,
            "{m:?}"
        );
    }
}

#[test]
fn adv_every_op_refuses_traversal_in_each_path_parameter() {
    for op in OPS.iter().filter(|o| !o.path_params.is_empty()) {
        for bad in ["..", "%2e%2e", "a/b", "a?b", "a#b", "a b", "é"] {
            let params: Vec<(&str, &str)> = op.path_params.iter().map(|n| (*n, bad)).collect();
            let query: Vec<(&str, &str)> = op
                .query
                .iter()
                .filter(|q| q.required)
                .map(|q| (q.name, "x"))
                .collect();
            assert!(
                matches!(
                    build_url(op, &params, &query),
                    Err(ApiError::InvalidPathParam(_))
                ),
                "{} {bad:?}",
                op.id
            );
        }
    }
    assert!(build_url(&GET_CAMERA, &[("id", "a:b+c~d")], &[]).is_ok());
}

#[test]
fn adv_a_scalar_query_parameter_is_sent_at_most_once() {
    // `camera` is a single string in docs/openapi.json; repeating it produces an ambiguous request the server
    // either rejects or reads differently from what the caller meant.
    let r = build_url(&LIST_RECORDINGS, &[], &[("camera", "a"), ("camera", "b")]);
    assert!(r.is_err(), "built {r:?}");
}

/// The server pass-list rule of ADR 0010 section 5 (and of #288's `is_client_route`), written independently.
fn server_passes(path: &str) -> bool {
    let roots = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../wardenlens-api/ui-routes.txt"
    ))
    .expect("ui-routes.txt");
    if path == "/" {
        return true;
    }
    let Some(rest) = path.strip_prefix('/') else {
        return false;
    };
    let segs: Vec<&str> = rest.split('/').collect();
    roots.lines().any(|l| l == segs[0])
        && segs.len() <= 3
        && segs[1..].iter().all(|s| {
            (1..=64).contains(&s.len())
                && *s != "."
                && *s != ".."
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._~:+-".contains(&b))
        })
}

#[test]
fn adv_every_path_the_ui_routes_is_one_the_server_passes_to_index() {
    let alphabet = [
        "", "a", ".", "..", "x.y", "%2e", "A", "é", " ", "a b", "-", "~",
    ];
    let mut paths = vec!["/".to_owned(), String::new(), "//".to_owned()];
    for root in Section::ALL
        .iter()
        .map(|s| s.root())
        .chain(["login", "api", "assets", "Live"])
    {
        paths.push(format!("/{root}"));
        for a in alphabet {
            paths.push(format!("/{root}/{a}"));
            for b in alphabet {
                paths.push(format!("/{root}/{a}/{b}"));
                paths.push(format!("/{root}/{a}/{b}/c"));
            }
        }
    }
    for p in &paths {
        let ui = resolve(p);
        if matches!(ui, Route::Section(_)) {
            assert!(
                server_passes(p),
                "the UI routes {p:?} but a reload would 404"
            );
        }
        if server_passes(p) && !p.starts_with("/login") {
            assert!(
                matches!(ui, Route::Section(_)),
                "the server serves index for {p:?} but the UI shows not-found"
            );
        }
    }
}
