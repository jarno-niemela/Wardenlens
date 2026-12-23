//! The camera catalogue (`cameras/`, #32) compiled into the binary, and what `camera add` reads
//! from an entry: its RTSP paths and the ports of its RTSP and ONVIF services.
//!
//! The files are embedded with `include_str!`, so the binary needs no data directory and the
//! catalogue it runs with is the one it was built from. A test lists `cameras/` and fails when a
//! file is missing from [`SOURCES`], so a new entry cannot be forgotten.

use std::num::NonZeroU16;

use wardenlens_core::camera::{CameraError, DEFAULT_RTSP_PORT, ModelRef};
use wardenlens_core::catalogue::{
    CatalogueEntry, CatalogueError, EventSource, ProtocolKind, validate,
};

/// Every entry of `cameras/`, in directory order.
const SOURCES: [&str; 4] = [
    include_str!("../../../../../cameras/dahua/ipc-hfw4431r-z.toml"),
    include_str!("../../../../../cameras/reolink/rlc-520a.toml"),
    include_str!("../../../../../cameras/rtt/rtt-8700.toml"),
    include_str!("../../../../../cameras/tp-link/tapo-c110.toml"),
];

/// The ONVIF HTTP port when the entry names none.
pub(super) const DEFAULT_ONVIF_PORT: NonZeroU16 = NonZeroU16::MIN.saturating_add(79);

/// Parses and validates the embedded entries.
///
/// # Errors
/// [`CatalogueError`] when an embedded file is invalid (a test pins that none is).
pub(super) fn load() -> Result<Vec<CatalogueEntry>, CatalogueError> {
    SOURCES
        .iter()
        .map(|text| {
            let entry = CatalogueEntry::from_toml_str(text)?;
            validate(&entry)?;
            Ok(entry)
        })
        .collect()
}

/// `vendor/model` as the two slugs of a [`ModelRef`].
///
/// # Errors
/// [`CameraError::ModelSlug`] when `text` has no `/` or a part is not a slug.
pub(super) fn parse_model(text: &str) -> Result<ModelRef, CameraError> {
    let (vendor, model) = text.split_once('/').ok_or(CameraError::ModelSlug)?;
    ModelRef::new(vendor, model)
}

/// The entry for `model`, if the catalogue has one.
pub(super) fn find<'a>(
    entries: &'a [CatalogueEntry],
    model: &ModelRef,
) -> Option<&'a CatalogueEntry> {
    entries
        .iter()
        .find(|e| ModelRef::from_entry(e).is_ok_and(|m| &m == model))
}

/// The entry's RTSP paths: the first is the main stream, the second the sub stream (the order
/// the catalogue files list them in).
pub(super) fn rtsp_paths(entry: &CatalogueEntry) -> (Option<&str>, Option<&str>) {
    let mut paths = entry
        .protocols
        .iter()
        .filter(|p| p.kind == ProtocolKind::Rtsp)
        .flat_map(|p| p.paths.iter().map(String::as_str));
    (paths.next(), paths.next())
}

/// The entry's RTSP path with the same part before `?` as `path` that shares the longest prefix
/// with it (so a sub stream's answer is pointed at the sub stream's path), for a refusal to name.
pub(super) fn listed_like<'a>(entry: &'a CatalogueEntry, path: &str) -> Option<&'a str> {
    fn head(p: &str) -> &str {
        p.split_once('?').map_or(p, |(h, _)| h)
    }
    let same = |l: &&str| head(l) == head(path);
    let common = |l: &&str| {
        l.bytes()
            .zip(path.bytes())
            .take_while(|(x, y)| x == y)
            .count()
    };
    // The first listed path among equals: `max_by_key` would take the last.
    let mut best: Option<(&str, usize)> = None;
    for l in entry
        .protocols
        .iter()
        .filter(|p| p.kind == ProtocolKind::Rtsp)
        .flat_map(|p| p.paths.iter().map(String::as_str))
        .filter(same)
    {
        let c = common(&l);
        if best.is_none_or(|(_, bc)| c > bc) {
            best = Some((l, c));
        }
    }
    best.map(|(l, _)| l)
}

