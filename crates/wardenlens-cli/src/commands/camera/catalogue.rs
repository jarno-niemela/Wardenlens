//! The camera catalogue (`cameras/`, #32) compiled into the binary, and what `camera add` reads
//! from an entry: its RTSP paths and the ports of its RTSP and ONVIF services.
//!
//! The files are embedded with `include_str!`, so the binary needs no data directory and the
//! catalogue it runs with is the one it was built from. A test lists `cameras/` and fails when a
//! file is missing from [`SOURCES`], so a new entry cannot be forgotten.

use std::num::NonZeroU16;

use wardenlens_core::camera::{CameraError, DEFAULT_RTSP_PORT, ModelRef, RtspPath};
use wardenlens_core::catalogue::{
    CatalogueEntry, CatalogueError, EventKind, EventSource, ProtocolKind, validate,
};
use wardenlens_core::motion::{CameraMotion, ChannelFault};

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
    /// The entry lists events of the vendor's own channel and no other usable ones, but names no
    /// port for that channel.
    NoPort,
    /// Dahua CGI events, but neither the camera's main stream path nor the entry's says which
    /// channel the camera is.
    NoChannel,
    /// ONVIF events; the ONVIF HTTP port (the entry's, else 80).
    Onvif(NonZeroU16),
    /// Baichuan events; the entry's Baichuan port.
    Baichuan(NonZeroU16),
    /// Dahua CGI events.
    Cgi {
        /// The entry's `dahua_cgi` port.
        port: NonZeroU16,
        /// The `index` of this camera's events.
        index: u16,
    },
}

/// The one event channel of a camera of `model` whose main stream is `main`. When an entry lists
/// more than one, the vendor's own channel comes first and ONVIF is the fallback (ADR 0002,
/// Decision).
pub(crate) fn event_channel(
    entries: &[CatalogueEntry],
    model: &ModelRef,
    main: &RtspPath,
) -> EventChannel {
    let Some(entry) = find(entries, model) else {
        return EventChannel::Unlisted;
    };
    let lists = |source| entry.events.iter().any(|e| e.source == source);
    let usable = |source, kind| listed_port(entry, kind).filter(|_| lists(source));
    if let Some(port) = usable(EventSource::Baichuan, ProtocolKind::Baichuan) {
        EventChannel::Baichuan(port)
    } else if let Some(port) = usable(EventSource::Cgi, ProtocolKind::DahuaCgi) {
        cgi_index(main, entry).map_or(EventChannel::NoChannel, |index| EventChannel::Cgi {
            port,
            index,
        })
    } else if lists(EventSource::Onvif) {
        EventChannel::Onvif(onvif_port(entry))
    } else if lists(EventSource::Baichuan) || lists(EventSource::Cgi) {
        EventChannel::NoPort
    } else {
        EventChannel::NotListed
    }
}

/// What is known of the login of a camera.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StoredLogin {
    /// The vault has one.
    Present,
    /// The vault has none.
    Missing,
    /// The vault could not be read, or nobody looked.
    NotChecked,
}

/// What the catalogue and the login say about the motion events of a camera of `model` whose main
/// stream is `main`. Only its [`event_channel`] counts, because the service listens to no other one.
/// The vendor channels do nothing without a login. ONVIF is asked without one too, and some cameras
/// answer that, so a missing login is no fault there.
pub(crate) fn camera_motion(
    entries: &[CatalogueEntry],
    model: &ModelRef,
    main: &RtspPath,
    login: StoredLogin,
) -> CameraMotion {
    let lists = |source| {
        find(entries, model).is_some_and(|entry| {
            let mut events = entry.events.iter();
            events.any(|e| e.kind == EventKind::Motion && e.source == source)
        })
    };
    let with_login = match login {
        StoredLogin::Missing => CameraMotion::Unusable(ChannelFault::NoPassword),
        StoredLogin::Present | StoredLogin::NotChecked => CameraMotion::Reported,
    };
    let (is_listed, motion) = match event_channel(entries, model, main) {
        EventChannel::Unlisted | EventChannel::NotListed => (false, CameraMotion::None),
        EventChannel::Onvif(_) => (lists(EventSource::Onvif), CameraMotion::Reported),
        EventChannel::Baichuan(_) => (lists(EventSource::Baichuan), with_login),
        EventChannel::Cgi { .. } => (lists(EventSource::Cgi), with_login),
        EventChannel::NoChannel => (
            lists(EventSource::Cgi),
            CameraMotion::Unusable(ChannelFault::NoChannelNumber),
        ),
        EventChannel::NoPort => (
            lists(EventSource::Baichuan) || lists(EventSource::Cgi),
            CameraMotion::Unusable(ChannelFault::NoPort),
        ),
    };
    if is_listed {
        motion
    } else {
        CameraMotion::None
    }
}

