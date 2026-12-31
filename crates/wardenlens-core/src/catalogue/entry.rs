//! The typed catalogue entry and its TOML boundary parser.

use serde::Deserialize;
use serde::de::{self, Deserializer};

use super::error::CatalogueError;
use super::guard::check_source;

/// Largest accepted entry, in bytes. Real entries are about 2 KiB; the cap bounds parser work (SEC-2).
const MAX_ENTRY_BYTES: usize = 64 * 1024;

/// How well a camera model is supported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SupportLevel {
    /// Everything listed was exercised against a real camera.
    Verified,
    /// Works, but some listed capabilities are unconfirmed or have known gaps.
    Partial,
    /// Reported by users; not exercised by the maintainers.
    Community,
    /// Known not to work.
    Unsupported,
}

impl SupportLevel {
    /// Stable lowercase name, as used in the TOML files.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::Partial => "partial",
            Self::Community => "community",
            Self::Unsupported => "unsupported",
        }
    }
}

/// A firmware family, `major.minor` only: patch levels and builds can identify a unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct FirmwareFamily {
    /// Major version.
    pub major: u16,
    /// Minor version.
    pub minor: u16,
}

impl FirmwareFamily {
    /// Parses `"<major>.<minor>"`: exactly two decimal numbers of up to four digits.
    ///
    /// # Errors
    /// Returns a message when the text is not in that form.
    pub fn parse(text: &str) -> Result<Self, String> {
        let number = |part: &str| -> Result<u16, String> {
            if part.is_empty() || part.len() > 4 || !part.bytes().all(|b| b.is_ascii_digit()) {
                return Err("firmware family must be major.minor, digits only".to_owned());
            }
            part.parse::<u16>().map_err(|e| e.to_string())
        };
        match text.split_once('.') {
            Some((major, minor)) => Ok(Self {
                major: number(major)?,
                minor: number(minor)?,
            }),
            None => Err("firmware family must be major.minor, digits only".to_owned()),
        }
    }
}

impl std::fmt::Display for FirmwareFamily {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

impl<'de> Deserialize<'de> for FirmwareFamily {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        Self::parse(&text).map_err(de::Error::custom)
    }
}

/// Video codec of a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Codec {
    /// H.264 / AVC.
    H264,
    /// H.265 / HEVC.
    H265,
}

impl Codec {
    /// Display name, e.g. `H.264`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::H265 => "H.265",
        }
    }
}

/// Which stream of the camera is described.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum StreamRole {
    /// The full-resolution stream.
    Main,
    /// The low-resolution stream.
    Sub,
}

/// Observed parameters of one stream.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct Stream {
    /// Main or sub stream.
    pub role: StreamRole,
    /// Video codec.
    pub codec: Codec,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Measured frames per second, when known.
    pub fps: Option<f32>,
    /// Keyframe interval in frames, when known.
    pub gop: Option<u32>,
}

/// A way of talking to the camera.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ProtocolKind {
    /// RTSP video.
    Rtsp,
    /// ONVIF services.
    Onvif,
    /// Reolink Baichuan (port 9000 by default).
    Baichuan,
    /// Dahua CGI HTTP API.
    DahuaCgi,
    /// Tapo local HTTPS API.
    TapoHttps,
}

impl ProtocolKind {
    /// Stable lowercase name, as used in the TOML files.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rtsp => "rtsp",
            Self::Onvif => "onvif",
            Self::Baichuan => "baichuan",
            Self::DahuaCgi => "dahua_cgi",
            Self::TapoHttps => "tapo_https",
        }
    }
}

/// One protocol the model speaks, with its usual port and (for RTSP) stream paths.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct Protocol {
    /// Which protocol.
    pub kind: ProtocolKind,
    /// TCP port, when known.
    pub port: Option<u16>,
    /// URL paths (RTSP stream paths), never full URLs.
    #[serde(default)]
    pub paths: Vec<String>,
}

