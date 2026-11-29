//! Adversarial tests for ticket #281 (ONVIF `PullPoint` pure layer). Synthetic data only:
//! hosts are `*.invalid` and 192.0.2.x (ARCH-7). No I/O.
#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    reason = "test code"
)]

use std::collections::BTreeSet;

use secrecy::SecretString;
use wardenlens_core::camera::{Credential, Host};
use wardenlens_onvif::pullpoint::*;
use wardenlens_onvif::{AddressRefusal as R, OnvifError};

const USER: &str = "adv-user-sentinel";

fn cred() -> Credential {
    Credential::new(USER, SecretString::from("adv-pw-sentinel"))
}

fn all_requests(c: Option<&Credential>) -> Vec<PullPointRequest> {
    vec![
        create_pull_point_request(c, Some("tns1:RuleEngine/CellMotionDetector/Motion")).unwrap(),
        create_pull_point_request(c, None).unwrap(),
        pull_messages_request(c, 16).unwrap(),
        renew_request(c).unwrap(),
        unsubscribe_request(c).unwrap(),
    ]
}

fn between<'a>(s: &'a str, a: &str, b: &str) -> Option<&'a str> {
    let from = s.find(a)? + a.len();
    let rest = &s[from..];
    Some(&rest[..rest.find(b)?])
}

// ---- SEC-6: the envelope carries the user name, nonce and digest ----

#[test]
fn request_debug_does_not_show_user_digest_or_nonce() {
    for r in all_requests(Some(&cred())) {
        let text = String::from_utf8(r.envelope.to_vec()).unwrap();
        let digest = between(&text, "PasswordDigest\">", "<").unwrap().to_owned();
        let nonce = between(&text, "Base64Binary\">", "<").unwrap().to_owned();
        let dbg = format!("{r:?}");
        assert!(!dbg.contains(USER), "Debug shows the user name: {dbg}");
        assert!(!dbg.contains(&digest), "Debug shows the password digest");
        assert!(!dbg.contains(&nonce), "Debug shows the nonce");
    }
}

// ---- freshness ----

#[test]
fn every_request_kind_has_a_fresh_nonce_and_digest_over_many_calls() {
    let c = cred();
    let mut nonces = BTreeSet::new();
    let mut digests = BTreeSet::new();
    let rounds = 40;
    for _ in 0..rounds {
        for r in all_requests(Some(&c)) {
            let t = String::from_utf8(r.envelope.to_vec()).unwrap();
            assert!(t.contains("<wsu:Created") || t.contains("Created"), "{t}");
            nonces.insert(between(&t, "Base64Binary\">", "<").unwrap().to_owned());
            digests.insert(between(&t, "PasswordDigest\">", "<").unwrap().to_owned());
        }
    }
    assert_eq!(nonces.len(), rounds * 5);
    assert_eq!(digests.len(), rounds * 5);
}

#[test]
fn filter_escaping_boundaries() {
    // A filter with every XML-special character and a CDATA terminator stays one text node.
    let f = "a]]>b<c&d\"e'f";
    let r = create_pull_point_request(None, Some(f)).unwrap();
    let t = String::from_utf8(r.envelope.to_vec()).unwrap();
    assert!(!t.contains("]]>b"), "{t}");
    assert!(!t.contains("<c"), "{t}");
    assert!(!t.contains("&d"), "{t}");
    // Characters XML cannot carry are refused, not sent.
    for bad in ["a\u{0}b", "a\u{FFFE}", "a\u{1}", "\u{FFFF}"] {
        assert!(matches!(
            create_pull_point_request(None, Some(bad)),
            Err(OnvifError::InvalidField { .. })
        ));
    }
    // Length is in bytes: 256 bytes accepted, 257 refused, multi-byte counted as bytes.
    assert!(create_pull_point_request(None, Some(&"a".repeat(256))).is_ok());
    assert!(create_pull_point_request(None, Some(&"a".repeat(257))).is_err());
    assert!(create_pull_point_request(None, Some(&"\u{e9}".repeat(129))).is_err());
    assert!(create_pull_point_request(None, Some("")).is_err());
}

#[test]
fn message_limit_clamps_at_both_ends() {
    for (asked, sent) in [(0_u16, 1_u16), (1, 1), (64, 64), (65, 64), (u16::MAX, 64)] {
        let t = String::from_utf8(
            pull_messages_request(None, asked)
                .unwrap()
                .envelope
                .to_vec(),
        )
        .unwrap();
        assert_eq!(
            between(&t, "MessageLimit>", "</").unwrap(),
            sent.to_string(),
            "{asked}"
        );
        assert_eq!(between(&t, "Timeout>", "</").unwrap(), "PT5S");
    }
}

