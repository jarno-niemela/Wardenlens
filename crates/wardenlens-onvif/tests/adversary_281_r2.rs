//! Round-2 adversarial tests for ticket #281: the bounded query rule, the redacting `Debug` and
//! the notification value checks. Synthetic data only: hosts are `*.invalid` and 192.0.2.x
//! (ARCH-7). No I/O.
#![expect(clippy::unwrap_used, clippy::panic, reason = "test code")]

use proptest::prelude::*;
use secrecy::SecretString;
use wardenlens_core::camera::{Credential, Host};
use wardenlens_onvif::pullpoint::*;
use wardenlens_onvif::{AddressRefusal as R, MAX_SERVICE_PATH_LEN, OnvifError};

const QUERY_SET: &[u8] = b"._~=&+,;:!$'()*-";

fn in_query_set(b: u8) -> bool {
    b.is_ascii_alphanumeric() || QUERY_SET.contains(&b)
}

fn host(h: &str) -> Host {
    Host::new(h).unwrap()
}

fn refusal(a: &str) -> Option<R> {
    match parse_subscription_address(a, &host("cam.invalid")) {
        Ok(_) => None,
        Err(OnvifError::SubscriptionAddress(r)) => Some(r),
        Err(e) => panic!("{a:?}: unexpected error {e:?}"),
    }
}

/// Every single byte (and a few non-ASCII chars) in the middle of a query: accepted exactly when
/// it is on the pass-list, and then the request target is path?query byte for byte.
#[test]
fn every_query_byte_is_accepted_only_if_on_the_pass_list() {
    let h = host("cam.invalid");
    for b in 0_u8..=127 {
        let c = char::from(b);
        let a = format!("http://cam.invalid/e?a{c}b");
        let got = parse_subscription_address(&a, &h);
        if in_query_set(b) {
            let p = got.unwrap_or_else(|e| panic!("{b:#x}: {e:?}"));
            assert_eq!(p.request_target(), format!("/e?a{c}b"), "{b:#x}");
            assert_eq!(p.query(), Some(format!("a{c}b").as_str()));
        } else {
            assert!(got.is_err(), "byte {b:#x} accepted in a query");
        }
    }
    for c in [
        '\u{80}', '\u{85}', '\u{a0}', '\u{200b}', '\u{202e}', '\u{feff}', '\u{ff1f}',
    ] {
        let a = format!("http://cam.invalid/e?a{c}b");
        assert!(parse_subscription_address(&a, &h).is_err(), "{c:?}");
    }
}

/// The same byte table for the first and last query position (a split rule that checks only the
/// inside would pass the middle test).
#[test]
fn query_edges_follow_the_pass_list() {
    let h = host("cam.invalid");
    for b in 0_u8..=127 {
        let c = char::from(b);
        for a in [
            format!("http://cam.invalid/e?{c}"),
            format!("http://cam.invalid/e?{c}x"),
            format!("http://cam.invalid?x{c}"),
        ] {
            let ok = parse_subscription_address(&a, &h).is_ok();
            assert_eq!(ok, in_query_set(b), "{a:?}");
        }
    }
}

/// Request-line injection attempts through the query: none is accepted.
#[test]
fn query_request_line_injection_is_refused() {
    for a in [
        "http://cam.invalid/e?a HTTP/1.1\r\nHost: evil.invalid\r\n\r\n",
        "http://cam.invalid/e?a\rb",
        "http://cam.invalid/e?a\nb",
        "http://cam.invalid/e?a\tb",
        "http://cam.invalid/e?a\0b",
        "http://cam.invalid/e?a\u{7f}b",
        "http://cam.invalid/e?a%0d%0ab",
        "http://cam.invalid/e?a%20b",
        "http://cam.invalid/e?x=@evil.invalid",
        "http://cam.invalid/e?x=//evil.invalid/p",
        "http://cam.invalid/e?http://evil.invalid/",
        "http://cam.invalid/e?a#b",
        "http://cam.invalid/e?#",
        "http://cam.invalid/e?a??b",
        "http://cam.invalid/e?a=1?b=2",
        "http://cam.invalid??a",
        "http://cam.invalid/?",
        "http://cam.invalid:80?",
        "http://cam.invalid/e?a`b",
        "http://cam.invalid/e?a^b",
        "http://cam.invalid/e?a}b",
        "http://cam.invalid/e?a]b",
        "http://cam.invalid/e?a>b",
    ] {
        assert!(refusal(a).is_some(), "{a:?} accepted");
    }
}

