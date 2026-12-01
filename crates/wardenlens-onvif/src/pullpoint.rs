//! ONVIF `PullPoint` event subscriptions, the pure layer (ADR 0002 section 4 and Decision): request
//! envelopes in, typed replies out. No I/O; the subscription loop is [`crate::PullPointSource`].
//!
//! # Requests
//!
//! [`create_pull_point_request`], [`pull_messages_request`], [`renew_request`] and
//! [`unsubscribe_request`] each return a [`PullPointRequest`]: the SOAP action and a complete
//! envelope with a fresh WS-Security `UsernameToken` (a new nonce and `Created` per call, through
//! the crate's one `wsse` builder). Text that goes into an element is escaped by the same
//! function. The `wsa:To` header is not sent: the request is posted to the subscription address,
//! which is where it is addressed.
//!
//! # The subscription address is untrusted (ADR 0002 open risk 2, SEC-10)
//!
//! `CreatePullPointSubscriptionResponse` names where to send `PullMessages`, `Renew` and
//! `Unsubscribe`, and those requests carry credentials. A hostile or confused camera must not be
//! able to point them at another machine, so [`parse_subscription_address`] is the one choke
//! point: [`parse_create_pull_point_response`] cannot return an address without it, and the only
//! way to get a [`PullPointAddress`] is through it.
//!
//! | address | result |
//! |---|---|
//! | `http://cam.invalid:2020/event-1`, `HTTP://CAM.invalid/e` (host equal to the configured one after ASCII lower-casing), no port means 80 | accepted |
//! | `https://`, `rtsp://`, no scheme | `Scheme` |
//! | `http://user:pw@host/p`, `http://@host/p` | `Userinfo` |
//! | any `#` | `Fragment` |
//! | `http://[2001:db8::1]/p`, `http://::1/p` | `Ipv6Literal` |
//! | `http:///p`, `http://:80/p` | `EmptyHost` |
//! | `http://c%61m.invalid/p`, non-ASCII host, a host character outside `[A-Za-z0-9._-]` | `HostEncoding` |
//! | another host, a trailing dot, another spelling of the same IPv4 address | `HostMismatch` |
//! | port empty, `0`, `65536`, not digits, over 5 digits | `Port` |
//! | no path (`http://host`, `http://host:2020`, `http://host?Idx=0`) | accepted, path `/` |
//! | `http://host/e?Idx=0` (one query from `[A-Za-z0-9._~=&+,;:!$'()*-]`, path plus query within 256 bytes) | accepted |
//! | a path the service path rule refuses (`%`, `@`, `..`, `//`) | `Path` |
//! | a bare `?`, a second `?`, `%`, `/` or `@` in the query, a too long query | `Query` |
//! | over [`MAX_ADDRESS_LEN`] bytes, a space, control or non-ASCII byte | `Syntax` |
//!
//! The configured host is compared as text, not resolved: no DNS lookup is ever made, and an
//! address is only as good as its spelling matching the configured one exactly. A configured IPv6
//! host can therefore never match (IPv6 literals are refused); that is deliberate.
//!
//! # Notifications are untrusted too
//!
//! [`parse_pull_messages_response`] reads at most [`MAX_NOTIFICATIONS`] notifications. More are
//! not read and are counted in [`PullMessages::truncated`]. A notification whose topic, time or
//! items fail their checks is skipped and counted in [`PullMessages::invalid`]. Items are read by
//! attribute name (`Value` may come before `Name`); see [`Notification::source`].

use bytes::Bytes;
use wardenlens_core::camera::{Credential, Host};

use crate::OnvifError;
use crate::client::ServicePath;
use crate::error::AddressRefusal;
use crate::soap::Doc;
use crate::wsse::{envelope, escape};
use std::num::NonZeroU16;

const DEFAULT_HTTP_PORT: NonZeroU16 = match NonZeroU16::new(80) {
    Some(p) => p,
    None => NonZeroU16::MIN,
};
const NS_EVENTS: &str = "http://www.onvif.org/ver10/events/wsdl";
const NS_WSNT: &str = "http://docs.oasis-open.org/wsn/b-2";
pub(crate) const ACTION_CREATE: &str =
    "http://www.onvif.org/ver10/events/wsdl/EventPortType/CreatePullPointSubscriptionRequest";