// ---- the subscription address (SEC-10) ----

fn host(h: &str) -> Host {
    Host::new(h).unwrap()
}

fn check(a: &str, cfg: &str) -> Result<(u16, String), OnvifError> {
    parse_subscription_address(a, &host(cfg)).map(|p| (p.port().get(), p.path().to_owned()))
}

#[test]
fn hostile_addresses_are_refused() {
    let c = "cam.invalid";
    let ip = "192.0.2.7";
    let rows: &[(&str, &str)] = &[
        // backslash tricks (WHATWG treats `\` as `/` for special schemes)
        ("http://evil.invalid\\@cam.invalid/p", c),
        ("http://cam.invalid\\@evil.invalid/p", c),
        ("http://evil.invalid\\cam.invalid/p", c),
        ("http://cam.invalid\\p", c),
        ("http:\\\\cam.invalid/p", c),
        // whitespace and controls
        ("http://cam.invalid\t/p", c),
        ("http://cam.invalid/p\t", c),
        ("http://cam.invalid/p\r\nHost: evil.invalid", c),
        ("http://cam.invalid\n/p", c),
        ("http://cam.invalid /p", c),
        ("http://cam.invalid/\u{0}", c),
        ("http://cam.invalid/p\u{7f}", c),
        // trailing dot and lookalikes
        ("http://cam.invalid./p", c),
        ("http://cam.invalid%2e/p", c),
        ("http://cam\u{3002}invalid/p", c),
        ("http://cam\u{ff0e}invalid/p", c),
        ("http://c\u{430}m.invalid/p", c),
        ("http://xn--cam-.invalid/p", c),
        ("http://cam.invalid\u{200b}/p", c),
        // IPv4 spellings of the configured address
        ("http://3221226119/p", ip),
        ("http://0xc0.0.2.7/p", ip),
        ("http://0300.0.2.7/p", ip),
        ("http://192.0.2.07/p", ip),
        ("http://192.0.0x2.7/p", ip),
        ("http://192.0.519/p", ip),
        ("http://192.0.2.7./p", ip),
        ("http://0xC0000207/p", ip),
        // ports
        ("http://cam.invalid:65536/p", c),
        ("http://cam.invalid:99999/p", c),
        ("http://cam.invalid:000080/p", c),
        ("http://cam.invalid:0/p", c),
        ("http://cam.invalid:/p", c),
        ("http://cam.invalid:+80/p", c),
        ("http://cam.invalid:-1/p", c),
        ("http://cam.invalid: 80/p", c),
        ("http://cam.invalid:8\u{0660}/p", c),
        ("http://cam.invalid:80:80/p", c),
        ("http://cam.invalid:18446744073709551696/p", c),
        // userinfo forms
        ("http://@cam.invalid/p", c),
        ("http://:@cam.invalid/p", c),
        ("http://cam.invalid@cam.invalid/p", c),
        ("http://evil.invalid%40cam.invalid/p", c),
        ("http://cam.invalid:80@evil.invalid/p", c),
        // empty host
        ("http://", c),
        ("http:///p", c),
        ("http://:2020/p", c),
        ("http://?x", c),
        // schemes
        ("http:/cam.invalid/p", c),
        ("http:cam.invalid/p", c),
        ("hxxp://cam.invalid/p", c),
        ("https://cam.invalid/p", c),
        (" http://cam.invalid/p", c),
        ("http ://cam.invalid/p", c),
        ("//cam.invalid/p", c),
        ("/p", c),
        // paths
        ("http://cam.invalid//evil.invalid/p", c),
        ("http://cam.invalid/a/../b", c),
        ("http://cam.invalid/a/%2e%2e/b", c),
        ("http://cam.invalid/a/./b", c),
        ("http://cam.invalid/a@evil.invalid", c),
        // IPv6
        ("http://[::ffff:192.0.2.7]/p", ip),
        ("http://[::1]:80/p", c),
    ];
    for (a, cfg) in rows {
        let got = check(a, cfg);
        assert!(
            matches!(got, Err(OnvifError::SubscriptionAddress(_))),
            "{a:?} against {cfg}: {got:?}"
        );
    }
}

