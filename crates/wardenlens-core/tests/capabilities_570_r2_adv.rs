//! Adversary round 2 for #570: the transport functions the HTTP live route admits through, and the recap cap the
//! capabilities document reports. Public API only, synthetic values.

use wardenlens_core::live::{
    ClientClass, ClipLimits, HttpVersion, Transport, recommended, transports,
};

const CLASSES: [ClientClass; 2] = [ClientClass::Local, ClientClass::Remote];

/// The route used to refuse `class != Local`; it now refuses when `transports(class)` lacks `http`. The two rules agree
/// for every class.
#[test]
fn the_route_rule_through_transports_is_the_old_local_only_rule() {
    for class in CLASSES {
        assert_eq!(
            transports(class).contains(&Transport::Http),
            class == ClientClass::Local,
            "{class:?}"
        );
    }
}

/// The advice is always one of the transports the same class may use, and the WebSocket is offered to every class.
#[test]
fn the_advice_is_always_an_offered_transport() {
    for class in CLASSES {
        assert!(transports(class).contains(&Transport::Ws), "{class:?}");
        for version in [HttpVersion::Http11, HttpVersion::H2] {
            assert!(
                transports(class).contains(&recommended(class, version)),
                "{class:?} {version:?}"
            );
        }
    }
    assert_eq!(
        recommended(ClientClass::Local, HttpVersion::H2),
        Transport::Http
    );
    assert_eq!(
        recommended(ClientClass::Local, HttpVersion::Http11),
        Transport::Ws
    );
    assert_eq!(
        recommended(ClientClass::Remote, HttpVersion::H2),
        Transport::Ws
    );
    assert_eq!(
        recommended(ClientClass::Remote, HttpVersion::Http11),
        Transport::Ws
    );
}

/// `recap_cap_secs` is the naive `min(recap.max_secs, clip.max_span_secs)` over the full configurable ranges, never
/// above either, and never zero.
#[test]
fn the_recap_cap_is_the_minimum_over_every_configurable_pair() {
    for span in 10..=900_u32 {
        let base = ClipLimits::new(span, 512 * 1024 * 1024, 20_000).unwrap();
        for recap in 5..=120_u32 {
            let l = base.with_recap(recap, 600).unwrap();
            let cap = l.recap_cap_secs();
            assert_eq!(cap, recap.min(span), "span {span} recap {recap}");
            assert!(cap <= l.recap_max_secs() && cap <= l.max_span_secs() && cap >= 5);
        }
    }
    assert_eq!(ClipLimits::default().recap_cap_secs(), 30);
}