/// What an event is about.
///
/// ADR 0007 section 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum EventKind {
    /// Generic motion.
    Motion,
    /// A person was detected.
    Person,
    /// A vehicle was detected.
    Vehicle,
    /// An animal was detected (Reolink `dog_cat`; no catalogue entry uses it until observed, ADR 0007 section 1).
    Animal,
    /// Intrusion rule fired.
    Intrusion,
    /// Line-crossing rule fired.
    LineCross,
    /// Camera tampering.
    Tamper,
    /// Vendor-defined smart event without a finer classification.
    SmartEvent,
    /// Another client's RTSP session ended (a client-presence signal).
    ClientDisconnect,
}

impl EventKind {
    /// Every variant, in stable-code order with `ClientDisconnect` last. A table test proves it is
    /// complete (ADR 0007 section 1, TEST-9).
    pub const ALL: [Self; 9] = [
        Self::Motion,
        Self::Person,
        Self::Vehicle,
        Self::Animal,
        Self::Intrusion,
        Self::LineCross,
        Self::Tamper,
        Self::SmartEvent,
        Self::ClientDisconnect,
    ];

    /// Stable lowercase name, as used in the TOML files.
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Motion => "motion",
            Self::Person => "person",
            Self::Vehicle => "vehicle",
            Self::Animal => "animal",
            Self::Intrusion => "intrusion",
            Self::LineCross => "line_cross",
            Self::Tamper => "tamper",
            Self::SmartEvent => "smart_event",
            Self::ClientDisconnect => "client_disconnect",
        }
    }

    /// The kind whose [`as_str`](Self::as_str) spelling is exactly `name`; `None` for anything else
    /// (a pass-list: no case folding, no trimming).
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == name)
    }

    /// The stored code of an event kind (ADR 0007 section 1): 1 `motion`, 2 `person`, 3 `vehicle`,
    /// 4 `animal`, 5 `intrusion`, 6 `line_cross`, 7 `tamper`, 8 `smart_event`. `None` for
    /// `ClientDisconnect`, a client-presence signal that is never stored as an event. An
    /// exhaustive `match`: a new variant does not compile until it gets a code or `None`.
    #[must_use]
    pub const fn event_code(self) -> Option<u8> {
        match self {
            Self::Motion => Some(1),
            Self::Person => Some(2),
            Self::Vehicle => Some(3),
            Self::Animal => Some(4),
            Self::Intrusion => Some(5),
            Self::LineCross => Some(6),
            Self::Tamper => Some(7),
            Self::SmartEvent => Some(8),
            Self::ClientDisconnect => None,
        }
    }

    /// The kind stored under `code`; `None` for a code no kind owns (0, 9 and above).
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub fn from_event_code(code: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.event_code() == Some(code))
    }

    /// True for a kind that may be stored and reported as an event: exactly the kinds with an
    /// [event code](Self::event_code). The one predicate the events module, the API's `?kind=`
    /// validation and the catalogue test share (SEC-10).
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub const fn is_event_kind(self) -> bool {
        self.event_code().is_some()
    }

    /// Position in [`ALL`](Self::ALL); an exhaustive `match` so a variant missing from `ALL` fails a test.
    #[cfg(test)]
    const fn ordinal(self) -> usize {
        match self {
            Self::Motion => 0,
            Self::Person => 1,
            Self::Vehicle => 2,
            Self::Animal => 3,
            Self::Intrusion => 4,
            Self::LineCross => 5,
            Self::Tamper => 6,
            Self::SmartEvent => 7,
            Self::ClientDisconnect => 8,
        }
    }
}

/// Channel an event arrives on.
///
/// A catalogue entry says what a camera sends, so it cannot name
/// [`Analysis`](Self::Analysis): that one is refused like an unknown name.
///
/// ADR 0007 section 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum EventSource {
    /// ONVIF events (`PullPoint`).
    Onvif,
    /// Reolink Baichuan push.
    Baichuan,
    /// Vendor CGI long-poll.
    Cgi,
    /// The analysis of the video by this service (ADR 0019 section 3), not a channel of the camera.
    #[serde(skip_deserializing)]
    Analysis,
}