/// The `index` of a Dahua camera's events: `channel=` of its main stream path, else of the entry's
/// first RTSP path, minus 1. That the RTSP path counts channels from 1 like the CGI requests do is
/// an inference (`docs/drivers/wardenlens-dahua.md`, "In `serve`").
fn cgi_index(main: &RtspPath, entry: &CatalogueEntry) -> Option<u16> {
    let listed = || {
        let path = RtspPath::new(rtsp_paths(entry).0?).ok()?;
        channel_param(path.query()?)
    };
    main.query()
        .and_then(channel_param)
        .or_else(listed)
        .map(|channel| channel.get().saturating_sub(1))
}

/// The value of the one `channel` parameter of a query. A repeated one, and anything but ASCII
/// digits of 1 to 65535, is no answer.
fn channel_param(query: &str) -> Option<NonZeroU16> {
    let mut values = query.split('&').filter_map(|p| p.strip_prefix("channel="));
    let value = values.next().filter(|_| values.next().is_none())?;
    // `parse` alone would take a sign.
    let digits = value.bytes().all(|b| b.is_ascii_digit());
    digits.then(|| value.parse().ok()).flatten()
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

    fn main_path(path: &str) -> RtspPath {
        RtspPath::new(path).unwrap()
    }

    /// TEST-9: every embedded entry, against what its own `[[events]]` and `[[protocols]]` say;
    /// plus an unlisted model.
    #[test]
    fn the_event_channel_follows_the_catalogue_entry_for_every_model() {
        let entries = load().unwrap();
        let main = main_path("/s1");
        for e in &entries {
            let model = ModelRef::from_entry(e).unwrap();
            let sources: Vec<&str> = e.events.iter().map(|ev| ev.source.as_str()).collect();
            let own = |kind| {
                let own = e.protocols.iter().find(|p| p.kind == kind).unwrap();
                port(own.port.unwrap())
            };
            let want = if sources.contains(&"baichuan") {
                EventChannel::Baichuan(own(ProtocolKind::Baichuan))
            } else if sources.contains(&"cgi") {
                EventChannel::Cgi {
                    port: own(ProtocolKind::DahuaCgi),
                    index: 0,
                }
            } else if sources.contains(&"onvif") {
                EventChannel::Onvif(onvif_port(e))
            } else {
                EventChannel::NotListed
            };
            assert_eq!(event_channel(&entries, &model, &main), want, "{model:?}");
        }
        // The fixed points the table above rests on: one entry per answer.
        let of = |m: &str| event_channel(&entries, &parse_model(m).unwrap(), &main);
        assert_eq!(of("tp-link/tapo-c110"), EventChannel::Onvif(port(2020)));
        assert_eq!(of("reolink/rlc-520a"), EventChannel::Baichuan(port(9000)));
        assert_eq!(
            of("dahua/ipc-hfw4431r-z"),
            EventChannel::Cgi {
                port: port(80),
                index: 0
            }
        );
        assert_eq!(of("rtt/rtt-8700"), EventChannel::NotListed);
        assert_eq!(of("acme/none"), EventChannel::Unlisted);
    }

    /// TEST-9: every set of channels an entry can list, with and without a port for each vendor
    /// channel. The ports are not the usual ones, so a constant in the code would show.
    #[test]
    fn the_vendor_channel_comes_before_onvif_and_needs_a_port() {
        let o = EventChannel::Onvif(port(2121));
        let b = EventChannel::Baichuan(port(9123));
        let c = EventChannel::Cgi {
            port: port(8123),
            index: 4,
        };
        let (none, no_port) = (EventChannel::NotListed, EventChannel::NoPort);
        let table: [(&[&str], [EventChannel; 4]); 8] = [
            // events; ports for: both vendor channels, only Baichuan, only CGI, neither
            (&[], [none; 4]),
            (&["onvif"], [o; 4]),
            (&["cgi"], [c, no_port, c, no_port]),
            (&["onvif", "cgi"], [c, o, c, o]),
            (&["baichuan"], [b, b, no_port, no_port]),
            (&["onvif", "baichuan"], [b, b, o, o]),
            (&["baichuan", "cgi"], [b, b, c, no_port]),
            (&["cgi", "onvif", "baichuan"], [b, b, c, o]),
        ];
        let ports = [(true, true), (true, false), (false, true), (false, false)];
        for (sources, wants) in table {
            for ((baichuan, cgi), want) in ports.into_iter().zip(wants) {
                let line = |has: bool, port: u16| {
                    if has {
                        format!("port = {port}\n")
                    } else {
                        String::new()
                    }
                };
                let (baichuan, cgi) = (line(baichuan, 9123), line(cgi, 8123));
                let mut text = format!(
                    "vendor = \"Acme\"\nmodel = \"M1\"\nsupport = \"partial\"\n\
                     [[protocols]]\nkind = \"onvif\"\nport = 2121\n\
                     [[protocols]]\nkind = \"baichuan\"\n{baichuan}\
                     [[protocols]]\nkind = \"dahua_cgi\"\n{cgi}\
                     [[evidence]]\nreference = \"synthetic\"\n"
                );
                for source in sources {
                    write!(text, "[[events]]\nkind = \"motion\"\nsource = \"{source}\"\nstatus = \"observed\"\n").unwrap();
                }
                let entry = CatalogueEntry::from_toml_str(&text).unwrap();
                let model = parse_model("acme/m1").unwrap();
                let got = event_channel(&[entry], &model, &main_path("/live?channel=5"));
                assert_eq!(got, want, "{sources:?} {baichuan:?} {cgi:?}");
            }
        }
    }

    /// TEST-9: motion or something else on each channel, with a port for the vendor channels or not, and
    /// a main stream path that has a channel number or not.
    #[test]
    fn motion_counts_only_on_the_channel_that_is_used() {
        use CameraMotion::{None as No, Reported as Yes, Unusable};
        const M: &str = "motion";
        const P: &str = "person";
        type Row = (&'static [(&'static str, &'static str)], [CameraMotion; 3]);
        let no_port = Unusable(ChannelFault::NoPort);
        let no_number = Unusable(ChannelFault::NoChannelNumber);
        // events; the answer with ports and a number, with ports only, without ports
        let table: [Row; 14] = [
            (&[], [No, No, No]),
            (&[("onvif", M)], [Yes, Yes, Yes]),
            (&[("onvif", P)], [No, No, No]),
            (&[("onvif", P), ("onvif", M)], [Yes, Yes, Yes]),
            (&[("baichuan", M)], [Yes, Yes, no_port]),
            (&[("baichuan", P)], [No, No, No]),
            (&[("cgi", M)], [Yes, no_number, no_port]),
            (&[("cgi", P)], [No, No, No]),
            // Motion on a channel that gives way to another one is not received.
            (&[("baichuan", P), ("onvif", M)], [No, No, Yes]),
            (&[("cgi", P), ("onvif", M)], [No, No, Yes]),
            (&[("baichuan", P), ("cgi", M)], [No, No, no_port]),
            (&[("baichuan", M), ("cgi", P)], [Yes, Yes, no_port]),
            (&[("baichuan", M), ("onvif", P)], [Yes, Yes, No]),
            (&[("cgi", M), ("onvif", P)], [Yes, no_number, No]),
        ];
        for (events, wants) in table {
            for ((port, main), want) in [
                ("port = 8123\n", "/live?channel=5"),
                ("port = 8123\n", "/live"),
                ("", "/live?channel=5"),
            ]
            .into_iter()
            .zip(wants)
            {
                let mut text = format!(
                    "vendor = \"Acme\"\nmodel = \"M1\"\nsupport = \"partial\"\n\
                     [[protocols]]\nkind = \"baichuan\"\n{port}\
                     [[protocols]]\nkind = \"dahua_cgi\"\n{port}\
                     [[evidence]]\nreference = \"synthetic\"\n"
                );
                for (source, kind) in events {
                    write!(text, "[[events]]\nkind = \"{kind}\"\nsource = \"{source}\"\nstatus = \"observed\"\n").unwrap();
                }
                let entries = [CatalogueEntry::from_toml_str(&text).unwrap()];
                let of = |model, login| {
                    let model = parse_model(model).unwrap();
                    camera_motion(&entries, &model, &main_path(main), login)
                };
                let is_onvif = matches!(
                    event_channel(&entries, &parse_model("acme/m1").unwrap(), &main_path(main)),
                    EventChannel::Onvif(_)
                );
                let without = match want {
                    Yes if !is_onvif => Unusable(ChannelFault::NoPassword),
                    other => other,
                };
                for (login, want) in [
                    (StoredLogin::Present, want),
                    (StoredLogin::NotChecked, want),
                    (StoredLogin::Missing, without),
                ] {
                    let case = format!("{events:?} {port:?} {main} {login:?}");
                    assert_eq!(of("acme/m1", login), want, "{case}");
                    assert_eq!(of("acme/none", login), No, "{case}");
                }
            }
        }
    }

    /// An entry with CGI events, a port, an ONVIF channel to fall back to, and one RTSP path.
    fn cgi_entry(rtsp_path: &str) -> CatalogueEntry {
        CatalogueEntry::from_toml_str(&format!(
            "vendor = \"Acme\"\nmodel = \"M1\"\nsupport = \"partial\"\n\
             [[protocols]]\nkind = \"rtsp\"\npaths = [\"{rtsp_path}\", \"/x?channel=9\"]\n\
             [[protocols]]\nkind = \"dahua_cgi\"\nport = 8123\n\
             [[protocols]]\nkind = \"onvif\"\nport = 2121\n\
             [[events]]\nkind = \"motion\"\nsource = \"cgi\"\nstatus = \"observed\"\n\
             [[events]]\nkind = \"motion\"\nsource = \"onvif\"\nstatus = \"observed\"\n\
             [[evidence]]\nreference = \"synthetic\"\n"
        ))
        .unwrap()
    }

    /// TEST-9: the forms `channel=` can take in a path. An unusable one is as good as none: the
    /// other path is asked, and without a usable one in either there is no source, not channel 0
    /// and not ONVIF. (A path holds no `%`: [`RtspPath`] refuses it.)
    #[test]
    fn the_cgi_index_is_the_channel_of_the_main_path_else_of_the_entry_minus_one() {
        let table = [
            ("/s1", None),
            ("/s1?", None),
            ("/channel=3", None),
            ("/channel=3?subtype=0", None),
            ("/cam?channel=1&subtype=0", Some(0)),
            ("/cam?subtype=0&channel=2", Some(1)),
            ("/cam?channel=007", Some(6)),
            ("/cam?channel=65535", Some(65534)),
            ("/cam?channel=65536", None),
            ("/cam?channel=99999999999999999999999999", None),
            ("/cam?channel=0", None),
            ("/cam?channel=", None),
            ("/cam?channel", None),
            ("/cam?channel=-1", None),
            ("/cam?channel=+1", None),
            ("/cam?channel=1x", None),
            ("/cam?channel=1?", None),
            ("/cam?subchannel=2", None),
            ("/cam?subchannel=2&channel=3", Some(2)),
            ("/cam?CHANNEL=2", None),
            ("/cam?channel=2&channel=2", None),
            ("/cam?channel=2&channel=3", None),
            ("/cam?channel=2&channel=", None),
        ];
        let model = parse_model("acme/m1").unwrap();
        let of = |main: &str, listed: &str| {
            event_channel(&[cgi_entry(listed)], &model, &main_path(main))
        };
        let cgi = |index: u16| EventChannel::Cgi {
            port: port(8123),
            index,
        };
        for (path, index) in table {
            let alone = index.map_or(EventChannel::NoChannel, cgi);
            assert_eq!(of(path, "/none"), alone, "main {path}");
            assert_eq!(of("/none", path), alone, "listed {path}");
            assert_eq!(
                of(path, "/cam?channel=8"),
                cgi(index.unwrap_or(7)),
                "main {path} comes first"
            );
        }
    }
}