pub(crate) const ACTION_PULL: &str =
    "http://www.onvif.org/ver10/events/wsdl/PullPointSubscription/PullMessagesRequest";
pub(crate) const ACTION_RENEW: &str =
    "http://docs.oasis-open.org/wsn/bw-2/SubscriptionManager/RenewRequest";
const TOPIC_DIALECT: &str = "http://www.onvif.org/ver10/tev/topicExpression/ConcreteSet";

/// The `PullMessages` timeout: 5 seconds (ADR 0002 Decision, Tapo).
pub const PULL_TIMEOUT: &str = "PT5S";
/// The subscription lifetime asked for at creation and at every renewal: 60 seconds.
pub const SUBSCRIPTION_TERMINATION: &str = "PT60S";
/// Most notifications one response is read for, and the largest `MessageLimit` ever sent. More in
/// a response are not read; they are counted in [`PullMessages::truncated`].
pub const MAX_NOTIFICATIONS: usize = 64;
/// Longest subscription address that is looked at, in bytes.
pub const MAX_ADDRESS_LEN: usize = 2048;
/// Most `SimpleItem`s read from one `Source` or one `Data`. A notification with more is invalid.
pub const MAX_ITEMS_PER_GROUP: usize = 32;
/// Longest topic, in bytes.
pub const MAX_TOPIC_LEN: usize = 256;
/// Longest topic filter expression sent, in bytes.
pub const MAX_FILTER_LEN: usize = 256;
/// Longest `SimpleItem` `Name`, in bytes.
pub const MAX_ITEM_NAME_LEN: usize = 128;

/// One request: the SOAP action (also the HTTP `SOAPAction`) and the full envelope.
///
/// `Debug` prints the action and the envelope length only: the envelope holds the user name, the
/// nonce, `Created` and the password digest (SEC-6).
#[derive(Clone)]
#[non_exhaustive]
pub struct PullPointRequest {
    /// The action URI.
    pub action: &'static str,
    /// The envelope, with a fresh WS-Security header when a credential was given. It holds the
    /// user name and a password digest: do not log it.
    pub envelope: Bytes,
}

impl std::fmt::Debug for PullPointRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PullPointRequest")
            .field("action", &self.action)
            .field(
                "envelope",
                &format_args!("<redacted, {} bytes>", self.envelope.len()),
            )
            .finish()
    }
}

fn request(
    credential: Option<&Credential>,
    action: &'static str,
    body: &str,
) -> Result<PullPointRequest, OnvifError> {
    Ok(PullPointRequest {
        action,
        envelope: envelope(credential, body)?,
    })
}

/// `CreatePullPointSubscription`, for `filter` (a concrete topic expression, for example
/// `tns1:RuleEngine/CellMotionDetector/Motion`) or every topic when `None`.
///
/// # Errors
/// `InvalidField` for a filter that is empty, over [`MAX_FILTER_LEN`] or has a character XML
/// cannot carry; `UserNotXmlSafe`, `Random` or `Clock` from the security header.
pub fn create_pull_point_request(
    credential: Option<&Credential>,
    filter: Option<&str>,
) -> Result<PullPointRequest, OnvifError> {
    let filter_xml = match filter {
        None => String::new(),
        Some(f) => {
            let bad = OnvifError::InvalidField {
                field: "TopicExpression",
            };
            if f.is_empty() || f.len() > MAX_FILTER_LEN {
                return Err(bad);
            }
            let e = escape(f).ok_or(bad)?;
            format!(
                "<tev:Filter><wsnt:TopicExpression Dialect=\"{TOPIC_DIALECT}\">{e}</wsnt:TopicExpression></tev:Filter>"
            )
        }
    };
    let body = format!(
        "<tev:CreatePullPointSubscription xmlns:tev=\"{NS_EVENTS}\" xmlns:wsnt=\"{NS_WSNT}\">{filter_xml}\
         <tev:InitialTerminationTime>{SUBSCRIPTION_TERMINATION}</tev:InitialTerminationTime>\
         </tev:CreatePullPointSubscription>"
    );
    request(credential, ACTION_CREATE, &body)
}