/// The joint length rule: path plus `?` plus query at most `MAX_SERVICE_PATH_LEN`, for every path
/// length, not only `/` and `/a`.
#[test]
fn path_plus_query_length_boundary_for_every_split() {
    let h = host("cam.invalid");
    for path_len in 1..MAX_SERVICE_PATH_LEN {
        let path = format!("/{}", "p".repeat(path_len - 1));
        let room = MAX_SERVICE_PATH_LEN - path_len - 1;
        if room >= 1 {
            let fits = format!("http://cam.invalid{path}?{}", "q".repeat(room));
            let p = parse_subscription_address(&fits, &h)
                .unwrap_or_else(|e| panic!("path {path_len}, query {room}: {e:?}"));
            assert_eq!(p.request_target().len(), MAX_SERVICE_PATH_LEN);
        }
        let over = format!("http://cam.invalid{path}?{}", "q".repeat(room + 1));
        assert_eq!(refusal(&over), Some(R::Query), "path {path_len}");
    }
    // A full-length path takes no query, and the request target is never over the cap.
    let full = format!("/{}", "p".repeat(MAX_SERVICE_PATH_LEN - 1));
    assert!(parse_subscription_address(&format!("http://cam.invalid{full}"), &h).is_ok());
    assert_eq!(
        refusal(&format!("http://cam.invalid{full}?q")),
        Some(R::Query)
    );
}

/// The empty path (`http://host?q`) gets `/` and still counts toward the joint cap.
#[test]
fn empty_path_query_counts_the_implied_root() {
    let h = host("cam.invalid");
    let q = "q".repeat(MAX_SERVICE_PATH_LEN - 2);
    let p = parse_subscription_address(&format!("http://cam.invalid?{q}"), &h).unwrap();
    assert_eq!(p.request_target(), format!("/?{q}"));
    assert_eq!(refusal(&format!("http://cam.invalid?{q}q")), Some(R::Query));
    let p = parse_subscription_address("http://cam.invalid:2020?Idx=0", &h).unwrap();
    assert_eq!(
        (p.port().get(), p.path(), p.request_target().as_str()),
        (2020, "/", "/?Idx=0")
    );
}

/// A `?` inside the authority does not let a `@` or another host past the host check.
#[test]
fn query_does_not_hide_userinfo_or_another_host() {
    for a in [
        "http://evil.invalid?@cam.invalid/",
        "http://evil.invalid?.cam.invalid",
        "http://cam.invalid@evil.invalid?x",
        "http://cam.invalid:80@evil.invalid?x",
        "http://evil.invalid?cam.invalid",
        "http://cam.invalid.evil.invalid?x",
        "http://cam.invalid:8x?y",
        "http://cam.invalid:?y",
        "http://cam.invalid:65536?y",
        "http://cam.invalid:0?y",
    ] {
        assert!(refusal(a).is_some(), "{a:?} accepted");
    }
    // The query is never mistaken for a port or a path.
    let p = parse_subscription_address("http://cam.invalid?:81/x", &host("cam.invalid"));
    assert!(p.is_err(), "{p:?}");
    let p = parse_subscription_address("http://cam.invalid?:81", &host("cam.invalid")).unwrap();
    assert_eq!((p.port().get(), p.request_target().as_str()), (80, "/?:81"));
}

