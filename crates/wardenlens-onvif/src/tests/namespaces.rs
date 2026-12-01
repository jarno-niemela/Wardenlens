//! Namespace declarations: the real camera captures, and the document-wide limit (task #314,
//! round 3). The captures are the owner's Tapo replies under `spikes/`: a gSOAP envelope that
//! declares 27 namespaces, `tns1` the 19th.

use wardenlens_core::events::{EventKind, SignalState};

use crate::OnvifError;
use crate::pullpoint::parse_pull_messages_response;
use crate::pullpoint_topics::{Mapped, map};

const MOTION: &str = include_str!("../../../../spikes/s1-cameras/results/events/tapo-motion.xml");
const PEOPLE_TRUE: &str =
    include_str!("../../../../spikes/s1-cameras/results/events/tapo-people-true.xml");
const PEOPLE_FALSE: &str =
    include_str!("../../../../spikes/s1-cameras/results/events/tapo-people-false.xml");

#[test]
fn the_captured_tapo_replies_map_to_their_events() {
    let rows = [
        ("motion", MOTION, EventKind::Motion, SignalState::Active),
        (
            "people true",
            PEOPLE_TRUE,
            EventKind::Person,
            SignalState::Active,
        ),
        (
            "people false",
            PEOPLE_FALSE,
            EventKind::Person,
            SignalState::Inactive,
        ),
    ];
    for (name, xml, kind, state) in rows {
        assert!(
            xml.matches("xmlns:").count() >= 27,
            "{name}: not the gSOAP capture"
        );
        let parsed = parse_pull_messages_response(xml.as_bytes()).expect(name);
        assert_eq!((parsed.invalid, parsed.truncated), (0, 0), "{name}");
        let mapped: Vec<Mapped> = parsed.notifications.iter().map(map).collect();
        assert_eq!(mapped, [Mapped::Signal(kind, state)], "{name}");
    }
}

/// `n` declarations on the root of a pull reply, the last one binding `tns1`.
fn with_declarations(n: usize) -> String {
    let decls: String = (0..n.saturating_sub(1))
        .map(|i| format!(" xmlns:p{i}=\"urn:example:{i}\""))
        .chain(["  xmlns:tns1=\"http://www.onvif.org/ver10/topics\"".to_owned()])
        .collect();
    format!(
        "<env:Envelope xmlns:env=\"http://www.w3.org/2003/05/soap-envelope\"{decls}><env:Body><tev:PullMessagesResponse xmlns:tev=\"http://www.onvif.org/ver10/events/wsdl\"></tev:PullMessagesResponse></env:Body></env:Envelope>"
    )
}

#[test]
fn the_declaration_limit_is_per_document_and_an_error_beyond_it() {
    // The envelope's own `xmlns:env` and the response's `xmlns:tev` count too: 2 + n.
    let ok_at = |n: usize| parse_pull_messages_response(with_declarations(n).as_bytes());
    assert!(ok_at(254).is_ok());
    assert_eq!(ok_at(255).err(), Some(OnvifError::TooManyNamespaces));
    assert_eq!(ok_at(300).err(), Some(OnvifError::TooManyNamespaces));
    assert!(ok_at(27).is_ok());
}

#[test]
fn declarations_spread_over_many_elements_count_together() {
    let inner: String = (0..300)
        .map(|i| format!("<a xmlns:q{i}=\"urn:example:{i}\"/>"))
        .collect::<Vec<_>>()
        .concat();
    let xml = format!(
        "<env:Envelope xmlns:env=\"http://www.w3.org/2003/05/soap-envelope\"><env:Body><tev:PullMessagesResponse xmlns:tev=\"http://www.onvif.org/ver10/events/wsdl\">{inner}</tev:PullMessagesResponse></env:Body></env:Envelope>"
    );
    assert_eq!(
        parse_pull_messages_response(xml.as_bytes()).err(),
        Some(OnvifError::TooManyNamespaces)
    );
}

/// `n` declarations in all, on elements of 8 each, every element repeating the same 8 pairs.
fn repeated(n: usize) -> String {
    let element = |k: usize| {
        let decls: String = (0..k)
            .map(|i| format!(" xmlns:p{i}=\"urn:example:{i}\""))
            .collect::<Vec<_>>()
            .concat();
        format!("<a{decls}/>")
    };
    let inner = format!("{}{}", element(8).repeat(n / 8), element(n % 8));
    format!(
        "<env:Envelope xmlns:env=\"http://www.w3.org/2003/05/soap-envelope\"><env:Body><tev:PullMessagesResponse xmlns:tev=\"http://www.onvif.org/ver10/events/wsdl\">{inner}</tev:PullMessagesResponse></env:Body></env:Envelope>"
    )
}

/// The same `(prefix, uri)` again does not count toward the 256; the raw total has its own,
/// looser limit of 4096 (the envelope's `env` and `tev` are 2 of them).
#[test]
fn repeated_declarations_count_once_toward_the_distinct_limit_and_all_toward_the_raw_one() {
    let parse = |n: usize| parse_pull_messages_response(repeated(n).as_bytes());
    assert!(parse(8).is_ok());
    assert!(parse(1_000).is_ok());
    assert!(parse(4_094).is_ok());
    assert_eq!(parse(4_095).err(), Some(OnvifError::TooManyNamespaces));
    assert_eq!(parse(4_096).err(), Some(OnvifError::TooManyNamespaces));
}

/// The same prefix bound to different URIs is different declarations.
#[test]
fn the_same_prefix_with_different_uris_counts_each_time() {
    let inner: String = (0..300)
        .map(|i| format!("<a xmlns:tt=\"urn:example:{i}\"/>"))
        .collect::<Vec<_>>()
        .concat();
    let xml = format!(
        "<env:Envelope xmlns:env=\"http://www.w3.org/2003/05/soap-envelope\"><env:Body><tev:PullMessagesResponse xmlns:tev=\"http://www.onvif.org/ver10/events/wsdl\">{inner}</tev:PullMessagesResponse></env:Body></env:Envelope>"
    );
    assert_eq!(
        parse_pull_messages_response(xml.as_bytes()).err(),
        Some(OnvifError::TooManyNamespaces)
    );
}