/// `PullMessages` with the [`PULL_TIMEOUT`] and a `MessageLimit` of `limit`, raised to 1 and cut
/// at [`MAX_NOTIFICATIONS`].
///
/// # Errors
/// `UserNotXmlSafe`, `Random` or `Clock` from the security header.
pub fn pull_messages_request(
    credential: Option<&Credential>,
    limit: u16,
) -> Result<PullPointRequest, OnvifError> {
    pull_messages_request_timeout(credential, limit, MAX_PULL_TIMEOUT_SECS)
}

/// The longest `PullMessages` timeout this crate asks for, in seconds ([`PULL_TIMEOUT`]).
pub const MAX_PULL_TIMEOUT_SECS: u64 = 5;

/// [`pull_messages_request`] with a timeout of `timeout_secs` whole seconds, raised to 1 and cut
/// at [`MAX_PULL_TIMEOUT_SECS`].
///
/// # Errors
/// `UserNotXmlSafe`, `Random` or `Clock` from the security header.
pub fn pull_messages_request_timeout(
    credential: Option<&Credential>,
    limit: u16,
    timeout_secs: u64,
) -> Result<PullPointRequest, OnvifError> {
    let max = u16::try_from(MAX_NOTIFICATIONS).unwrap_or(u16::MAX);
    let limit = limit.clamp(1, max);
    let timeout = timeout_secs.clamp(1, MAX_PULL_TIMEOUT_SECS);
    let body = format!(
        "<tev:PullMessages xmlns:tev=\"{NS_EVENTS}\"><tev:Timeout>PT{timeout}S</tev:Timeout>\
         <tev:MessageLimit>{limit}</tev:MessageLimit></tev:PullMessages>"
    );
    request(credential, ACTION_PULL, &body)
}

/// `Renew` for [`SUBSCRIPTION_TERMINATION`] more.
///
/// # Errors
/// `UserNotXmlSafe`, `Random` or `Clock` from the security header.
pub fn renew_request(credential: Option<&Credential>) -> Result<PullPointRequest, OnvifError> {
    let body = format!(
        "<wsnt:Renew xmlns:wsnt=\"{NS_WSNT}\"><wsnt:TerminationTime>{SUBSCRIPTION_TERMINATION}</wsnt:TerminationTime></wsnt:Renew>"
    );
    request(credential, ACTION_RENEW, &body)
}

/// `Unsubscribe`.
///
/// # Errors
/// `UserNotXmlSafe`, `Random` or `Clock` from the security header.
pub fn unsubscribe_request(
    credential: Option<&Credential>,
) -> Result<PullPointRequest, OnvifError> {
    let body = format!("<wsnt:Unsubscribe xmlns:wsnt=\"{NS_WSNT}\"/>");
    request(
        credential,
        "http://docs.oasis-open.org/wsn/bw-2/SubscriptionManager/UnsubscribeRequest",
        &body,
    )
}

/// Where to send the subscription requests: the configured host (not stored here), this port and
/// this path. Only [`parse_subscription_address`] makes one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullPointAddress {
    port: NonZeroU16,
    path: ServicePath,
    query: Option<String>,
}

impl PullPointAddress {
    /// The port: the one in the address, else 80.
    #[must_use]
    pub fn port(&self) -> NonZeroU16 {
        self.port
    }

    /// The path, as the service path rule accepts it (`/` when the address had none).
    #[must_use]
    pub fn path(&self) -> &str {
        self.path.as_str()
    }

    /// The query (without the `?`), if the address had one: at least 1 byte, path plus query within [`crate::MAX_SERVICE_PATH_LEN`], from
    /// `[A-Za-z0-9._~=&+,;:!$'()*-]`.
    #[must_use]
    pub fn query(&self) -> Option<&str> {
        self.query.as_deref()
    }

    /// The HTTP request target: `path` or `path?query`. This is the only form in which the
    /// transport gets the address; it holds no space, CR, LF, `#` or `%`.
    #[must_use]
    pub fn request_target(&self) -> String {
        match &self.query {
            Some(q) => format!("{}?{q}", self.path.as_str()),
            None => self.path.as_str().to_owned(),
        }
    }
}

fn refuse(why: AddressRefusal) -> OnvifError {
    OnvifError::SubscriptionAddress(why)
}