#[test]
fn accepted_forms_are_exactly_the_configured_host() {
    // Scheme case variants all accepted; port only from the address.
    for scheme in ["http", "HTTP", "Http", "hTtP"] {
        assert_eq!(
            check(&format!("{scheme}://cam.invalid:2020/e"), "cam.invalid"),
            Ok((2020, "/e".to_owned()))
        );
    }
    assert_eq!(
        check(
            "http://192.0.2.7:2020/onvif/Events/PullSubManager_2024-01-01T00:00:00Z_1",
            "192.0.2.7"
        ),
        Ok((
            2020,
            "/onvif/Events/PullSubManager_2024-01-01T00:00:00Z_1".to_owned()
        ))
    );
}

#[test]
fn empty_path_is_the_root() {
    // Round-2 ruling: an empty path counts as `/` (round 1 refused it).
    for a in ["http://cam.invalid", "http://cam.invalid:2020"] {
        assert_eq!(
            check(a, "cam.invalid").map(|(_, p)| p),
            Ok("/".to_owned()),
            "{a}"
        );
    }
}

#[test]
fn configured_ipv4_prefix_or_suffix_is_not_the_host() {
    for (a, cfg) in [
        ("http://192.0.2.70/p", "192.0.2.7"),
        ("http://192.0.2.7.invalid/p", "192.0.2.7"),
        ("http://1192.0.2.7/p", "192.0.2.7"),
        ("http://cam.invalid.evil.invalid/p", "cam.invalid"),
        ("http://evil-cam.invalid/p", "cam.invalid"),
        ("http://cam.invali/p", "cam.invalid"),
    ] {
        assert_eq!(
            check(a, cfg),
            Err(OnvifError::SubscriptionAddress(R::HostMismatch)),
            "{a}"
        );
    }
}

/// Round-2 ruling (controller): a bounded query is allowed, and an empty path is `/`, so the
/// code does not depend on one vendor's address shape. (Round 1 asserted these were refused.)
#[test]
fn query_addresses_are_accepted_with_the_query_kept_apart() {
    for (a, path, target) in [
        (
            "http://cam.invalid/onvif/Subscription?Idx=0",
            "/onvif/Subscription",
            "/onvif/Subscription?Idx=0",
        ),
        (
            "http://cam.invalid:80/onvif/Subscription?Idx=00_0",
            "/onvif/Subscription",
            "/onvif/Subscription?Idx=00_0",
        ),
        ("http://cam.invalid?Idx=0", "/", "/?Idx=0"),
    ] {
        let p = parse_subscription_address(a, &host("cam.invalid")).unwrap();
        assert_eq!(
            (p.path(), p.request_target().as_str()),
            (path, target),
            "{a}"
        );
    }
}

fn env(body: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><env:Envelope xmlns:env="http://www.w3.org/2003/05/soap-envelope" xmlns:tev="http://www.onvif.org/ver10/events/wsdl" xmlns:wsnt="http://docs.oasis-open.org/wsn/b-2" xmlns:wsa="http://www.w3.org/2005/08/addressing" xmlns:tt="http://www.onvif.org/ver10/schema"><env:Body>{body}</env:Body></env:Envelope>"#
    )
}

fn create_raw(inner: &str) -> String {
    env(&format!(
        "<tev:CreatePullPointSubscriptionResponse>{inner}</tev:CreatePullPointSubscriptionResponse>"
    ))
}

#[test]
fn address_split_by_markup_is_checked_as_one_text() {
    let h = host("cam.invalid");
    for inner in [
        "<tev:SubscriptionReference><wsa:Address>http://cam.invalid<!-- x -->@evil.invalid/p</wsa:Address></tev:SubscriptionReference>",
        "<tev:SubscriptionReference><wsa:Address>http://cam.invalid<![CDATA[@evil.invalid]]>/p</wsa:Address></tev:SubscriptionReference>",
        "<tev:SubscriptionReference><wsa:Address>http://evil.invalid<x>cam.invalid</x>/p</wsa:Address></tev:SubscriptionReference>",
        "<tev:SubscriptionReference><wsa:Address>http://cam.invalid&#9;/p</wsa:Address></tev:SubscriptionReference>",
        "<tev:SubscriptionReference><wsa:Address>http://cam.invalid&#x5c;@evil.invalid/p</wsa:Address></tev:SubscriptionReference>",
        "<tev:SubscriptionReference><wsa:Address>http://evil.invalid/p</wsa:Address><wsa:Address>http://cam.invalid/p</wsa:Address></tev:SubscriptionReference>",
    ] {
        let got = parse_create_pull_point_response(create_raw(inner).as_bytes(), &h);
        assert!(got.is_err(), "{inner}: {got:?}");
    }
    // A misplaced Address (not under SubscriptionReference) is not used.
    let misplaced = create_raw("<wsa:Address>http://cam.invalid/p</wsa:Address>");
    assert!(parse_create_pull_point_response(misplaced.as_bytes(), &h).is_err());
}

