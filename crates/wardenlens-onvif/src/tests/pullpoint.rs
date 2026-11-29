//! `pullpoint`: requests, the subscription address (TEST-9: one row per refusal form and a
//! property over hostile components) and notifications. Addresses are 192.0.2.x and `*.invalid`.

use proptest::prelude::*;
use secrecy::SecretString;
use wardenlens_core::camera::{Credential, Host};

use crate::AddressRefusal as R;
use crate::pullpoint::*;
use crate::{MAX_BODY_BYTES, MAX_DEPTH, MAX_ELEMENTS, OnvifError};

fn cred() -> Credential {
    Credential::new("user<&>\"'", SecretString::from("pw-sentinel"))
}

fn text(r: &PullPointRequest) -> String {
    String::from_utf8(r.envelope.to_vec()).unwrap_or_default()
}

fn between<'a>(s: &'a str, a: &str, b: &str) -> &'a str {
    let from = s.find(a).map_or(0, |i| i + a.len());
    let rest = s.get(from..).unwrap_or_default();
    rest.get(..rest.find(b).unwrap_or(rest.len()))
        .unwrap_or_default()
}

// ---- requests ----

#[test]
fn four_requests_have_distinct_actions_and_bodies() {
    let c = cred();
    let create = create_pull_point_request(Some(&c), None).unwrap();
    let pull = pull_messages_request(Some(&c), 10).unwrap();
    let renew = renew_request(Some(&c)).unwrap();
    let unsub = unsubscribe_request(Some(&c)).unwrap();
    assert!(text(&create).contains("<tev:CreatePullPointSubscription "));
    assert!(text(&create).contains("<tev:InitialTerminationTime>PT60S<"));
    assert!(text(&pull).contains("<tev:PullMessages "));
    assert!(text(&renew).contains("<wsnt:Renew "));
    assert!(text(&renew).contains("<wsnt:TerminationTime>PT60S<"));
    assert!(text(&unsub).contains("<wsnt:Unsubscribe "));
    let actions = [create.action, pull.action, renew.action, unsub.action];
    for (i, a) in actions.iter().enumerate() {
        assert!(a.starts_with("http://"));
        assert!(!actions.iter().skip(i + 1).any(|b| a == b), "{a}");
    }
    assert!(
        create
            .action
            .ends_with("/CreatePullPointSubscriptionRequest")
    );
    assert!(pull.action.ends_with("/PullMessagesRequest"));
    assert!(renew.action.ends_with("/RenewRequest"));
    assert!(unsub.action.ends_with("/UnsubscribeRequest"));
}

#[test]
fn every_request_is_well_formed_xml_with_escaped_user_and_no_password() {
    let c = cred();
    for r in [
        create_pull_point_request(Some(&c), Some("tns1:A<&>\"'/B")).unwrap(),
        pull_messages_request(Some(&c), 5).unwrap(),
        renew_request(Some(&c)).unwrap(),
        unsubscribe_request(Some(&c)).unwrap(),
    ] {
        let t = text(&r);
        assert!(t.contains("<wsse:Username>user&lt;&amp;&gt;&quot;&apos;</wsse:Username>"));
        assert!(!t.contains("pw-sentinel"));
        assert!(t.contains("<wsse:Password Type="));
        // Well-formed: the crate's own parser reads it back.
        assert!(crate::soap::Doc::parse(&r.envelope).is_ok(), "{t}");
    }
}

#[test]
fn security_header_is_fresh_per_request_for_every_builder() {
    let c = cred();
    let builders: [fn(&Credential) -> PullPointRequest; 4] = [
        |c| create_pull_point_request(Some(c), None).unwrap(),
        |c| pull_messages_request(Some(c), 5).unwrap(),
        |c| renew_request(Some(c)).unwrap(),
        |c| unsubscribe_request(Some(c)).unwrap(),
    ];
    for build in builders {
        let (a, b) = (text(&build(&c)), text(&build(&c)));
        let nonce = |s: &str| between(s, "Base64Binary\">", "</wsse:Nonce>").to_owned();
        assert_ne!(nonce(&a), "");
        assert_ne!(nonce(&a), nonce(&b));
        let digest = |s: &str| between(s, "PasswordDigest\">", "<").to_owned();
        assert_ne!(digest(&a), "");
        assert_ne!(digest(&a), digest(&b));
    }
}

#[test]
fn request_debug_shows_only_action_and_length() {
    let c = cred();
    for r in [
        create_pull_point_request(Some(&c), Some("tns1:A/B")).unwrap(),
        pull_messages_request(Some(&c), 5).unwrap(),
        renew_request(Some(&c)).unwrap(),
        unsubscribe_request(Some(&c)).unwrap(),
    ] {
        let t = text(&r);
        let dbg = format!("{r:?}");
        for secret in [
            between(&t, "<wsse:Username>", "<"),
            between(&t, "Base64Binary\">", "<"),
            between(&t, "PasswordDigest\">", "<"),
            between(&t, "<wsu:Created>", "<"),
        ] {
            assert_ne!(secret, "");
            assert!(!dbg.contains(secret), "{dbg}");
        }
        assert_eq!(
            dbg,
            format!(
                "PullPointRequest {{ action: {:?}, envelope: <redacted, {} bytes> }}",
                r.action,
                r.envelope.len()
            )
        );
    }
}