/// The query of a subscription address (see the module table), given the checked `path` it follows.
fn checked_query(q: &str, path: &ServicePath) -> Result<String, OnvifError> {
    let ok = !q.is_empty()
        && q.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'.' | b'_'
                        | b'~'
                        | b'='
                        | b'&'
                        | b'+'
                        | b','
                        | b';'
                        | b':'
                        | b'!'
                        | b'$'
                        | b'\''
                        | b'('
                        | b')'
                        | b'*'
                        | b'-'
                )
        })
        && path
            .as_str()
            .len()
            .saturating_add(1)
            .saturating_add(q.len())
            <= crate::MAX_SERVICE_PATH_LEN;
    if ok {
        Ok(q.to_owned())
    } else {
        Err(refuse(AddressRefusal::Query))
    }
}

/// Checks the address a camera gave for its subscription against the camera's configured `host`
/// (the table in the module documentation). Nothing a camera sends can change the host.
///
/// # Errors
/// [`OnvifError::SubscriptionAddress`] naming the rule.
pub fn parse_subscription_address(
    address: &str,
    configured: &Host,
) -> Result<PullPointAddress, OnvifError> {
    if address.len() > MAX_ADDRESS_LEN {
        return Err(refuse(AddressRefusal::Syntax));
    }
    let rest = match address.get(..7) {
        Some(head) if head.eq_ignore_ascii_case("http://") => address.get(7..).unwrap_or_default(),
        _ => return Err(refuse(AddressRefusal::Scheme)),
    };
    // Order matters only for which refusal is named; every row is refused whichever comes first.
    if address.contains('#') {
        return Err(refuse(AddressRefusal::Fragment));
    }
    let authority_end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at_checked(authority_end).unwrap_or((rest, ""));
    if authority.contains('@') {
        return Err(refuse(AddressRefusal::Userinfo));
    }
    if authority.contains(['[', ']']) || authority.matches(':').count() > 1 {
        return Err(refuse(AddressRefusal::Ipv6Literal));
    }
    let (host, port_text) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if host.is_empty() {
        return Err(refuse(AddressRefusal::EmptyHost));
    }
    if !host
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return Err(refuse(AddressRefusal::HostEncoding));
    }
    if !address.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(refuse(AddressRefusal::Syntax));
    }
    if !host.eq_ignore_ascii_case(&configured.expose()) {
        return Err(refuse(AddressRefusal::HostMismatch));
    }
    let port = match port_text {
        None => DEFAULT_HTTP_PORT,
        Some(p) => {
            if p.len() > 5 || !p.bytes().all(|b| b.is_ascii_digit()) {
                return Err(refuse(AddressRefusal::Port));
            }
            p.parse::<u16>()
                .ok()
                .and_then(NonZeroU16::new)
                .ok_or(refuse(AddressRefusal::Port))?
        }
    };
    // The first `?` splits the tail. An empty path (`http://host`, `http://host?q`) is `/`.
    let (path_text, query) = match tail.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (tail, None),
    };
    let path_text = if path_text.is_empty() { "/" } else { path_text };
    let path = ServicePath::new(path_text).map_err(|_| refuse(AddressRefusal::Path))?;
    let query = query.map(|q| checked_query(q, &path)).transpose()?;
    Ok(PullPointAddress { port, path, query })
}

/// Parses a `CreatePullPointSubscriptionResponse` and checks its `SubscriptionReference/Address`
/// with [`parse_subscription_address`].
///
/// # Errors
/// An [`OnvifError`] for an empty, oversized, malformed or fault reply, a missing address, or a
/// refused address.
pub fn parse_create_pull_point_response(
    reply: &[u8],
    configured: &Host,
) -> Result<PullPointAddress, OnvifError> {
    let doc = Doc::parse(reply)?;
    let r = doc.response("CreatePullPointSubscriptionResponse")?;
    let idx = doc
        .path(r, &["SubscriptionReference", "Address"])
        .ok_or(OnvifError::MissingElement { element: "Address" })?;
    let e = doc
        .elem(idx)
        .ok_or(OnvifError::MissingElement { element: "Address" })?;
    // Defence in depth: an over-long text is not stored at all, so it would read as empty and be
    // refused anyway (as `Scheme`); the flag makes the refusal name the real cause.
    if e.text_too_long {
        return Err(refuse(AddressRefusal::Syntax));
    }
    parse_subscription_address(e.text.trim(), configured)
}