#[test]
fn create_response_refuses_doctype_and_entities() {
    let h = host("cam.invalid");
    let doc = "<?xml version=\"1.0\"?><!DOCTYPE e [<!ENTITY a \"http://cam.invalid/p\">]><env:Envelope xmlns:env=\"x\"><env:Body><CreatePullPointSubscriptionResponse><SubscriptionReference><Address>&a;</Address></SubscriptionReference></CreatePullPointSubscriptionResponse></env:Body></env:Envelope>";
    assert_eq!(
        parse_create_pull_point_response(doc.as_bytes(), &h).map(|_| ()),
        Err(OnvifError::DocType)
    );
}

// ---- notifications ----

fn note(topic: &str, attrs: &str, inner: &str) -> String {
    format!(
        "<wsnt:NotificationMessage><wsnt:Topic>{topic}</wsnt:Topic><wsnt:Message><tt:Message {attrs}>{inner}</tt:Message></wsnt:Message></wsnt:NotificationMessage>"
    )
}

fn good() -> String {
    note(
        "tns1:RuleEngine/CellMotionDetector/Motion",
        r#"UtcTime="2024-01-02T03:04:05Z" PropertyOperation="Changed""#,
        r#"<tt:Source><tt:SimpleItem Value="vsc" Name="VideoSourceConfigurationToken"/></tt:Source><tt:Data><tt:SimpleItem Value="true" Name="IsMotion"/></tt:Data>"#,
    )
}

fn bad() -> String {
    note("bad topic", "", "")
}

fn pull(notes: &str) -> String {
    env(&format!(
        "<tev:PullMessagesResponse>{notes}</tev:PullMessagesResponse>"
    ))
}

#[test]
fn invalid_notifications_consume_the_read_budget_and_the_rest_is_truncated() {
    let mut s = bad().repeat(MAX_NOTIFICATIONS);
    s.push_str(&good().repeat(3));
    let m = parse_pull_messages_response(pull(&s).as_bytes()).unwrap();
    assert_eq!(m.notifications.len(), 0);
    assert_eq!(m.invalid, MAX_NOTIFICATIONS);
    assert_eq!(m.truncated, 3);
}

#[test]
fn counts_add_up_for_mixed_replies() {
    for (g, b) in [
        (0, 0),
        (1, 0),
        (0, 1),
        (63, 1),
        (64, 0),
        (40, 40),
        (10, 100),
    ] {
        let mut s = String::new();
        for i in 0..(g + b) {
            s.push_str(&if i % 2 == 0 && i / 2 < b || i >= 2 * g {
                bad()
            } else {
                good()
            });
        }
        let m = parse_pull_messages_response(pull(&s).as_bytes());
        let Ok(m) = m else { continue };
        assert_eq!(
            m.notifications.len() + m.invalid + m.truncated,
            g + b,
            "{g} good {b} bad"
        );
        assert!(m.notifications.len() + m.invalid <= MAX_NOTIFICATIONS);
    }
}

#[test]
fn non_notification_siblings_are_not_counted() {
    let s = format!(
        "<tev:CurrentTime>2024-01-02T03:04:05Z</tev:CurrentTime>{}<x:Other xmlns:x=\"x\"/>{}",
        good(),
        "<wsnt:Wrapper><wsnt:NotificationMessage/></wsnt:Wrapper>"
    );
    let m = parse_pull_messages_response(pull(&s).as_bytes()).unwrap();
    assert_eq!((m.notifications.len(), m.invalid, m.truncated), (1, 0, 0));
}