fn env(body: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><env:Envelope xmlns:env="http://www.w3.org/2003/05/soap-envelope" xmlns:tev="http://www.onvif.org/ver10/events/wsdl" xmlns:wsa="http://www.w3.org/2005/08/addressing" xmlns:wsnt="http://docs.oasis-open.org/wsn/b-2" xmlns:tt="http://www.onvif.org/ver10/schema"><env:Body>{body}</env:Body></env:Envelope>"#
    )
}

fn create(address_xml: &str) -> String {
    env(&format!(
        "<tev:CreatePullPointSubscriptionResponse><tev:SubscriptionReference><wsa:Address>{address_xml}</wsa:Address></tev:SubscriptionReference></tev:CreatePullPointSubscriptionResponse>"
    ))
}

/// CR, LF, space, NUL, `%`, `#` or a second `?` smuggled into the query by entity, character
/// reference, CDATA or a comment is refused after the XML is decoded.
#[test]
fn query_bytes_smuggled_through_xml_are_refused() {
    let h = host("cam.invalid");
    for x in [
        "http://cam.invalid/e?a&#13;&#10;Host:evil.invalid",
        "http://cam.invalid/e?a&#x0D;&#x0A;b",
        "http://cam.invalid/e?a&#32;b",
        "http://cam.invalid/e?a&#x20;b",
        "http://cam.invalid/e?a&#9;b",
        "http://cam.invalid/e?a&#x85;b",
        "http://cam.invalid/e?a&#x2028;b",
        "http://cam.invalid/e?a&#37;0d",
        "http://cam.invalid/e?a&#35;b",
        "http://cam.invalid/e?a&#63;b",
        "http://cam.invalid/e?a&#64;evil.invalid",
        "http://cam.invalid/e?a<![CDATA[ b]]>",
        "http://cam.invalid/e?a<![CDATA[\r\nb]]>",
        "http://cam.invalid/e?a<![CDATA[?b]]>",
        "http://cam.invalid/e?a<!-- -->%41",
        "http://cam.invalid/e?a&lt;b",
        "http://cam.invalid/e?a&quot;b",
        "http://cam.invalid/e?a&#0;b",
    ] {
        let got = parse_create_pull_point_response(create(x).as_bytes(), &h);
        assert!(got.is_err(), "{x:?}: {got:?}");
    }
    // `&amp;` decodes to a pass-list `&`, so an escaped ordinary query is accepted as decoded.
    let p =
        parse_create_pull_point_response(create("http://cam.invalid/e?a=1&amp;b=2").as_bytes(), &h)
            .unwrap();
    assert_eq!(p.request_target(), "/e?a=1&b=2");
}

proptest! {
    /// Whatever text arrives, an accepted address yields a request target that is origin-form,
    /// one `?` at most, within the cap and only made of path or query pass-list bytes.
    #[test]
    fn request_target_is_always_clean(
        path in "(/[A-Za-z0-9.?%#@ :~/-]{0,12}){0,3}",
        q in prop::option::of("[\\x00-\\x7f\u{a0}\u{2028}]{0,24}"),
    ) {
        let a = match &q {
            Some(q) => format!("http://cam.invalid{path}?{q}"),
            None => format!("http://cam.invalid{path}"),
        };
        if let Ok(x) = parse_subscription_address(&a, &host("cam.invalid")) {
            let t = x.request_target();
            prop_assert!(t.starts_with('/') && !t.starts_with("//"), "{t:?}");
            prop_assert!(t.len() <= MAX_SERVICE_PATH_LEN);
            let (p, qq) = match t.split_once('?') {
                Some((p, qq)) => (p, Some(qq)),
                None => (t.as_str(), None),
            };
            prop_assert_eq!(p, x.path());
            prop_assert_eq!(qq, x.query());
            prop_assert!(p.bytes().all(|b| b == b'/' || (in_query_set(b) && b != b'?')), "{t:?}");
            if let Some(qq) = qq {
                prop_assert!(!qq.is_empty() && qq.bytes().all(in_query_set), "{t:?}");
            }
        }
    }
}

