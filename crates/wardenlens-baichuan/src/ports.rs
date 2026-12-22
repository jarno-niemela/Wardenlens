//! Messages 37 and 36, the service ports (notes 7.4 and 7.5).

use std::fmt::Write as _;

use crate::body::{BodyError, DECL, parse_digits, parse_root};
use crate::xml::{Doc, trim_xml};

/// A service listed in a message 37 reply (note 7.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceKind {
    /// `ServerPort`: the Baichuan port itself. Read only: [`set_ports_body`] refuses it.
    Server,
    /// `HttpPort`.
    Http,
    /// `HttpsPort`.
    Https,
    /// `RtspPort`.
    Rtsp,
    /// `RtmpPort`.
    Rtmp,
    /// `OnvifPort`.
    Onvif,
}

const SERVICES: [ServiceKind; 6] = [
    ServiceKind::Server,
    ServiceKind::Http,
    ServiceKind::Https,
    ServiceKind::Rtsp,
    ServiceKind::Rtmp,
    ServiceKind::Onvif,
];

impl ServiceKind {
    fn element(self) -> &'static str {
        match self {
            Self::Server => "ServerPort",
            Self::Http => "HttpPort",
            Self::Https => "HttpsPort",
            Self::Rtsp => "RtspPort",
            Self::Rtmp => "RtmpPort",
            Self::Onvif => "OnvifPort",
        }
    }

    fn port_child(self) -> &'static str {
        match self {
            Self::Server => "serverPort",
            Self::Http => "httpPort",
            Self::Https => "httpsPort",
            Self::Rtsp => "rtspPort",
            Self::Rtmp => "rtmpPort",
            Self::Onvif => "onvifPort",
        }
    }
}

/// One service element: a port child and an optional `enable` child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServiceEntry {
    /// Which service.
    pub service: ServiceKind,
    /// The port, when the element has a port child.
    pub port: Option<u16>,
    /// `enable`, when present (1 or 0).
    pub enable: Option<bool>,
}

/// A parsed message 37 reply.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ServicePorts {
    /// The modelled service elements, in document order.
    pub entries: Vec<ServiceEntry>,
    /// Children of `<body>` that are no modelled service. They are ignored, not an error
    /// (ADR 0012 5.1 as amended by #316; note Q7), and counted here.
    pub unmodelled_elements: usize,
    /// Children of a modelled element that are neither its port child nor `enable`.
    pub ignored_children: usize,
}

fn parse_port(text: &str, element: &'static str) -> Result<u16, BodyError> {
    parse_digits::<u16>(trim_xml(text)).ok_or(BodyError::InvalidValue(element))
}

fn parse_enable(text: &str) -> Result<bool, BodyError> {
    match trim_xml(text) {
        "1" => Ok(true),
        "0" => Ok(false),
        _ => Err(BodyError::InvalidValue("enable")),
    }
}

/// Parses a decrypted message 37 payload.
///
/// # Errors
///
/// [`BodyError`]: not a bounded XML document with a `<body>` root, a port above 65535 or not a
/// number, an `enable` other than 0 or 1, or a service element or child that appears twice.
pub fn parse_service_ports(payload: &[u8]) -> Result<ServicePorts, BodyError> {
    let doc = parse_root(payload, "body")?;
    let mut out = ServicePorts::default();
    for node in doc.children(Doc::ROOT) {
        let Some(service) = SERVICES
            .iter()
            .copied()
            .find(|s| s.element() == doc.name(node))
        else {
            out.unmodelled_elements = out.unmodelled_elements.saturating_add(1);
            continue;
        };
        if out.entries.iter().any(|e| e.service == service) {
            return Err(BodyError::DuplicateElement(service.element()));
        }
        let (mut port, mut enable) = (None, None);
        for c in doc.children(node) {
            let name = doc.name(c);
            if name == service.port_child() {
                if port.is_some() {
                    return Err(BodyError::DuplicateElement(service.port_child()));
                }
                port = Some(parse_port(doc.text(c), service.port_child())?);
            } else if name == "enable" {
                if enable.is_some() {
                    return Err(BodyError::DuplicateElement("enable"));
                }
                enable = Some(parse_enable(doc.text(c))?);
            } else {
                out.ignored_children = out.ignored_children.saturating_add(1);
            }
        }
        out.entries.push(ServiceEntry {
            service,
            port,
            enable,
        });
    }
    Ok(out)
}

/// Which form of message 36 to write (note 7.5; the choice is the session layer's, #323).
///
/// Both forms are accepted by real cameras. ADR 0012 section 9 writes the element back as read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetPortsForm {
    /// neolink's form and the note's recommendation: the port child as read, plus `enable`.
    WholeElement,
    /// `reolink_aio`'s form: `enable` only, no port child.
    EnableOnly,
}

/// Builds the payload of a message 36 for one service element (note 7.5).
///
/// Only digits and fixed element names are written, so nothing needs escaping.
///
/// # Errors
///
/// [`BodyError::ServerPortNotWritable`] for [`ServiceKind::Server`] (ADR 0012 section 2);
/// [`BodyError::NothingToWrite`] when the form needs a port or an `enable` the entry lacks.
pub fn set_ports_body(entry: &ServiceEntry, form: SetPortsForm) -> Result<Vec<u8>, BodyError> {
    if entry.service == ServiceKind::Server {
        return Err(BodyError::ServerPortNotWritable);
    }
    let enable = entry.enable.ok_or(BodyError::NothingToWrite("enable"))?;
    let el = entry.service.element();
    let mut s = String::from(DECL);
    s.push_str("<body>\n<");
    s.push_str(el);
    s.push_str(" version=\"1.1\">\n");
    if form == SetPortsForm::WholeElement {
        let port = entry.port.ok_or(BodyError::NothingToWrite("port"))?;
        let child = entry.service.port_child();
        // Writing to a String cannot fail.
        let _ = writeln!(s, "<{child}>{port}</{child}>");
    }
    s.push_str(if enable {
        "<enable>1</enable>\n"
    } else {
        "<enable>0</enable>\n"
    });
    s.push_str("</");
    s.push_str(el);
    s.push_str(">\n</body>\n");
    Ok(s.into_bytes())
}
