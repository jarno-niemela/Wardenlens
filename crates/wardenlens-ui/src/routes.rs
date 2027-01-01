//! The section table and client-route parsing (ADR 0010 sections 1 and 5).
//!
//! Pure: no router types, so it is tested natively. The wasm app asks [`resolve`] which view to render, so the tests
//! below cover the same code the browser runs.

/// A top-level section of the application, in navigation order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    /// Live camera grid.
    Live,
    /// Recent events and recordings.
    Recent,
    /// Archive browser.
    Archive,
    /// Camera inventory and health.
    Cameras,
    /// Settings.
    Settings,
}

impl Section {
    /// Every section, in navigation order.
    pub const ALL: [Section; 5] = [
        Section::Live,
        Section::Recent,
        Section::Archive,
        Section::Cameras,
        Section::Settings,
    ];

    /// The first path segment of the section, lower case. Equals a line of `ui-routes.txt`.
    pub const fn root(self) -> &'static str {
        match self {
            Section::Live => "live",
            Section::Recent => "recent",
            Section::Archive => "archive",
            Section::Cameras => "cameras",
            Section::Settings => "settings",
        }
    }

    /// The section's landing path, with a leading slash.
    pub const fn path(self) -> &'static str {
        match self {
            Section::Live => "/live",
            Section::Recent => "/recent",
            Section::Archive => "/archive",
            Section::Cameras => "/cameras",
            Section::Settings => "/settings",
        }
    }

    /// The human-readable name shown in the navigation.
    pub const fn label(self) -> &'static str {
        match self {
            Section::Live => "Live",
            Section::Recent => "Recent",
            Section::Archive => "Archive",
            Section::Cameras => "Cameras",
            Section::Settings => "Settings",
        }
    }
}

/// Roots that the server passes through to `index.html` but that have no page in this crate yet. None now: `login`
/// has its page (task #297).
pub const RESERVED_ROOTS: &[&str] = &[];

/// The root of the login page, an entry of `ui-routes.txt`. It takes no detail segment.
pub const LOGIN_ROOT: &str = "login";

/// The login page's path.
pub const LOGIN_PATH: &str = "/login";

/// What a browser path shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// A page of a section. The path may carry up to two detail segments, which the page validates itself.
    Section(Section),
    /// The login page, exactly `/login` (the return route travels in the query, which `resolve` never sees).
    Login,
    /// Anything else.
    NotFound,
}

/// The longest accepted detail segment, as in the server's pass-list.
const MAX_SEGMENT: usize = 64;

/// The path-segment pattern of ADR 0010 section 5: `^[A-Za-z0-9._~:+-]{1,64}$`, and not `.` or `..`.
pub fn is_valid_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment.len() <= MAX_SEGMENT
        && segment != "."
        && segment != ".."
        && segment.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b':' | b'+' | b'-')
        })
}

/// Resolves a browser path (no query string, no fragment) to a view.
///
/// `/` is the landing page and shows the live section. Any other path must be `/<root>`, `/<root>/<a>` or
/// `/<root>/<a>/<b>` with a known root and valid segments; everything else, including a trailing slash, `%`, `\\`,
/// `//` and a fourth segment, is [`Route::NotFound`].
pub fn resolve(path: &str) -> Route {
    if path == "/" {
        return Route::Section(Section::Live);
    }
    let Some(rest) = path.strip_prefix('/') else {
        return Route::NotFound;
    };
    let mut parts = rest.split('/');
    let Some(root) = parts.next() else {
        return Route::NotFound;
    };
    if root == LOGIN_ROOT {
        return if parts.next().is_none() {
            Route::Login
        } else {
            Route::NotFound
        };
    }
    let Some(section) = Section::ALL.into_iter().find(|s| s.root() == root) else {
        return Route::NotFound;
    };
    let details: Vec<&str> = parts.collect();
    if details.len() <= 2 && details.iter().all(|s| is_valid_segment(s)) {
        Route::Section(section)
    } else {
        Route::NotFound
    }
}

/// The camera id of a full-screen live path `/live/<id>` (task #305), or `None` for any other path. The id is a path
/// segment that passes [`is_valid_segment`]; `/live`, `/live/<a>/<b>` and every other section are `None`.
pub fn fullscreen_camera(path: &str) -> Option<&str> {
    let id = path.strip_prefix("/live/")?;
    is_valid_segment(id).then_some(id)
}