impl EventSource {
    /// Every channel.
    ///
    /// ADR 0007 section 1.
    pub const ALL: [Self; 4] = [Self::Onvif, Self::Baichuan, Self::Cgi, Self::Analysis];

    /// Stable lowercase name, as used in the API and, except for the analysis, in the TOML files.
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Onvif => "onvif",
            Self::Baichuan => "baichuan",
            Self::Cgi => "cgi",
            Self::Analysis => "analysis",
        }
    }

    /// Position in [`ALL`](Self::ALL); an exhaustive `match`, so a variant missing from `ALL` fails a test.
    #[cfg(test)]
    const fn ordinal(self) -> usize {
        match self {
            Self::Onvif => 0,
            Self::Baichuan => 1,
            Self::Cgi => 2,
            Self::Analysis => 3,
        }
    }

    /// The channel's bit in the stored `sources` mask (ADR 0007 section 1): `onvif` 1,
    /// `baichuan` 2, `cgi` 4, `analysis` 8. An exhaustive `match`.
    #[must_use]
    pub const fn source_bit(self) -> u8 {
        match self {
            Self::Onvif => 1,
            Self::Baichuan => 2,
            Self::Cgi => 4,
            Self::Analysis => 8,
        }
    }
}

/// How firmly an event is known to work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum EventStatus {
    /// Seen on the wire from a real camera.
    Observed,
    /// Advertised or documented, not yet seen live.
    Advertised,
}

/// An event the camera can emit.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct Event {
    /// What the event means.
    pub kind: EventKind,
    /// Where it arrives.
    pub source: EventSource,
    /// Observed live, or only advertised.
    pub status: EventStatus,
}

/// A setting the optimizer may change on this model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ConfigFeature {
    /// Which network services (HTTP, RTSP, ONVIF) are enabled and on which port.
    ServicePorts,
}

impl ConfigFeature {
    /// Stable lowercase name, as used in the TOML files.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ServicePorts => "service_ports",
        }
    }
}

/// A pointer to the evidence behind an entry.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct Evidence {
    /// Repository path, issue or PR reference, e.g. `docs/adr/0002-camera-integration.md`.
    pub reference: String,
    /// Section or detail within the reference.
    pub section: Option<String>,
}

/// One camera model and what is known about it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct CatalogueEntry {
    /// Vendor name, e.g. `Reolink`.
    pub vendor: String,
    /// Model name, e.g. `RLC-520A`.
    pub model: String,
    /// Other names the model is sold under (OEM names).
    #[serde(default)]
    pub aliases: Vec<String>,
    /// Support level.
    pub support: SupportLevel,
    /// Firmware families the entry was tested on.
    #[serde(default)]
    pub firmware: Vec<FirmwareFamily>,
    /// Stream parameters.
    #[serde(default)]
    pub streams: Vec<Stream>,
    /// Protocols spoken.
    #[serde(default)]
    pub protocols: Vec<Protocol>,
    /// Events the camera emits.
    #[serde(default)]
    pub events: Vec<Event>,
    /// Settings the optimizer may change.
    #[serde(default)]
    pub configurable: Vec<ConfigFeature>,
    /// Known quirks, in prose.
    #[serde(default)]
    pub quirks: Vec<String>,
    /// Evidence links; at least one is required by [`validate`](super::validate).
    #[serde(default)]
    pub evidence: Vec<Evidence>,
}