#[test]
fn utc_time_shape_table() {
    let rows: &[(&str, bool)] = &[
        ("2024-01-02T03:04:05Z", true),
        ("2024-01-02T03:04:05.1Z", true),
        ("2024-01-02T03:04:05.123456789Z", true),
        ("2024-01-02T03:04:05.1234567890Z", false),
        ("2024-01-02T03:04:05.Z", false),
        ("2024-01-02T03:04:05", false),
        ("2024-01-02t03:04:05Z", false),
        ("2024-01-02T03:04:05z", false),
        ("2024-01-02 03:04:05Z", false),
        ("2024-01-02T03:04:05ZZ", false),
        ("2024-01-02T03:04:05Z ", false),
        ("+2024-01-02T03:04:05Z", false),
        ("2024-1-02T03:04:05Z", false),
        ("2024-01-02T03:04:05\u{ff3a}", false),
        ("\u{0662}024-01-02T03:04:05Z", false),
        ("2024-01-02T03:04:05.\u{0661}Z", false),
        ("", false),
    ];
    for (t, ok) in rows {
        let s = note("tns1:a", &format!("UtcTime=\"{t}\""), "");
        let m = parse_pull_messages_response(pull(&s).as_bytes()).unwrap();
        // Round-2 ruling: a malformed time keeps the event with no time and counts `bad_time`.
        assert_eq!(m.notifications.len(), 1, "{t:?}");
        assert_eq!(m.bad_time, usize::from(!*ok), "{t:?}");
        assert_eq!(m.notifications[0].utc_time.is_some(), *ok, "{t:?}");
        if *ok {
            assert_eq!(m.notifications[0].utc_time.as_ref().unwrap().as_str(), *t);
        }
    }
}

#[test]
fn simple_item_attribute_lookalikes_are_not_read() {
    // `name`/`value` (lower case) and prefixed `x:Name` are not the `Name` and `Value` attributes.
    for item in [
        r#"<tt:SimpleItem name="IsMotion" value="true"/>"#,
        r#"<tt:SimpleItem xmlns:x="x" x:Name="IsMotion" x:Value="true"/>"#,
        r#"<tt:SimpleItem Name="IsMotion"/>"#,
        r#"<tt:SimpleItem Value="true"/>"#,
        r#"<tt:SimpleItem Name="" Value="true"/>"#,
        r#"<tt:SimpleItem Name="Is Motion" Value="true"/>"#,
        r#"<tt:SimpleItem Name="IsMotion" Value="tr&#x202E;ue"/>"#,
        r#"<tt:SimpleItem Name="IsMotion" Value="tr&#x85;ue"/>"#,
        r#"<tt:SimpleItem Name="IsMotion" Value="tr&#10;ue"/>"#,
    ] {
        let s = note("tns1:a", "", &format!("<tt:Data>{item}</tt:Data>"));
        let m = parse_pull_messages_response(pull(&s).as_bytes()).unwrap();
        let got = m.notifications.first().and_then(|n| n.data("IsMotion"));
        assert_eq!(got, None, "{item}");
    }
}

#[test]
fn simple_item_name_is_not_mistaken_from_its_children_or_parent() {
    // A `Name`/`Value` on the group or on `tt:Message` does not become an item.
    let s = note(
        "tns1:a",
        r#"Name="IsMotion" Value="true""#,
        r#"<tt:Data Name="IsMotion" Value="true"><tt:ElementItem Name="IsMotion"><x Value="true"/></tt:ElementItem></tt:Data>"#,
    );
    let m = parse_pull_messages_response(pull(&s).as_bytes()).unwrap();
    assert_eq!(m.notifications.len(), 1);
    assert_eq!(m.notifications[0].data("IsMotion"), None);
    assert_eq!(m.notifications[0].data_items, Vec::new());
}

#[test]
fn renew_and_unsubscribe_respect_the_caps() {
    let deep = format!(
        "{}{}",
        "<a>".repeat(MAX_DEPTH_PLUS),
        "</a>".repeat(MAX_DEPTH_PLUS)
    );
    let wide = "<a/>".repeat(5000);
    for body in [deep, wide] {
        let r = env(&format!("<wsnt:RenewResponse>{body}</wsnt:RenewResponse>"));
        assert!(parse_renew_response(r.as_bytes()).is_err());
        let u = env(&format!(
            "<wsnt:UnsubscribeResponse>{body}</wsnt:UnsubscribeResponse>"
        ));
        assert!(parse_unsubscribe_response(u.as_bytes()).is_err());
        let p = env(&format!(
            "<tev:PullMessagesResponse>{body}</tev:PullMessagesResponse>"
        ));
        assert!(parse_pull_messages_response(p.as_bytes()).is_err());
        let c = create_raw(&body);
        assert!(parse_create_pull_point_response(c.as_bytes(), &host("cam.invalid")).is_err());
    }
    let big = format!("<!--{}-->", "x".repeat(1024 * 1024));
    let r = env(&format!("<wsnt:RenewResponse/>{big}"));
    assert_eq!(
        parse_renew_response(r.as_bytes()),
        Err(OnvifError::BodyTooLarge)
    );
}

const MAX_DEPTH_PLUS: usize = wardenlens_onvif::MAX_DEPTH + 1;