#[test]
fn no_credential_means_no_security_header() {
    for r in [
        create_pull_point_request(None, None).unwrap(),
        pull_messages_request(None, 1).unwrap(),
        renew_request(None).unwrap(),
        unsubscribe_request(None).unwrap(),
    ] {
        assert!(!text(&r).contains("Security"));
    }
}

#[test]
fn unsendable_user_is_refused_by_every_request() {
    let bad = Credential::new("a\u{1}b", SecretString::from("pw"));
    let e = Err(OnvifError::UserNotXmlSafe);
    assert_eq!(create_pull_point_request(Some(&bad), None).map(|_| ()), e);
    assert_eq!(pull_messages_request(Some(&bad), 1).map(|_| ()), e);
    assert_eq!(renew_request(Some(&bad)).map(|_| ()), e);
    assert_eq!(unsubscribe_request(Some(&bad)).map(|_| ()), e);
}

#[test]
fn filter_is_escaped_and_bounded() {
    let r = create_pull_point_request(None, Some("tns1:A<&>/B")).unwrap();
    assert!(text(&r).contains(">tns1:A&lt;&amp;&gt;/B</wsnt:TopicExpression>"));
    let ok = create_pull_point_request(None, Some("tns1:RuleEngine/CellMotionDetector/Motion"));
    assert!(text(&ok.unwrap()).contains("ConcreteSet"));
    let bad = Err(OnvifError::InvalidField {
        field: "TopicExpression",
    });
    assert_eq!(create_pull_point_request(None, Some("")).map(|_| ()), bad);
    assert_eq!(
        create_pull_point_request(None, Some("a\u{0}b")).map(|_| ()),
        bad
    );
    let at = "a".repeat(MAX_FILTER_LEN);
    assert!(create_pull_point_request(None, Some(&at)).is_ok());
    let over = "a".repeat(MAX_FILTER_LEN + 1);
    assert_eq!(
        create_pull_point_request(None, Some(&over)).map(|_| ()),
        bad
    );
}

#[test]
fn pull_timeout_is_pt5s_and_limit_is_bounded() {
    assert_eq!(PULL_TIMEOUT, "PT5S");
    let limit = |n: u16| {
        let t = text(&pull_messages_request(None, n).unwrap());
        assert!(t.contains("<tev:Timeout>PT5S</tev:Timeout>"));
        between(&t, "<tev:MessageLimit>", "<").to_owned()
    };
    assert_eq!(limit(0), "1");
    assert_eq!(limit(1), "1");
    assert_eq!(limit(64 - 1), "63");
    assert_eq!(limit(64), "64");
    assert_eq!(limit(65), "64");
    assert_eq!(limit(u16::MAX), "64");
    assert_eq!(MAX_NOTIFICATIONS, 64);
}

// ---- the subscription address ----

fn host(h: &str) -> Host {
    Host::new(h).unwrap()
}

fn addr(a: &str, configured: &str) -> Result<(u16, String), OnvifError> {
    parse_subscription_address(a, &host(configured)).map(|p| (p.port().get(), p.path().to_owned()))
}

fn refused(why: R) -> Result<(u16, String), OnvifError> {
    Err(OnvifError::SubscriptionAddress(why))
}

#[test]
fn accepted_addresses() {
    let rows: [(&str, &str, u16, &str); 14] = [
        (
            "http://cam.invalid:2020/event-1",
            "cam.invalid",
            2020,
            "/event-1",
        ),
        ("http://cam.invalid/event-1", "cam.invalid", 80, "/event-1"),
        ("HTTP://cam.invalid/e", "cam.invalid", 80, "/e"),
        ("http://CaM.InVaLiD:8080/E", "cam.invalid", 8080, "/E"),
        ("http://cam.invalid/e", "CAM.invalid", 80, "/e"),
        (
            "http://192.0.2.7:1/onvif/Events/Sub_1",
            "192.0.2.7",
            1,
            "/onvif/Events/Sub_1",
        ),
        ("http://192.0.2.7:65535/a", "192.0.2.7", 65535, "/a"),
        ("http://192.0.2.7:00080/a", "192.0.2.7", 80, "/a"),
        ("http://cam.invalid/", "cam.invalid", 80, "/"),
        ("http://cam.invalid", "cam.invalid", 80, "/"),
        ("http://cam.invalid:2020", "cam.invalid", 2020, "/"),
        ("http://cam.invalid?Idx=0", "cam.invalid", 80, "/"),
        ("http://cam.invalid/e?x=1", "cam.invalid", 80, "/e"),
        (
            "http://cam.invalid:80/onvif/Subscription?Idx=00_0",
            "cam.invalid",
            80,
            "/onvif/Subscription",
        ),
    ];
    for (a, cfg, port, path) in rows {
        assert_eq!(addr(a, cfg), Ok((port, path.to_owned())), "{a}");
    }
}