/// The path of the full-screen view of camera `id`, or `None` when `id` is not a valid path segment.
pub fn fullscreen_path(id: &str) -> Option<String> {
    is_valid_segment(id).then(|| format!("{}/{id}", Section::Live.path()))
}

/// The camera id of an Archive path that names one, `/archive/<id>` (task #780), or `None` for any other path. The same
/// rules as [`fullscreen_camera`]; the page decides what to show for an id that is no camera.
pub fn archive_camera(path: &str) -> Option<&str> {
    let id = path.strip_prefix("/archive/")?;
    is_valid_segment(id).then_some(id)
}

/// The path of the Archive page opened on camera `id`, or `None` when `id` is not a valid path segment.
pub fn archive_path(id: &str) -> Option<String> {
    is_valid_segment(id).then(|| format!("{}/{id}", Section::Archive.path()))
}

/// A page of the Settings section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsView {
    /// The settings themselves.
    Index,
    /// The own password (task #881).
    OwnPassword,
    /// The users, for admins (task #880).
    Users,
}

impl SettingsView {
    /// The view of a path of the section. A path that names no page of it shows the settings.
    pub fn of(path: &str) -> Self {
        match path {
            p if p == Self::OwnPassword.path() => Self::OwnPassword,
            p if p == Self::Users.path() => Self::Users,
            _ => Self::Index,
        }
    }

    /// The path of the view.
    pub const fn path(self) -> &'static str {
        match self {
            Self::Index => "/settings",
            Self::OwnPassword => "/settings/password",
            Self::Users => "/settings/users",
        }
    }
}

/// The last segment of [`filter_path`].
const FILTER_SEGMENT: &str = "filter";

/// The camera id of the page with the false-alarm filter of a camera, `/cameras/<id>/filter` (task #912), or `None` for any
/// other path. The same rules as [`fullscreen_camera`]; the page says so if no camera has the id.
pub fn filter_camera(path: &str) -> Option<&str> {
    let (id, last) = path.strip_prefix("/cameras/")?.split_once('/')?;
    (last == FILTER_SEGMENT && is_valid_segment(id)).then_some(id)
}

/// The path of the page with the false-alarm filter of camera `id`, or `None` when `id` is not a valid path segment.
pub fn filter_path(id: &str) -> Option<String> {
    is_valid_segment(id).then(|| format!("{}/{id}/{FILTER_SEGMENT}", Section::Cameras.path()))
}

/// The query key that carries the recorded playback time of the full-screen view (task #309).
pub const PLAYBACK_KEY: &str = "t";

/// The time of recorded playback in the query string of a full-screen address, `t=<UTC Unix ms>` (task #309), or `None`
/// when the view is live. `search` is the query with or without its leading `?`. It is exactly one `t` parameter whose
/// value is canonical decimal digits (no sign, no leading zero, no fraction) inside the accepted wall-clock range
/// (`timeline::MIN_WALL_MS`..`timeline::MAX_WALL_MS`); anything else (another key, a repeated `t`, an empty value, an
/// escape) is not a playback time and the address shows the live view.
pub fn playback_time(search: &str) -> Option<i64> {
    let query = search.strip_prefix('?').unwrap_or(search);
    let value = query.strip_prefix(PLAYBACK_KEY)?.strip_prefix('=')?;
    // Canonical decimal: digits only (an empty value, or one too long for an `i64`, does not parse) and no leading zero.
    let canonical = value.bytes().all(|b| b.is_ascii_digit()) && !value.starts_with('0');
    let ms: i64 = value.parse().ok().filter(|_| canonical)?;
    (crate::timeline::MIN_WALL_MS..crate::timeline::MAX_WALL_MS)
        .contains(&ms)
        .then_some(ms)
}

/// The address of the recorded view of camera `id` at `ms` (`/live/<id>?t=<ms>`), or `None` when `id` is not a valid
/// path segment or `ms` is not a time [`playback_time`] reads back.
pub fn playback_path(id: &str, ms: i64) -> Option<String> {
    let path = format!("{}?{PLAYBACK_KEY}={ms}", fullscreen_path(id)?);
    let (_, query) = path.split_once('?')?;
    playback_time(query).map(|_| path)
}