/// Parses a `RenewResponse`.
///
/// # Errors
/// An [`OnvifError`] for an empty, oversized, malformed or fault reply, or another response.
pub fn parse_renew_response(reply: &[u8]) -> Result<(), OnvifError> {
    Doc::parse(reply)?.response("RenewResponse").map(|_| ())
}

/// Parses an `UnsubscribeResponse`.
///
/// # Errors
/// An [`OnvifError`] for an empty, oversized, malformed or fault reply, or another response.
pub fn parse_unsubscribe_response(reply: &[u8]) -> Result<(), OnvifError> {
    Doc::parse(reply)?
        .response("UnsubscribeResponse")
        .map(|_| ())
}

/// The `PropertyOperation` of a notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PropertyOperation {
    /// The current state, sent when the subscription starts.
    Initialized,
    /// The state changed.
    Changed,
    /// The property went away.
    Deleted,
}

/// A notification time: `YYYY-MM-DDThh:mm:ss`, an optional fraction of 1 to 9 digits, and `Z`.
/// The shape is checked, the calendar is not; the source stamps arrivals with its own clock and never uses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UtcTime(String);

impl UtcTime {
    fn new(text: &str) -> Option<Self> {
        let b = text.as_bytes();
        let (main, tail) = (b.get(..19)?, b.get(19..)?);
        let digits_at = [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18];
        let punct = [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':')];
        let shape = digits_at
            .iter()
            .all(|i| main.get(*i).is_some_and(u8::is_ascii_digit))
            && punct.iter().all(|(i, c)| main.get(*i) == Some(c));
        let tail_ok = match tail {
            [b'Z'] => true,
            [b'.', frac @ .., b'Z'] => {
                (1..=9).contains(&frac.len()) && frac.iter().all(u8::is_ascii_digit)
            }
            _ => false,
        };
        (shape && tail_ok).then(|| Self(text.to_owned()))
    }

    /// The text as received.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One `SimpleItem`: its `Name` and `Value` attributes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimpleItem {
    /// The `Name` attribute.
    pub name: String,
    /// The `Value` attribute.
    pub value: String,
}

/// One notification.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Notification {
    /// The topic, for example `tns1:RuleEngine/CellMotionDetector/Motion`.
    pub topic: String,
    /// The namespace URI the in-scope `xmlns` declarations bind the topic's prefix to (the
    /// default namespace for a topic without one), or `None` when it is not declared. The prefix
    /// is the camera's choice; the namespace is what names the topic set.
    pub topic_namespace: Option<String>,
    /// The `PropertyOperation` attribute, if the camera sent one.
    pub property_operation: Option<PropertyOperation>,
    /// The `UtcTime` attribute, if the camera sent one.
    pub utc_time: Option<UtcTime>,
    /// The `SimpleItem`s of `Source`, in document order.
    pub source_items: Vec<SimpleItem>,
    /// The `SimpleItem`s of `Data`, in document order.
    pub data_items: Vec<SimpleItem>,
}

fn lookup<'a>(items: &'a [SimpleItem], name: &str) -> Option<&'a str> {
    items
        .iter()
        .find(|i| i.name == name)
        .map(|i| i.value.as_str())
}

impl Notification {
    /// The value of the `Source` item called `name`. **Duplicates: the first one wins.** (A
    /// duplicate attribute on one element is malformed XML and refuses the whole reply.)
    #[must_use]
    pub fn source(&self, name: &str) -> Option<&str> {
        lookup(&self.source_items, name)
    }

    /// The value of the `Data` item called `name`; the first one wins, as for [`Self::source`].
    #[must_use]
    pub fn data(&self, name: &str) -> Option<&str> {
        lookup(&self.data_items, name)
    }
}