#[test]
fn request_target_joins_path_and_query() {
    let h = host("cam.invalid");
    let t = |a: &str| {
        let p = parse_subscription_address(a, &h).unwrap();
        (p.request_target(), p.query().map(str::to_owned))
    };
    assert_eq!(t("http://cam.invalid/e"), ("/e".to_owned(), None));
    assert_eq!(t("http://cam.invalid"), ("/".to_owned(), None));
    assert_eq!(
        t("http://cam.invalid/e?Idx=0"),
        ("/e?Idx=0".to_owned(), Some("Idx=0".to_owned()))
    );
    assert_eq!(
        t("http://cam.invalid?Idx=0"),
        ("/?Idx=0".to_owned(), Some("Idx=0".to_owned()))
    );
    // The first `?` splits; every query byte of the pass-list is accepted.
    let all = "AZaz09._~=&+,;:!$'()*-";
    assert_eq!(
        t(&format!("http://cam.invalid/e?{all}")).1.as_deref(),
        Some(all)
    );
    let at = "q".repeat(254);
    assert_eq!(
        addr(&format!("http://cam.invalid/?{at}"), "cam.invalid"),
        Ok((80, "/".to_owned()))
    );
    assert!(
        parse_subscription_address(&format!("http://cam.invalid/a?{}", "q".repeat(253)), &h)
            .is_ok()
    );
    assert!(
        parse_subscription_address(&format!("http://cam.invalid/a?{}", "q".repeat(254)), &h)
            .is_err()
    );
    assert!(
        addr(
            &format!("http://cam.invalid/?{}", "q".repeat(255)),
            "cam.invalid"
        )
        .is_err()
    );
}

#[test]
#[expect(clippy::too_many_lines, reason = "a data table of cases")]
fn every_refusal_form() {
    let c = "cam.invalid";
    let long_path = format!("http://cam.invalid/{}", "a".repeat(2048));
    let at_2048 = format!("http://cam.invalid/{}", "a".repeat(2048 - 19));
    let over_2048 = format!("http://cam.invalid/{}", "a".repeat(2048 - 18));
    assert_eq!(at_2048.len(), MAX_ADDRESS_LEN);
    assert_eq!(over_2048.len(), MAX_ADDRESS_LEN + 1);
    let rows: Vec<(String, &str, R)> = vec![
        // scheme
        ("https://cam.invalid/e".into(), c, R::Scheme),
        ("rtsp://cam.invalid/e".into(), c, R::Scheme),
        ("ftp://cam.invalid/e".into(), c, R::Scheme),
        ("cam.invalid/e".into(), c, R::Scheme),
        ("//cam.invalid/e".into(), c, R::Scheme),
        (String::new(), c, R::Scheme),
        ("http:/cam.invalid/e".into(), c, R::Scheme),
        ("httpx://cam.invalid/e".into(), c, R::Scheme),
        // userinfo
        ("http://user:pw@cam.invalid/e".into(), c, R::Userinfo),
        ("http://user@cam.invalid/e".into(), c, R::Userinfo),
        ("http://@cam.invalid/e".into(), c, R::Userinfo),
        ("http://cam.invalid@evil.invalid/e".into(), c, R::Userinfo),
        ("http://evil.invalid@cam.invalid/e".into(), c, R::Userinfo),
        ("http://a@b@cam.invalid/e".into(), c, R::Userinfo),
        // fragment
        ("http://cam.invalid/e#f".into(), c, R::Fragment),
        ("http://cam.invalid#f/e".into(), c, R::Fragment),
        ("http://cam.invalid/e#".into(), c, R::Fragment),
        // IPv6 literal
        (
            "http://[2001:db8::1]/e".into(),
            "2001:db8::1",
            R::Ipv6Literal,
        ),
        ("http://[2001:db8::1]:80/e".into(), c, R::Ipv6Literal),
        ("http://[::1/e".into(), c, R::Ipv6Literal),
        ("http://::1/e".into(), c, R::Ipv6Literal),
        ("http://2001:db8::1/e".into(), c, R::Ipv6Literal),
        ("http://cam.invalid:80:80/e".into(), c, R::Ipv6Literal),
        ("http://cam.invalid]/e".into(), c, R::Ipv6Literal),
        // empty host
        ("http:///e".into(), c, R::EmptyHost),
        ("http://:80/e".into(), c, R::EmptyHost),
        ("http://".into(), c, R::EmptyHost),
        ("http://?x".into(), c, R::EmptyHost),
        // host encoding
        ("http://c%61m.invalid/e".into(), c, R::HostEncoding),
        ("http://%63am.invalid/e".into(), c, R::HostEncoding),
        (
            "http://cam.invalid%2f.evil.invalid/e".into(),
            c,
            R::HostEncoding,
        ),
        ("http://c\u{e4}m.invalid/e".into(), c, R::HostEncoding),
        ("http://cam.invalid\u{ff0e}x/e".into(), c, R::HostEncoding),
        ("http://cam .invalid/e".into(), c, R::HostEncoding),
        ("http://cam\\.invalid/e".into(), c, R::HostEncoding),
        ("http://cam*.invalid/e".into(), c, R::HostEncoding),
        // other host
        ("http://evil.invalid/e".into(), c, R::HostMismatch),
        (
            "http://cam.invalid.evil.invalid/e".into(),
            c,
            R::HostMismatch,
        ),
        ("http://xcam.invalid/e".into(), c, R::HostMismatch),
        ("http://am.invalid/e".into(), c, R::HostMismatch),
        ("http://cam.invalid./e".into(), c, R::HostMismatch),
        ("http://192.0.2.8/e".into(), "192.0.2.7", R::HostMismatch),
        ("http://192.0.2.007/e".into(), "192.0.2.7", R::HostMismatch),
        ("http://cam.invalid/e".into(), "192.0.2.7", R::HostMismatch),
        ("http://192.0.2.7/e".into(), c, R::HostMismatch),
        (
            "http://cam.invalid/e".into(),
            "2001:db8::1",
            R::HostMismatch,
        ),
        // port
        ("http://cam.invalid:/e".into(), c, R::Port),
        ("http://cam.invalid:0/e".into(), c, R::Port),
        ("http://cam.invalid:65536/e".into(), c, R::Port),
        ("http://cam.invalid:100000/e".into(), c, R::Port),
        ("http://cam.invalid:00000/e".into(), c, R::Port),
        ("http://cam.invalid:000080/e".into(), c, R::Port),
        ("http://cam.invalid:+80/e".into(), c, R::Port),
        ("http://cam.invalid:-1/e".into(), c, R::Port),
        ("http://cam.invalid:http/e".into(), c, R::Port),
        ("http://cam.invalid:8 0/e".into(), c, R::Syntax),
        ("http://cam.invalid:8x/e".into(), c, R::Port),
        // path
        ("http://cam.invalid/e?a%41".into(), c, R::Query),
        ("http://cam.invalid/e??".into(), c, R::Query),
        ("http://cam.invalid/e?a?b".into(), c, R::Query),
        ("http://cam.invalid/e?a/b".into(), c, R::Query),
        ("http://cam.invalid/e?".into(), c, R::Query),
        ("http://cam.invalid?".into(), c, R::Query),
        ("http://cam.invalid/e?a@b".into(), c, R::Query),
        ("http://cam.invalid/e?a\\b".into(), c, R::Query),
        ("http://cam.invalid/e?a[b".into(), c, R::Query),
        ("http://cam.invalid/e?a\"b".into(), c, R::Query),
        ("http://cam.invalid/e?a<b".into(), c, R::Query),
        ("http://cam.invalid/e?a|b".into(), c, R::Query),
        ("http://cam.invalid/e?a{b".into(), c, R::Query),
        ("http://cam.invalid/e?\u{e4}".into(), c, R::Syntax),
        ("http://cam.invalid/e? ".into(), c, R::Syntax),
        ("http://cam.invalid/e?a b".into(), c, R::Syntax),
        ("http://cam.invalid/e?a\r\nb".into(), c, R::Syntax),
        (
            format!(
                "http://cam.invalid/e?{}",
                "q".repeat(crate::MAX_SERVICE_PATH_LEN + 1)
            ),
            c,
            R::Query,
        ),
        (
            format!("http://cam.invalid/{}?q", "a".repeat(255)),
            c,
            R::Query,
        ),
        (
            format!("http://cam.invalid/{}?q", "a".repeat(256)),
            c,
            R::Path,
        ),
        ("http://cam.invalid/e?x=1#f".into(), c, R::Fragment),
        ("http://cam.invalid/e%2f?x=1".into(), c, R::Path),
        ("http://cam.invalid/e%2f".into(), c, R::Path),
        ("http://cam.invalid/../e".into(), c, R::Path),
        ("http://cam.invalid//e".into(), c, R::Path),
        ("http://cam.invalid/a@b".into(), c, R::Path),
        (long_path, c, R::Syntax),
        // length and bytes
        (at_2048, c, R::Path),
        (over_2048, c, R::Syntax),
        ("http://cam.invalid/e e".into(), c, R::Syntax),
        ("http://cam.invalid/e\n".into(), c, R::Syntax),
        ("http://cam.invalid/\u{e4}".into(), c, R::Syntax),
        ("http://cam.invalid/e\u{0}".into(), c, R::Syntax),
    ];
    for (a, cfg, why) in rows {
        assert_eq!(addr(&a, cfg), refused(why), "{a:?} against {cfg}");
    }
}