// ---- SEC-6: Debug ----

#[test]
fn alternate_and_cloned_debug_are_redacted_too() {
    let c = Credential::new("r2-user-sentinel", SecretString::from("r2-pw-sentinel"));
    for r in [
        create_pull_point_request(Some(&c), Some("tns1:A")).unwrap(),
        pull_messages_request(Some(&c), 3).unwrap(),
        renew_request(Some(&c)).unwrap(),
        unsubscribe_request(Some(&c)).unwrap(),
    ] {
        let t = String::from_utf8(r.envelope.to_vec()).unwrap();
        let created = {
            let from = t.find("Created>").unwrap() + "Created>".len();
            t[from..from + t[from..].find('<').unwrap()].to_owned()
        };
        for dbg in [
            format!("{r:#?}"),
            format!("{:?}", r.clone()),
            format!("{:?}", [&r]),
        ] {
            assert!(!dbg.contains("r2-user-sentinel"), "{dbg}");
            assert!(!dbg.contains("r2-pw-sentinel"), "{dbg}");
            assert!(!dbg.contains(&created), "{dbg}");
            assert!(!dbg.contains("Nonce") && !dbg.contains("Digest"), "{dbg}");
        }
    }
}

// ---- notification values ----

fn pull_one(value_attr: &str) -> PullMessages {
    let n = format!(
        "<wsnt:NotificationMessage><wsnt:Topic>tns1:A/B</wsnt:Topic><wsnt:Message><tt:Message UtcTime=\"2024-01-02T03:04:05Z\"><tt:Data><tt:SimpleItem Name=\"State\" Value=\"{value_attr}\"/></tt:Data></tt:Message></wsnt:Message></wsnt:NotificationMessage>"
    );
    parse_pull_messages_response(
        env(&format!(
            "<tev:PullMessagesResponse>{n}</tev:PullMessagesResponse>"
        ))
        .as_bytes(),
    )
    .unwrap()
}

/// A value with a control or invisible character (by character reference) costs the
/// notification; ordinary text, including a literal newline that attribute normalisation turns
/// into a space, does not.
#[test]
fn item_values_with_controls_or_invisibles_are_invalid() {
    for v in [
        "&#10;", "&#13;", "&#9;", "&#x85;", "&#x200B;", "&#x202E;", "&#xFEFF;", "&#x7F;", "&#x9B;",
    ] {
        let r = pull_one(&format!("a{v}b"));
        assert_eq!((r.notifications.len(), r.invalid), (0, 1), "{v}");
    }
    for (raw, seen) in [
        ("true", "true"),
        ("a&amp;b", "a&b"),
        ("caf\u{e9}", "caf\u{e9}"),
        ("a\nb", "a b"),
    ] {
        let r = pull_one(raw);
        assert_eq!(r.notifications.len(), 1, "{raw:?}");
        assert_eq!(r.notifications[0].data("State"), Some(seen), "{raw:?}");
    }
}

/// A prefixed `tt:Name` / `tt:Value` is not the `Name` / `Value` attribute.
#[test]
fn prefixed_item_attributes_are_not_read() {
    let n = "<wsnt:NotificationMessage><wsnt:Topic>tns1:A</wsnt:Topic><wsnt:Message><tt:Message><tt:Data><tt:SimpleItem tt:Name=\"State\" tt:Value=\"x\"/></tt:Data></tt:Message></wsnt:Message></wsnt:NotificationMessage>";
    let r = parse_pull_messages_response(
        env(&format!(
            "<tev:PullMessagesResponse>{n}</tev:PullMessagesResponse>"
        ))
        .as_bytes(),
    )
    .unwrap();
    assert_eq!(r.notifications.len(), 0, "{r:?}");
    assert_eq!(r.invalid, 1);
}