/// Decodes percent escapes the way JavaScript's `decodeURI` does: every `%XX` except one that stands for a reserved
/// character (`; / ? : @ & = + $ , #`), which stays as written; an escape sequence that is not valid UTF-8 (or a `%`
/// not followed by two hex digits) leaves the whole text unchanged, as `decodeURI` would throw and the router then
/// keeps the text.
fn decode_uri(text: &str) -> String {
    const RESERVED: &[u8] = b";/?:@&=+$,#";
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        if b != b'%' {
            out.push(b);
            i = i.saturating_add(1);
            continue;
        }
        let hex = bytes.get(i.saturating_add(1)..i.saturating_add(3));
        let value = hex
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        let (Some(value), Some(hex)) = (value, hex) else {
            return text.to_owned();
        };
        if RESERVED.contains(&value) {
            out.push(b'%');
            out.extend_from_slice(hex);
        } else {
            out.push(value);
        }
        i = i.saturating_add(3);
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_owned())
}

/// Whether two full paths (`pathname + search + hash`) name the same address. The router keeps and pushes the path
/// after `decodeURI` while the address bar reports it encoded, so both sides are compared decoded (#534).
pub fn same_address(a: &str, b: &str) -> bool {
    a == b || decode_uri(a) == decode_uri(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn route_file_roots() -> Vec<String> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../wardenlens-api/ui-routes.txt");
        let text = std::fs::read_to_string(path).expect("ui-routes.txt is committed");
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn playback_time_reads_one_canonical_t_parameter_in_range() {
        let ok: [(&str, i64); 6] = [
            ("t=1768478400000", 1_768_478_400_000),
            ("?t=1768478400000", 1_768_478_400_000),
            ("t=946684800000", 946_684_800_000),
            ("t=4102444799999", 4_102_444_799_999),
            ("?t=1768478400001", 1_768_478_400_001),
            ("t=1000000000000", 1_000_000_000_000),
        ];
        for (search, want) in ok {
            assert_eq!(playback_time(search), Some(want), "{search}");
        }
        let bad = [
            "",
            "?",
            "t",
            "t=",
            "?t=",
            "t=abc",
            "t=12abc",
            "t=-1768478400000",
            "t=+1768478400000",
            "t=1768478400000.5",
            "t=1.768478400000e12",
            "t=0x1",
            "t=01768478400000",
            "t=0946684800000",
            "t=00000000000000000000001768478400000",
            "t=0",
            "t=946684799999",
            "t=4102444800000",
            "t=9223372036854775807",
            "t=99999999999999999999",
            "t=17684784000000",
            "t=%31768478400000",
            "t=1768478400000&t=1768478400001",
            "t=1768478400000&x=1",
            "x=1&t=1768478400000",
            "t=1768478400000&",
            "tt=1768478400000",
            "T=1768478400000",
            "t =1768478400000",
            "t=1768478400000 ",
            "t=\u{665}",
            "??t=1768478400000",
            "#t=1768478400000",
        ];
        for search in bad {
            assert_eq!(playback_time(search), None, "{search:?}");
        }
    }

    #[test]
    fn playback_paths_round_trip_and_refuse_what_cannot_be_read_back() {
        let at = 1_768_478_400_000;
        let path = playback_path("cam-1", at).expect("a path");
        assert_eq!(path, "/live/cam-1?t=1768478400000");
        let (pathname, query) = path.split_once('?').expect("a query");
        assert_eq!(fullscreen_camera(pathname), Some("cam-1"));
        assert_eq!(playback_time(query), Some(at));
        assert_eq!(
            playback_path("cam/1", at),
            None,
            "an id that is not a segment"
        );
        assert_eq!(playback_path("", at), None);
        assert_eq!(playback_path("cam-1", 0), None, "a time out of range");
        assert_eq!(playback_path("cam-1", -5), None);
        assert_eq!(playback_path("cam-1", i64::MAX), None);
        // The query never changes what `resolve` and `fullscreen_camera` see: they take the pathname only.
        assert_eq!(resolve(pathname), Route::Section(Section::Live));
    }

    #[test]
    fn same_address_compares_the_full_path_in_the_encoding_the_router_uses() {
        let table: [(&str, &str, bool); 12] = [
            ("/live", "/live", true),
            ("/live", "/recent", false),
            // The query and the hash are part of the address.
            ("/recordings?camera=x", "/recordings", false),
            ("/recordings?camera=x", "/recordings?camera=x", true),
            ("/recordings#a", "/recordings#b", false),
            ("/recordings#a", "/recordings#a", true),
            // decodeURI: a `%25` and a unicode escape decode, so the encoded and decoded forms are the same address.
            ("/a%25b", "/a%b", true),
            ("/caf%C3%A9", "/caf\u{e9}", true),
            // A reserved character stays escaped, so `%2F` is not `/`.
            ("/a%2Fb", "/a/b", false),
            ("/a%2Fb", "/a%2Fb", true),
            // Malformed escapes never match something else.
            ("/a%zz", "/a", false),
            ("/%C3", "/", false),
        ];
        for (a, b, want) in table {
            assert_eq!(same_address(a, b), want, "{a} vs {b}");
            assert_eq!(same_address(b, a), want, "{b} vs {a}");
        }
    }

    #[test]
    fn every_section_has_a_route_and_a_label() {
        assert_eq!(Section::ALL.len(), 5);
        for section in Section::ALL {
            assert_eq!(resolve(section.path()), Route::Section(section));
            assert_eq!(section.path(), format!("/{}", section.root()));
            assert_ne!(section.label(), "");
        }
    }

    #[test]
    fn the_landing_page_is_live() {
        assert_eq!(resolve("/"), Route::Section(Section::Live));
    }

    #[test]
    fn unknown_paths_render_not_found() {
        for path in [
            "",
            "x",
            "/nope",
            "/Live",
            "/live/",
            "/live//a",
            "//live",
            "/live/a/b/c",
            "/api",
            "/assets",
            "/login/",
            "/login/a",
            "/Login",
            "/live/%2e",
            "/live/a%2Fb",
            "/live/a\\b",
            "/live/.",
            "/live/..",
            "/live/a/..",
            "/live/\0",
            "/index.html",
            "/live ",
            "/live?x=1",
        ] {
            assert_eq!(resolve(path), Route::NotFound, "{path:?}");
        }
        let long = "a".repeat(65);
        assert_eq!(resolve(&format!("/live/{long}")), Route::NotFound);
    }

    #[test]
    fn detail_segments_are_accepted_up_to_two() {
        let ok64 = "a".repeat(64);
        for path in [
            "/live/reolink-1",
            "/archive/reolink-1/2026-11-29T10:00:00+02:00",
            "/cameras/a.b_c~d",
            &format!("/live/{ok64}"),
        ] {
            assert!(matches!(resolve(path), Route::Section(_)), "{path:?}");
        }
    }

    #[test]
    fn segment_table() {
        for bad in [
            "", ".", "..", "%2e", "%2E", "%2e%2e", ".%2e", "%2e.", "a/b", "a%2Fb", "a\\b", "a\0b",
        ] {
            assert!(!is_valid_segment(bad), "{bad:?}");
        }
        assert!(!is_valid_segment(&"a".repeat(65)));
        assert!(is_valid_segment("reolink-1"));
        assert!(is_valid_segment("2026-11-29T10:00:00+02:00"));
    }

    #[test]
    fn section_roots_and_reserved_roots_equal_the_shared_route_file() {
        let mut ours: Vec<String> = Section::ALL
            .iter()
            .map(|s| s.root().to_owned())
            .chain(RESERVED_ROOTS.iter().map(|s| (*s).to_owned()))
            .chain([LOGIN_ROOT.to_owned()])
            .collect();
        ours.sort();
        assert_eq!(ours, route_file_roots());
    }

    #[test]
    fn login_is_its_own_route_and_equals_its_path() {
        assert_eq!(resolve("/login"), Route::Login);
        assert_eq!(LOGIN_PATH, format!("/{LOGIN_ROOT}"));
    }

    #[test]
    fn reserved_roots_have_no_page_yet() {
        for root in RESERVED_ROOTS {
            assert_eq!(resolve(&format!("/{root}")), Route::NotFound);
        }
    }

    #[test]
    fn the_fullscreen_path_names_one_valid_camera() {
        assert_eq!(fullscreen_camera("/live/cam-a"), Some("cam-a"));
        assert_eq!(fullscreen_camera("/live/a.b_c~d:e+f"), Some("a.b_c~d:e+f"));
        for path in [
            "/live",
            "/live/",
            "/live/a/b",
            "/live/..",
            "/live/.",
            "/live/%2e",
            "/live/a b",
            "/recent/cam-a",
            "/cameras/cam-a",
            "live/cam-a",
            "/Live/cam-a",
            "/live/cam-a/",
            "/live/cam?x=1",
            "",
        ] {
            assert_eq!(fullscreen_camera(path), None, "{path:?}");
        }
        assert_eq!(
            fullscreen_camera(&format!("/live/{}", "a".repeat(64))).map(str::len),
            Some(64)
        );
        assert_eq!(
            fullscreen_camera(&format!("/live/{}", "a".repeat(65))),
            None
        );
    }

    #[test]
    fn the_archive_path_names_one_valid_camera() {
        assert_eq!(archive_camera("/archive/cam-a"), Some("cam-a"));
        let longest = "a".repeat(64);
        assert_eq!(
            archive_camera(&format!("/archive/{longest}")),
            Some(longest.as_str())
        );
        for path in [
            "",
            "/archive",
            "/archive/",
            "/archive/a/b",
            "/archive/..",
            "/archive/%2e",
            "/archive/cam%2Da",
            "/archive/cam%252Da",
            "/archive/a b",
            "/archive/cam-a/",
            "/archive/cam?x=1",
            "/live/cam-a",
            "archive/cam-a",
            "/Archive/cam-a",
            &format!("/archive/{}", "a".repeat(65)),
        ] {
            assert_eq!(archive_camera(path), None, "{path:?}");
        }
    }

    #[test]
    fn the_filter_path_names_one_valid_camera_and_round_trips() {
        assert_eq!(
            filter_path("cam-a").as_deref(),
            Some("/cameras/cam-a/filter")
        );
        for id in ["cam-a", "filter", "a.b_c~d:e+f", &"a".repeat(64)] {
            let path = filter_path(id).expect("valid");
            assert_eq!(filter_camera(&path), Some(id));
            assert_eq!(resolve(&path), Route::Section(Section::Cameras));
        }
        for id in ["", "..", "a/b", "a b", "%2e", "a?t=1", &"a".repeat(65)] {
            assert_eq!(filter_path(id), None, "{id:?}");
        }
        for path in [
            "",
            "/cameras",
            "/cameras/",
            "/cameras/cam-a",
            "/cameras/filter",
            "/cameras/cam-a/",
            "/cameras/cam-a/filter/",
            "/cameras/cam-a/filter/x",
            "/cameras/cam-a/Filter",
            "/cameras/cam-a/filters",
            "/cameras//filter",
            "/cameras/../filter",
            "/cameras/a b/filter",
            "/live/cam-a/filter",
            "cameras/cam-a/filter",
        ] {
            assert_eq!(filter_camera(path), None, "{path:?}");
        }
    }

    #[test]
    fn the_archive_path_round_trips_and_resolves_to_the_archive_section() {
        assert_eq!(archive_path("cam-a").as_deref(), Some("/archive/cam-a"));
        for id in ["cam-a", "a.b", "x~y"] {
            let path = archive_path(id).expect("valid");
            assert_eq!(archive_camera(&path), Some(id));
            assert_eq!(resolve(&path), Route::Section(Section::Archive));
        }
        for id in ["", "..", "a/b", "a b", "%2e", "a?t=1"] {
            assert_eq!(archive_path(id), None, "{id:?}");
        }
    }

    #[test]
    fn the_fullscreen_path_round_trips_and_resolves_to_the_live_section() {
        for id in ["cam-a", "a.b", "x~y"] {
            let path = fullscreen_path(id).expect("valid");
            assert_eq!(fullscreen_camera(&path), Some(id));
            assert_eq!(resolve(&path), Route::Section(Section::Live));
        }
        for id in ["", "..", "a/b", "a b", "%2e"] {
            assert_eq!(fullscreen_path(id), None, "{id:?}");
        }
    }

    /// Every page under Settings is a route of the section, and an address that names none shows the settings.
    #[test]
    fn a_settings_path_names_its_view() {
        for view in [
            SettingsView::Index,
            SettingsView::OwnPassword,
            SettingsView::Users,
        ] {
            assert_eq!(SettingsView::of(view.path()), view);
            assert_eq!(resolve(view.path()), Route::Section(Section::Settings));
        }
        for path in [
            "/settings/other",
            "/settings/password/x",
            "/settings/users/1",
            "/settings/Password",
            "/live/password",
            "/",
        ] {
            assert_eq!(SettingsView::of(path), SettingsView::Index, "{path}");
        }
    }
}