#[test]
fn refusals_never_echo_the_address() {
    let secret = "SECRET-SENTINEL";
    for a in [
        format!("http://{secret}:{secret}@cam.invalid/e"),
        format!("http://{secret}.invalid/e"),
        format!("https://{secret}/e"),
        format!("http://cam.invalid/e?{secret}%"),
        format!("http://cam.invalid:{secret}/e"),
    ] {
        let e = parse_subscription_address(&a, &host("cam.invalid"))
            .map(|_| ())
            .unwrap_err();
        for t in [format!("{e}"), format!("{e:?}")] {
            assert!(!t.contains(secret) && !t.contains("cam.invalid"), "{t}");
        }
    }
}

proptest! {
    /// TEST-9 / P4: well-formed address shape with hostile text in each component. An accepted
    /// address has exactly the configured host, no userinfo, fragment, bracket or percent.
    #[test]
    fn hostile_components(
        user in "[^/]{0,6}", h in prop_oneof![".{0,16}", "[Cc][Aa][Mm]\\.invalid"], port in prop_oneof![".{0,7}", "[0-9]{1,5}"], path in prop_oneof!["/.{0,24}", "/[a-z]{1,8}"],
        with_user in any::<bool>(), upper in any::<bool>(),
    ) {
        let u = if with_user { format!("{user}@") } else { String::new() };
        let h = if upper { h.to_ascii_uppercase() } else { h };
        let a = format!("http://{u}{h}:{port}{path}");
        if let Ok(p) = parse_subscription_address(&a, &host("cam.invalid")) {
            let body = &a["http://".len()..];
            let authority = &body[..body.find('/').unwrap_or(body.len())];
            prop_assert!(!authority.contains('@'));
            prop_assert!(!a.contains(['#', '[', '%']));
            prop_assert!(authority.to_ascii_lowercase().starts_with("cam.invalid"));
            prop_assert!(p.path().starts_with('/'));
        }
    }

    /// The configured host decides, whatever it is: any accepted address names it exactly.
    #[test]
    fn host_is_the_only_one_accepted(h in "[A-Za-z0-9.-]{1,20}", cfg in "[a-z0-9]{1,8}\\.invalid") {
        let configured = host(&cfg);
        let a = format!("http://{h}/p");
        let accepted = parse_subscription_address(&a, &configured).is_ok();
        prop_assert_eq!(accepted, h.eq_ignore_ascii_case(&cfg));
    }

    /// An accepted query holds only pass-list bytes; the request target never has CR, LF, space,
    /// `#` or `%`, and has exactly one `?` at most.
    #[test]
    fn accepted_query_and_target_are_clean(q in prop_oneof![".{0,40}", "[A-Za-z0-9._~=&+,;:!$'()*-]{1,40}"], p in prop_oneof!["/[a-z/]{0,10}", Just(String::new())]) {
        let a = format!("http://cam.invalid{p}?{q}");
        if let Ok(x) = parse_subscription_address(&a, &host("cam.invalid")) {
            let query = x.query().unwrap_or_default();
            prop_assert!(!query.is_empty() && query.len() < crate::MAX_SERVICE_PATH_LEN);
            prop_assert!(query.bytes().all(|b| b.is_ascii_alphanumeric() || b"._~=&+,;:!$'()*-".contains(&b)));
            let t = x.request_target();
            prop_assert!(!t.contains(['\r', '\n', ' ', '#', '%']));
            prop_assert!(t.matches('?').count() <= 1 && t.starts_with('/'));
        }
    }

    #[test]
    fn arbitrary_address_text_never_panics(a in ".{0,3000}") {
        let _ = parse_subscription_address(&a, &host("cam.invalid"));
    }
}