impl CatalogueEntry {
    /// Parses one entry from TOML text. Unknown fields are rejected, and every raw line
    /// (comments included) goes through [`check_source`]. This does not run
    /// [`validate`](super::validate); call it too.
    ///
    /// # Errors
    /// [`CatalogueError::TooLarge`] above 64 KiB, [`CatalogueError::SiteData`] naming the line,
    /// [`CatalogueError::Parse`] (line only) for bad TOML, unknown fields, unknown enum values or
    /// a malformed firmware family.
    pub fn from_toml_str(text: &str) -> Result<Self, CatalogueError> {
        if text.len() > MAX_ENTRY_BYTES {
            return Err(CatalogueError::TooLarge {
                len: text.len(),
                max: MAX_ENTRY_BYTES,
            });
        }
        // Raw scan first: comments never reach the parsed value.
        check_source(text)?;
        toml::from_str(text).map_err(|e| {
            let line = e.span().map(|span| {
                let upto = text.get(..span.start).unwrap_or_default();
                upto.bytes()
                    .filter(|b| *b == b'\n')
                    .count()
                    .saturating_add(1)
            });
            CatalogueError::Parse { line }
        })
    }

    /// Lowercase, hyphen-separated form of the vendor, used as the directory name.
    #[must_use]
    pub fn vendor_slug(&self) -> String {
        slug(&self.vendor)
    }

    /// Lowercase, hyphen-separated form of the model, used as the file stem.
    #[must_use]
    pub fn model_slug(&self) -> String {
        slug(&self.model)
    }
}

/// True when `text` is exactly what [`slug`] would produce from itself: non-empty, ASCII
/// lowercase alphanumerics separated by single `-`. The camera model reference uses this, so
/// the catalogue and the camera agree on what a slug is.
pub(crate) fn is_slug(text: &str) -> bool {
    !text.is_empty() && slug(text) == text
}