/// The first port the entry gives for `kind`.
fn listed_port(entry: &CatalogueEntry, kind: ProtocolKind) -> Option<NonZeroU16> {
    entry
        .protocols
        .iter()
        .filter(|p| p.kind == kind)
        .find_map(|p| p.port.and_then(NonZeroU16::new))
}

/// The entry's RTSP port, else 554.
pub(super) fn rtsp_port(entry: &CatalogueEntry) -> NonZeroU16 {
    listed_port(entry, ProtocolKind::Rtsp).unwrap_or(DEFAULT_RTSP_PORT)
}

/// The entry's ONVIF port, else 80.
pub(super) fn onvif_port(entry: &CatalogueEntry) -> NonZeroU16 {
    listed_port(entry, ProtocolKind::Onvif).unwrap_or(DEFAULT_ONVIF_PORT)
}

/// Which event channel a model's catalogue entry gives a camera (ARCH-7: the catalogue chooses,
/// never the camera id).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EventChannel {
    /// The model has no catalogue entry.
    Unlisted,
    /// The entry lists no `[[events]]` of a channel this build has a driver for.
    NotListed,
    /// The entry lists Baichuan events and no other usable ones, but names no Baichuan port.
    NoPort,
    /// ONVIF events; the ONVIF HTTP port (the entry's, else 80).
    Onvif(NonZeroU16),
    /// Baichuan events; the entry's Baichuan port.
    Baichuan(NonZeroU16),
}