// ---- replies ----

fn env(body: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><env:Envelope xmlns:env="http://www.w3.org/2003/05/soap-envelope" xmlns:tev="http://www.onvif.org/ver10/events/wsdl" xmlns:wsnt="http://docs.oasis-open.org/wsn/b-2" xmlns:wsa="http://www.w3.org/2005/08/addressing" xmlns:tt="http://www.onvif.org/ver10/schema" xmlns:tns1="http://www.onvif.org/ver10/topics"><env:Body>{body}</env:Body></env:Envelope>"#
    )
}

fn create_reply(address: &str) -> String {
    env(&format!(
        "<tev:CreatePullPointSubscriptionResponse><tev:SubscriptionReference><wsa:Address>{address}</wsa:Address></tev:SubscriptionReference><wsnt:CurrentTime>2024-01-01T00:00:00Z</wsnt:CurrentTime></tev:CreatePullPointSubscriptionResponse>"
    ))
}

#[test]
fn create_response_returns_a_checked_address() {
    let h = host("192.0.2.7");
    let p = parse_create_pull_point_response(
        create_reply("  http://192.0.2.7:2020/event-1\n").as_bytes(),
        &h,
    )
    .unwrap();
    assert_eq!((p.port().get(), p.path()), (2020, "/event-1"));
    for (bad, why) in [
        ("http://192.0.2.99:2020/event-1", R::HostMismatch),
        ("http://user:pw@192.0.2.7/e", R::Userinfo),
        ("https://192.0.2.7/e", R::Scheme),
        ("http://[2001:db8::1]/e", R::Ipv6Literal),
        ("http://192.0.2.7/e#f", R::Fragment),
        ("", R::Scheme),
    ] {
        assert_eq!(
            parse_create_pull_point_response(create_reply(bad).as_bytes(), &h).map(|_| ()),
            Err(OnvifError::SubscriptionAddress(why)),
            "{bad}"
        );
    }
}

#[test]
fn create_response_structure_errors() {
    let h = host("192.0.2.7");
    let no_addr = env(
        "<tev:CreatePullPointSubscriptionResponse><tev:SubscriptionReference/></tev:CreatePullPointSubscriptionResponse>",
    );
    assert_eq!(
        parse_create_pull_point_response(no_addr.as_bytes(), &h).map(|_| ()),
        Err(OnvifError::MissingElement { element: "Address" })
    );
    let wrong = env("<tev:RenewResponse/>");
    assert!(matches!(
        parse_create_pull_point_response(wrong.as_bytes(), &h),
        Err(OnvifError::MissingElement { .. })
    ));
    // An address over the text cap is refused, not truncated into something valid.
    let long = format!("http://192.0.2.7/{}", "a".repeat(5000));
    assert_eq!(
        parse_create_pull_point_response(create_reply(&long).as_bytes(), &h).map(|_| ()),
        Err(OnvifError::SubscriptionAddress(R::Syntax))
    );
    // Entities are resolved before the check: `&#64;` is an `@`.
    assert_eq!(
        parse_create_pull_point_response(create_reply("http://u&#64;192.0.2.7/e").as_bytes(), &h)
            .map(|_| ()),
        Err(OnvifError::SubscriptionAddress(R::Userinfo))
    );
    let fault =
        env("<env:Fault><env:Code><env:Value>env:Receiver</env:Value></env:Code></env:Fault>");
    assert_eq!(
        parse_create_pull_point_response(fault.as_bytes(), &h).map(|_| ()),
        Err(OnvifError::SoapFault)
    );
}