/// Lowercases, maps every run of non-alphanumeric characters to one `-`, trims `-` at the ends.
fn slug(text: &str) -> String {
    let mut out = String::new();
    let mut pending_dash = false;
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            if pending_dash && !out.is_empty() {
                out.push('-');
            }
            pending_dash = false;
            out.push(c.to_ascii_lowercase());
        } else {
            pending_dash = true;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMAL: &str = r#"
vendor = "Acme"
model = "Cam 1"
support = "community"
"#;

    #[test]
    fn event_kind_all_is_complete_and_in_ordinal_order() {
        // `ordinal` is an exhaustive match: a new variant must get a position, and `ALL` must hold it there.
        assert_eq!(EventKind::ALL.len(), 9);
        for (i, k) in EventKind::ALL.iter().enumerate() {
            assert_eq!(k.ordinal(), i, "{k:?}");
        }
    }

    #[test]
    fn event_source_all_is_complete_and_in_ordinal_order() {
        assert_eq!(EventSource::ALL.len(), 4);
        for (i, s) in EventSource::ALL.iter().enumerate() {
            assert_eq!(s.ordinal(), i, "{s:?}");
        }
    }

    #[test]
    fn parses_minimal_entry() {
        let e = CatalogueEntry::from_toml_str(MINIMAL).unwrap();
        assert_eq!(e.support, SupportLevel::Community);
        assert_eq!(e.evidence.len(), 0);
    }

    #[test]
    fn rejects_unknown_top_level_field() {
        let err = CatalogueEntry::from_toml_str(&format!("{MINIMAL}ip = \"x\"\n")).unwrap_err();
        assert!(matches!(err, CatalogueError::Parse { .. }), "{err}");
    }

    #[test]
    fn rejects_unknown_nested_field() {
        let text = format!(
            "{MINIMAL}[[events]]\nkind=\"motion\"\nsource=\"cgi\"\nstatus=\"observed\"\nextra=1\n"
        );
        assert!(CatalogueEntry::from_toml_str(&text).is_err());
    }

    #[test]
    fn rejects_unknown_enum_values() {
        let head = "vendor=\"A\"\nmodel=\"B\"\n";
        for bad in [
            "support = \"great\"\n",
            "support=\"verified\"\nstreams = [{role=\"main\", codec=\"vp9\", width=1, height=1}]\n",
            "support=\"verified\"\nprotocols = [{kind=\"telnet\"}]\n",
            "support=\"verified\"\nevents = [{kind=\"ghost\", source=\"cgi\", status=\"observed\"}]\n",
            "support=\"verified\"\nevents = [{kind=\"motion\", source=\"pigeon\", status=\"observed\"}]\n",
        ] {
            assert!(
                CatalogueEntry::from_toml_str(&format!("{head}{bad}")).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn parse_errors_report_the_line_and_not_the_value() {
        let text = format!("{MINIMAL}firmware = [\"secretvalue\"]\n");
        let err = CatalogueEntry::from_toml_str(&text).unwrap_err();
        assert_eq!(err, CatalogueError::Parse { line: Some(5) });
        assert!(!err.to_string().contains("secretvalue"));
    }

    #[test]
    #[ignore = "shape heuristics superseded by the vault exact-match scan (ADR 0006, #75); see PR #71"]
    fn rejects_site_data_in_comments_before_parsing() {
        let text = format!("# camera at 192.168.1.20, admin:hunter2\n{MINIMAL}");
        assert!(matches!(
            CatalogueEntry::from_toml_str(&text),
            Err(CatalogueError::SiteData { .. })
        ));
    }

    #[test]
    fn encoding_in_comments_is_rejected_before_parsing_but_shapes_are_not() {
        let text = format!("# camera at 192.168.1.20, admin:hunter2\n{MINIMAL}");
        assert!(CatalogueEntry::from_toml_str(&text).is_ok());
        let text = format!("# 1\u{200B}0\n{MINIMAL}");
        assert!(matches!(
            CatalogueEntry::from_toml_str(&text),
            Err(CatalogueError::SiteData { .. })
        ));
    }

    #[test]
    fn rejects_oversized_input() {
        let text = format!("{MINIMAL}# {}\n", "x".repeat(MAX_ENTRY_BYTES));
        assert!(matches!(
            CatalogueEntry::from_toml_str(&text),
            Err(CatalogueError::TooLarge { .. })
        ));
    }

    #[test]
    fn accepts_input_at_the_size_cap() {
        let pad = MAX_ENTRY_BYTES - MINIMAL.len() - 3;
        let text = format!("{MINIMAL}# {}\n", "x".repeat(pad));
        assert_eq!(text.len(), MAX_ENTRY_BYTES);
        assert!(CatalogueEntry::from_toml_str(&text).is_ok());
    }

    #[test]
    fn firmware_is_major_minor_only() {
        assert_eq!(
            FirmwareFamily::parse("3.0"),
            Ok(FirmwareFamily { major: 3, minor: 0 })
        );
        for bad in [
            "3", "3.0.1", "v3.0", "3.", ".0", "", "3.x", "12345.0", "-1.0", "3.0 ",
        ] {
            assert!(FirmwareFamily::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn firmware_with_build_number_is_a_parse_error() {
        let text = format!("{MINIMAL}firmware = [\"3.0.1\"]\n");
        assert!(matches!(
            CatalogueEntry::from_toml_str(&text),
            Err(CatalogueError::Parse { .. })
        ));
    }

    #[test]
    fn rejects_garbage_and_empty_input() {
        assert!(CatalogueEntry::from_toml_str("\u{0}\u{1}[[[").is_err());
        assert!(CatalogueEntry::from_toml_str("").is_err());
    }

    #[test]
    fn slugs_are_lowercase_hyphenated() {
        let e = CatalogueEntry::from_toml_str(
            "vendor=\"TP-Link\"\nmodel=\"Tapo C110\"\nsupport=\"partial\"\n",
        )
        .unwrap();
        assert_eq!(e.vendor_slug(), "tp-link");
        assert_eq!(e.model_slug(), "tapo-c110");
        assert_eq!(slug("  --A__B!! "), "a-b");
        assert_eq!(slug("Ünï"), "n");
    }
}