/// The one event channel of `model`. When an entry lists more than one, the vendor's own channel
/// comes first and ONVIF is the fallback (ADR 0002, Decision).
pub(crate) fn event_channel(entries: &[CatalogueEntry], model: &ModelRef) -> EventChannel {
    let Some(entry) = find(entries, model) else {
        return EventChannel::Unlisted;
    };
    let lists = |source| entry.events.iter().any(|e| e.source == source);
    let baichuan = lists(EventSource::Baichuan);
    match listed_port(entry, ProtocolKind::Baichuan) {
        Some(port) if baichuan => EventChannel::Baichuan(port),
        _ if lists(EventSource::Onvif) => EventChannel::Onvif(onvif_port(entry)),
        _ if baichuan => EventChannel::NoPort,
        _ => EventChannel::NotListed,
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write;

    use super::*;

    #[test]
    fn the_embedded_entries_are_valid_and_cover_the_cameras_directory() {
        let entries = load().unwrap();
        assert_eq!(entries.len(), SOURCES.len());
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../cameras");
        let mut on_disk = Vec::new();
        for vendor in std::fs::read_dir(&root).unwrap() {
            let vendor = vendor.unwrap().path();
            if !vendor.is_dir() {
                continue;
            }
            for file in std::fs::read_dir(&vendor).unwrap() {
                let text = std::fs::read_to_string(file.unwrap().path()).unwrap();
                on_disk.push(text);
            }
        }
        on_disk.sort();
        let mut embedded: Vec<String> = SOURCES.iter().map(|s| (*s).to_owned()).collect();
        embedded.sort();
        assert_eq!(on_disk, embedded, "add the new file to SOURCES");
    }

    #[test]
    fn models_parse_as_vendor_slash_model() {
        assert!(parse_model("reolink/rlc-520a").is_ok());
        for bad in [
            "",
            "reolink",
            "/rlc",
            "reolink/",
            "Reolink/RLC",
            "a/b/c",
            "a b/c",
        ] {
            assert!(parse_model(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn paths_and_ports_come_from_the_entry() {
        let entries = load().unwrap();
        let reolink = find(&entries, &parse_model("reolink/rlc-520a").unwrap()).unwrap();
        assert_eq!(
            rtsp_paths(reolink),
            (Some("/h264Preview_01_main"), Some("/h264Preview_01_sub"))
        );
        assert_eq!(rtsp_port(reolink).get(), 554);
        assert_eq!(onvif_port(reolink).get(), 8000);
        // The Dahua entry names no RTSP port and an ONVIF port of 80.
        let dahua = find(&entries, &parse_model("dahua/ipc-hfw4431r-z").unwrap()).unwrap();
        assert_eq!(rtsp_port(dahua), DEFAULT_RTSP_PORT);
        assert!(find(&entries, &parse_model("acme/none").unwrap()).is_none());
    }

    fn port(p: u16) -> NonZeroU16 {
        NonZeroU16::new(p).unwrap()
    }

    /// TEST-9: every embedded entry, against what its own `[[events]]` and `[[protocols]]` say;
    /// plus an unlisted model.
    #[test]
    fn the_event_channel_follows_the_catalogue_entry_for_every_model() {
        let entries = load().unwrap();
        for e in &entries {
            let model = ModelRef::from_entry(e).unwrap();
            let sources: Vec<&str> = e.events.iter().map(|ev| ev.source.as_str()).collect();
            let want = if sources.contains(&"baichuan") {
                let own = e
                    .protocols
                    .iter()
                    .find(|p| p.kind == ProtocolKind::Baichuan)
                    .unwrap();
                EventChannel::Baichuan(port(own.port.unwrap()))
            } else if sources.contains(&"onvif") {
                EventChannel::Onvif(onvif_port(e))
            } else {
                EventChannel::NotListed
            };
            assert_eq!(event_channel(&entries, &model), want, "{model:?}");
        }
        // The fixed points the table above rests on: one entry per answer.
        let of = |m: &str| event_channel(&entries, &parse_model(m).unwrap());
        assert_eq!(of("tp-link/tapo-c110"), EventChannel::Onvif(port(2020)));
        assert_eq!(of("reolink/rlc-520a"), EventChannel::Baichuan(port(9000)));
        assert_eq!(of("dahua/ipc-hfw4431r-z"), EventChannel::NotListed);
        assert_eq!(of("rtt/rtt-8700"), EventChannel::NotListed);
        assert_eq!(of("acme/none"), EventChannel::Unlisted);
    }

    /// TEST-9: every set of channels an entry can list, with and without a Baichuan port. The
    /// ports are not the usual ones, so a constant in the code would show.
    #[test]
    fn the_vendor_channel_comes_before_onvif_and_needs_a_port() {
        let onvif = EventChannel::Onvif(port(2121));
        let baichuan = EventChannel::Baichuan(port(9123));
        let none = EventChannel::NotListed;
        let table: [(&[&str], EventChannel, EventChannel); 8] = [
            // events, with a Baichuan port, without one
            (&[], none, none),
            (&["cgi"], none, none),
            (&["onvif"], onvif, onvif),
            (&["onvif", "cgi"], onvif, onvif),
            (&["baichuan"], baichuan, EventChannel::NoPort),
            (&["baichuan", "cgi"], baichuan, EventChannel::NoPort),
            (&["onvif", "baichuan"], baichuan, onvif),
            (&["cgi", "onvif", "baichuan"], baichuan, onvif),
        ];
        for (sources, with_port, without) in table {
            for (baichuan_port, want) in [("port = 9123\n", with_port), ("", without)] {
                let mut text = format!(
                    "vendor = \"Acme\"\nmodel = \"M1\"\nsupport = \"partial\"\n\
                     [[protocols]]\nkind = \"onvif\"\nport = 2121\n\
                     [[protocols]]\nkind = \"baichuan\"\n{baichuan_port}\
                     [[evidence]]\nreference = \"synthetic\"\n"
                );
                for source in sources {
                    write!(text, "[[events]]\nkind = \"motion\"\nsource = \"{source}\"\nstatus = \"observed\"\n").unwrap();
                }
                let entry = CatalogueEntry::from_toml_str(&text).unwrap();
                let got = event_channel(&[entry], &parse_model("acme/m1").unwrap());
                assert_eq!(got, want, "{sources:?} {baichuan_port:?}");
            }
        }
    }
}