#[test]
fn renew_and_unsubscribe_responses() {
    assert_eq!(
        parse_renew_response(env("<wsnt:RenewResponse/>").as_bytes()),
        Ok(())
    );
    assert_eq!(
        parse_unsubscribe_response(env("<wsnt:UnsubscribeResponse/>").as_bytes()),
        Ok(())
    );
    // Each accepts only its own response.
    assert!(parse_renew_response(env("<wsnt:UnsubscribeResponse/>").as_bytes()).is_err());
    assert!(parse_unsubscribe_response(env("<wsnt:RenewResponse/>").as_bytes()).is_err());
    let denied = env(
        "<env:Fault><env:Code><env:Subcode><env:Value>ter:NotAuthorized</env:Value></env:Subcode></env:Code></env:Fault>",
    );
    assert_eq!(
        parse_renew_response(denied.as_bytes()),
        Err(OnvifError::NotAuthorized)
    );
    assert_eq!(
        parse_unsubscribe_response(denied.as_bytes()),
        Err(OnvifError::NotAuthorized)
    );
}

fn items(tag: &str, list: &[(&str, &str)], value_first: bool) -> String {
    let inner: String = list
        .iter()
        .map(|(n, v)| {
            if value_first {
                format!(r#"<tt:SimpleItem Value="{v}" Name="{n}"/>"#)
            } else {
                format!(r#"<tt:SimpleItem Name="{n}" Value="{v}"/>"#)
            }
        })
        .collect();
    format!("<tt:{tag}>{inner}</tt:{tag}>")
}

fn note_with(topic: &str, attrs: &str, source: &str, data: &str) -> String {
    format!(
        "<wsnt:NotificationMessage><wsnt:Topic Dialect=\"http://www.onvif.org/ver10/tev/topicExpression/ConcreteSet\">{topic}</wsnt:Topic>\
         <wsnt:Message><tt:Message {attrs}>{source}{data}</tt:Message></wsnt:Message></wsnt:NotificationMessage>"
    )
}

const MOTION: &str = "tns1:RuleEngine/CellMotionDetector/Motion";

fn note(value_first: bool) -> String {
    note_with(
        MOTION,
        r#"UtcTime="2024-01-02T03:04:05.250Z" PropertyOperation="Changed""#,
        &items(
            "Source",
            &[
                ("VideoSourceConfigurationToken", "vsc_1"),
                ("Rule", "MyMotionDetectorRule"),
            ],
            value_first,
        ),
        &items("Data", &[("IsMotion", "true")], value_first),
    )
}

fn pull_reply(notes: &str) -> String {
    env(&format!(
        "<tev:PullMessagesResponse><tev:CurrentTime>2024-01-02T03:04:06Z</tev:CurrentTime><tev:TerminationTime>2024-01-02T03:05:06Z</tev:TerminationTime>{notes}</tev:PullMessagesResponse>"
    ))
}

#[test]
fn notification_items_by_name_in_either_attribute_order() {
    for value_first in [false, true] {
        let r = parse_pull_messages_response(pull_reply(&note(value_first)).as_bytes()).unwrap();
        assert_eq!((r.truncated, r.invalid), (0, 0));
        let [n] = r.notifications.as_slice() else {
            panic!("expected one notification, got {}", r.notifications.len());
        };
        assert_eq!(n.topic, MOTION);
        assert_eq!(n.property_operation, Some(PropertyOperation::Changed));
        assert_eq!(
            n.utc_time.as_ref().map(UtcTime::as_str),
            Some("2024-01-02T03:04:05.250Z")
        );
        assert_eq!(n.source("Rule"), Some("MyMotionDetectorRule"));
        assert_eq!(n.source("VideoSourceConfigurationToken"), Some("vsc_1"));
        assert_eq!(n.data("IsMotion"), Some("true"));
        // Names are looked up in their own group only.
        assert_eq!(n.data("Rule"), None);
        assert_eq!(n.source("IsMotion"), None);
        assert_eq!(n.source("rule"), None);
    }
}

#[test]
fn duplicate_item_names_first_wins_and_duplicate_attributes_are_malformed() {
    let dup = note_with(
        MOTION,
        "",
        &items("Source", &[("A", "first"), ("A", "second")], false),
        "",
    );
    let r = parse_pull_messages_response(pull_reply(&dup).as_bytes()).unwrap();
    assert_eq!(r.notifications[0].source("A"), Some("first"));
    assert_eq!(r.notifications[0].source_items.len(), 2);
    let attr = note_with(
        MOTION,
        "",
        r#"<tt:Source><tt:SimpleItem Name="A" Value="1" Name="B"/></tt:Source>"#,
        "",
    );
    assert!(matches!(
        parse_pull_messages_response(pull_reply(&attr).as_bytes()),
        Err(OnvifError::Malformed { .. })
    ));
}

#[test]
fn optional_parts_and_property_operations() {
    for (attr, want) in [
        ("Initialized", Some(PropertyOperation::Initialized)),
        ("Changed", Some(PropertyOperation::Changed)),
        ("Deleted", Some(PropertyOperation::Deleted)),
    ] {
        let n = note_with(MOTION, &format!(r#"PropertyOperation="{attr}""#), "", "");
        let r = parse_pull_messages_response(pull_reply(&n).as_bytes()).unwrap();
        assert_eq!(r.notifications[0].property_operation, want);
        assert_eq!(r.notifications[0].utc_time, None);
        assert_eq!(r.notifications[0].source_items.len(), 0);
    }
    let none = parse_pull_messages_response(pull_reply(&note_with(MOTION, "", "", "")).as_bytes())
        .unwrap();
    assert_eq!(none.notifications[0].property_operation, None);
    // An empty response is a valid empty result.
    let empty = parse_pull_messages_response(pull_reply("").as_bytes()).unwrap();
    assert_eq!(empty, PullMessages::default());
}

#[test]
fn invalid_notifications_are_skipped_and_counted_not_fatal() {
    let good = note(false);
    let bad: Vec<String> = vec![
        note_with("", "", "", ""),
        note_with("tns1:A B", "", "", ""),
        note_with("tns1:A\u{e4}", "", "", ""),
        note_with(&"a".repeat(MAX_TOPIC_LEN + 1), "", "", ""),
        note_with(MOTION, r#"PropertyOperation="changed""#, "", ""),
        note_with(MOTION, r#"PropertyOperation="Bogus""#, "", ""),
        note_with(MOTION, &format!(r#"PropertyOperation="{}""#, "C".repeat(257)), "", ""),
        note_with(MOTION, &format!(r#"UtcTime="{}""#, "2".repeat(257)), "", ""),
        note_with(MOTION, "", r#"<tt:Source><tt:SimpleItem Name="A"/></tt:Source>"#, ""),
        note_with(MOTION, "", r#"<tt:Source><tt:SimpleItem Value="v"/></tt:Source>"#, ""),
        note_with(MOTION, "", &items("Source", &[("", "v")], false), ""),
        note_with(MOTION, "", &items("Source", &[("a b", "v")], false), ""),
        note_with(MOTION, "", &items("Source", &[("a", "v&#8203;w")], false), ""),
        note_with(MOTION, "", &items("Data", &[("a", &"v".repeat(257))], false), ""),
        "<wsnt:NotificationMessage><wsnt:Message><tt:Message/></wsnt:Message></wsnt:NotificationMessage>".to_owned(),
        "<wsnt:NotificationMessage><wsnt:Topic>tns1:A</wsnt:Topic></wsnt:NotificationMessage>".to_owned(),
    ];
    for b in &bad {
        let r = parse_pull_messages_response(pull_reply(&format!("{good}{b}{good}")).as_bytes())
            .unwrap();
        assert_eq!(
            (r.notifications.len(), r.invalid, r.truncated),
            (2, 1, 0),
            "{b}"
        );
    }
}

#[test]
fn name_and_value_boundaries() {
    let one = |n: &str, v: &str| {
        let doc = pull_reply(&note_with(
            MOTION,
            "",
            &items("Source", &[(n, v)], false),
            "",
        ));
        parse_pull_messages_response(doc.as_bytes())
            .unwrap()
            .notifications
            .len()
    };
    assert_eq!(one(&"n".repeat(MAX_ITEM_NAME_LEN), "v"), 1);
    assert_eq!(one(&"n".repeat(MAX_ITEM_NAME_LEN + 1), "v"), 0);
    assert_eq!(one("n", &"v".repeat(256)), 1);
    assert_eq!(one("n", &"v".repeat(257)), 0);
    assert_eq!(one("n", ""), 1);
    let topic = |len: usize| {
        let doc = pull_reply(&note_with(&"t".repeat(len), "", "", ""));
        parse_pull_messages_response(doc.as_bytes())
            .unwrap()
            .notifications
            .len()
    };
    assert_eq!(topic(MAX_TOPIC_LEN), 1);
    assert_eq!(topic(MAX_TOPIC_LEN + 1), 0);
}

#[test]
fn items_per_group_boundary() {
    let many = |n: usize| {
        let list: Vec<(String, String)> = (0..n).map(|i| (format!("n{i}"), "v".into())).collect();
        let refs: Vec<(&str, &str)> = list.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        let doc = pull_reply(&note_with(MOTION, "", &items("Data", &refs, false), ""));
        parse_pull_messages_response(doc.as_bytes()).unwrap()
    };
    assert_eq!(many(MAX_ITEMS_PER_GROUP).notifications.len(), 1);
    assert_eq!(many(MAX_ITEMS_PER_GROUP + 1).invalid, 1);
    // Other children of a group are not items.
    let other = note_with(
        MOTION,
        "",
        "<tt:Source><tt:ElementItem Name=\"x\"><a/></tt:ElementItem></tt:Source>",
        "",
    );
    let r = parse_pull_messages_response(pull_reply(&other).as_bytes()).unwrap();
    assert_eq!((r.notifications.len(), r.invalid), (1, 0));
    assert_eq!(r.notifications[0].source_items.len(), 0);
}

#[test]
fn utc_time_shapes() {
    let rows = [
        ("2024-01-02T03:04:05Z", true),
        ("2024-01-02T03:04:05.1Z", true),
        ("2024-01-02T03:04:05.123456789Z", true),
        ("2024-01-02T03:04:05.1234567890Z", false),
        ("2024-01-02T03:04:05.Z", false),
        ("2024-01-02T03:04:05", false),
        ("2024-01-02T03:04:05z", false),
        ("2024-01-02T03:04:05+00:00", false),
        ("2024-01-02 03:04:05Z", false),
        ("2024-01-02T03:04:5Z", false),
        ("2024-1-02T03:04:05Z", false),
        ("+024-01-02T03:04:05Z", false),
        ("2024-01-02T03:04:05.1xZ", false),
        ("2024-01-02T03:04:05ZZ", false),
        ("2024-01-02T03:04:05.1Z ", false),
        ("", false),
    ];
    for (t, ok) in rows {
        let n = note_with(MOTION, &format!(r#"UtcTime="{t}""#), "", "");
        let r = parse_pull_messages_response(pull_reply(&n).as_bytes()).unwrap();
        // A bad time costs the time, never the event.
        assert_eq!((r.notifications.len(), r.invalid), (1, 0), "{t:?}");
        assert_eq!(r.bad_time, usize::from(!ok), "{t:?}");
        assert_eq!(r.notifications[0].utc_time.is_some(), ok, "{t:?}");
    }
    // No `UtcTime` attribute is not a bad time.
    let n = note_with(MOTION, "", "", "");
    let r = parse_pull_messages_response(pull_reply(&n).as_bytes()).unwrap();
    assert_eq!((r.notifications.len(), r.bad_time), (1, 0));
}

#[test]
fn more_than_the_maximum_is_truncated_and_counted() {
    let n = note(false);
    for (count, kept, dropped) in [
        (0, 0, 0),
        (MAX_NOTIFICATIONS - 1, MAX_NOTIFICATIONS - 1, 0),
        (MAX_NOTIFICATIONS, MAX_NOTIFICATIONS, 0),
        (MAX_NOTIFICATIONS + 1, MAX_NOTIFICATIONS, 1),
        (MAX_NOTIFICATIONS + 37, MAX_NOTIFICATIONS, 37),
    ] {
        let r = parse_pull_messages_response(pull_reply(&n.repeat(count)).as_bytes()).unwrap();
        assert_eq!(
            (r.notifications.len(), r.truncated, r.invalid),
            (kept, dropped, 0),
            "{count}"
        );
    }
    // An invalid one inside the window is `invalid`; one beyond it is only `truncated`.
    let bad = note_with("", "", "", "");
    let doc = pull_reply(&format!(
        "{}{bad}{}{bad}",
        n.repeat(MAX_NOTIFICATIONS - 1),
        n
    ));
    let r = parse_pull_messages_response(doc.as_bytes()).unwrap();
    assert_eq!(
        (r.notifications.len(), r.invalid, r.truncated),
        (MAX_NOTIFICATIONS - 1, 1, 2)
    );
}

#[test]
fn caps_apply_to_every_pullpoint_parser() {
    let h = host("192.0.2.7");
    let big = " ".repeat(MAX_BODY_BYTES) + "x";
    let deep = format!(
        "{}{}",
        "<a>".repeat(MAX_DEPTH + 1),
        "</a>".repeat(MAX_DEPTH + 1)
    );
    let wide = format!("<r>{}</r>", "<a/>".repeat(MAX_ELEMENTS));
    for (bytes, want) in [
        (big.as_bytes(), OnvifError::BodyTooLarge),
        (deep.as_bytes(), OnvifError::TooDeep),
        (wide.as_bytes(), OnvifError::TooManyElements),
        (b"   ".as_slice(), OnvifError::EmptyReply),
        (b"<!DOCTYPE a><a/>".as_slice(), OnvifError::DocType),
    ] {
        assert_eq!(parse_pull_messages_response(bytes).map(|_| ()), Err(want));
        assert_eq!(parse_renew_response(bytes), Err(want));
        assert_eq!(parse_unsubscribe_response(bytes), Err(want));
        assert_eq!(
            parse_create_pull_point_response(bytes, &h).map(|_| ()),
            Err(want)
        );
    }
}

proptest! {
    #[test]
    fn arbitrary_bytes_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..2048)) {
        let h = host("192.0.2.7");
        let _ = parse_pull_messages_response(&bytes);
        let _ = parse_create_pull_point_response(&bytes, &h);
        let _ = parse_renew_response(&bytes);
        let _ = parse_unsubscribe_response(&bytes);
    }

    /// Well-formed envelopes with hostile text in each component; every `Ok` obeys the bounds.
    #[test]
    fn hostile_components_in_well_formed_notifications(
        topic in ".{0,40}", op in ".{0,12}", time in ".{0,32}", name in ".{0,20}", value in ".{0,40}",
        copies in 0_usize..80,
    ) {
        let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;");
        let n = note_with(
            &esc(&topic),
            &format!(r#"PropertyOperation="{}" UtcTime="{}""#, esc(&op), esc(&time)),
            &items("Source", &[(&esc(&name), &esc(&value))], true),
            "",
        );
        if let Ok(r) = parse_pull_messages_response(pull_reply(&n.repeat(copies)).as_bytes()) {
            prop_assert!(r.notifications.len() <= MAX_NOTIFICATIONS);
            prop_assert_eq!(r.notifications.len() + r.invalid + r.truncated, copies);
            prop_assert!(r.bad_time <= r.notifications.len());
            for x in &r.notifications {
                prop_assert!(x.topic.len() <= MAX_TOPIC_LEN && !x.topic.is_empty());
                prop_assert!(x.topic.bytes().all(|b| b.is_ascii_alphanumeric() || b".:_-/".contains(&b)));
                prop_assert!(x.source_items.iter().all(|i| i.name.len() <= MAX_ITEM_NAME_LEN && !i.value.chars().any(char::is_control)));
            }
        }
    }
}