/// A parsed `PullMessagesResponse`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct PullMessages {
    /// The notifications that passed every check, in document order.
    pub notifications: Vec<Notification>,
    /// Notifications beyond [`MAX_NOTIFICATIONS`], not read.
    pub truncated: usize,
    /// Notifications among the first [`MAX_NOTIFICATIONS`] that were skipped as invalid.
    pub invalid: usize,
    /// Notifications kept whose `UtcTime` was malformed: they have `utc_time: None`. Event time
    /// must not depend on the camera clock (ADR 0002), so a bad time costs the time, not the event.
    pub bad_time: usize,
}

fn plain_text_ok(s: &str) -> bool {
    !s.chars()
        .any(|c| c.is_control() || wardenlens_core::text::is_invisible(c))
}

fn item_group(doc: &Doc, group: Option<usize>) -> Option<Vec<SimpleItem>> {
    let Some(group) = group else {
        return Some(Vec::new());
    };
    let mut items = Vec::new();
    for i in doc.children(group) {
        let e = doc.elem(i)?;
        if e.name != "SimpleItem" {
            continue;
        }
        if items.len() >= MAX_ITEMS_PER_GROUP || e.event_attrs.too_long {
            return None;
        }
        let name = e.event_attrs.name.as_deref()?;
        let value = e.event_attrs.value.as_deref()?;
        let name_ok = !name.is_empty()
            && name.len() <= MAX_ITEM_NAME_LEN
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'));
        if !name_ok || !plain_text_ok(value) {
            return None;
        }
        items.push(SimpleItem {
            name: name.to_owned(),
            value: value.to_owned(),
        });
    }
    Some(items)
}

fn notification(doc: &Doc, msg: usize) -> Option<(Notification, bool)> {
    let topic_idx = doc.child(msg, "Topic")?;
    let topic = doc.elem(topic_idx)?;
    let topic_text = topic.text.trim();
    let topic_ok = !topic.text_too_long
        && !topic_text.is_empty()
        && topic_text.len() <= MAX_TOPIC_LEN
        && topic_text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-' | b'/'));
    if !topic_ok {
        return None;
    }
    let prefix = topic_text.split_once(':').map_or("", |(p, _)| p);
    let topic_namespace = doc.resolve_prefix(topic_idx, prefix).map(str::to_owned);
    // `wsnt:Message` holds `tt:Message`, which carries the attributes and the items.
    let inner = doc.path(msg, &["Message", "Message"])?;
    let attrs = &doc.elem(inner)?.event_attrs;
    if attrs.too_long {
        return None;
    }
    let property_operation = match attrs.property_operation.as_deref() {
        None => None,
        Some("Initialized") => Some(PropertyOperation::Initialized),
        Some("Changed") => Some(PropertyOperation::Changed),
        Some("Deleted") => Some(PropertyOperation::Deleted),
        Some(_) => return None,
    };
    let utc_time = attrs.utc_time.as_deref().and_then(UtcTime::new);
    let bad_time = attrs.utc_time.is_some() && utc_time.is_none();
    Some((
        Notification {
            topic: topic_text.to_owned(),
            topic_namespace,
            property_operation,
            utc_time,
            source_items: item_group(doc, doc.child(inner, "Source"))?,
            data_items: item_group(doc, doc.child(inner, "Data"))?,
        },
        bad_time,
    ))
}

/// Parses a `PullMessagesResponse` (see the module documentation for the limits).
///
/// # Errors
/// An [`OnvifError`] for an empty, oversized, malformed or fault reply, or another response. A bad
/// single notification is counted, not an error.
pub fn parse_pull_messages_response(reply: &[u8]) -> Result<PullMessages, OnvifError> {
    let doc = Doc::parse(reply)?;
    let r = doc.response("PullMessagesResponse")?;
    let mut out = PullMessages::default();
    // The crate's element cap already bounds this loop.
    for (n, msg) in doc
        .children(r)
        .filter(|i| {
            doc.elem(*i)
                .is_some_and(|e| e.name == "NotificationMessage")
        })
        .enumerate()
    {
        if n >= MAX_NOTIFICATIONS {
            out.truncated = out.truncated.saturating_add(1);
        } else if let Some((note, bad_time)) = notification(&doc, msg) {
            out.bad_time = out.bad_time.saturating_add(usize::from(bad_time));
            out.notifications.push(note);
        } else {
            out.invalid = out.invalid.saturating_add(1);
        }
    }
    Ok(out)
}
