//! The pure half of the Settings page (task #781): its sections, the element hooks the browser tests drive and what the
//! read-only sections say. A value the server does not give is said to be unknown, never shown as 0.

use crate::api::types::{
    ArchiveDto, ArchiveState, Health, RemoteState, StorageDto, TickError, TierDto, UnavailableCause,
};
use crate::preferences::Field;
use crate::recent::start_text;
use crate::tiles::{Load, offline_duration};
use crate::timeline::rfc3339;

/// Element ids and `data-` hooks of the Settings page that browser tests drive. A rename is a breaking change for those tests.
pub mod hooks {
    /// The page `<section>`.
    pub const PAGE: &str = "settings-page";
    /// The section index.
    pub const INDEX: &str = "settings-index";
    /// The preferences form.
    pub const FORM: &str = "settings-form";
    /// The save button.
    pub const SAVE: &str = "settings-save";
    /// How the latest save went: always present, with `data-save` (`none`, `saving`, `saved` or `failed`).
    pub const SAVE_STATUS: &str = "settings-save-status";
    /// `data-hook` of the retry button of a section, present only while its `data-state` is `error`.
    pub const HOOK_RETRY: &str = "settings-retry";
    /// The link to the page for the own password.
    pub const OWN_PASSWORD: &str = "settings-own-password";
    /// The link to the Users page.
    pub const MANAGE_USERS: &str = "settings-manage-users";
}

/// A section of the page, in the order shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    /// Who is signed in, and the way to another password (#881).
    OwnAccount,
    /// The way to the users, for admins (#880).
    Users,
    /// The user's preferences.
    LiveView,
    /// The storage status, read-only.
    Storage,
    /// The service, remote access and the UI bundle.
    System,
    /// Changes to cameras: waits for the change routes (#322).
    Cameras,
    /// Vendor accounts: waits for the change routes (#322).
    Accounts,
}

impl Part {
    /// Every section, in the order shown.
    pub const ALL: [Self; 7] = [
        Self::OwnAccount,
        Self::Users,
        Self::LiveView,
        Self::Storage,
        Self::System,
        Self::Cameras,
        Self::Accounts,
    ];

    /// Whether the section is shown: the users are for admins.
    #[must_use]
    pub const fn is_for(self, admin: bool) -> bool {
        !matches!(self, Self::Users) || admin
    }

    /// The element id of the section. It carries `data-state`: `loading`, `ready`, `error` or `unavailable`.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::OwnAccount => "settings-own-account",
            Self::Users => "settings-users",
            Self::LiveView => "settings-live-view",
            Self::Storage => "settings-storage",
            Self::System => "settings-system",
            Self::Cameras => "settings-cameras",
            Self::Accounts => "settings-accounts",
        }
    }

    /// The heading, also the text of its link in the index.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::OwnAccount => "Your account",
            Self::Users => "Users",
            Self::LiveView => "Live view",
            Self::Storage => "Recording and storage",
            Self::System => "System",
            Self::Cameras => "Camera changes",
            Self::Accounts => "Vendor accounts",
        }
    }

    /// What a section that this version does not have says instead of its content.
    #[must_use]
    pub const fn not_available(self) -> Option<&'static str> {
        match self {
            Self::OwnAccount | Self::Users | Self::LiveView | Self::Storage | Self::System => None,
            Self::Cameras => Some(
                "Not available yet. Cameras cannot be changed here; the Cameras page lists them.",
            ),
            Self::Accounts => Some("Not available yet. Vendor accounts cannot be set here."),
        }
    }

    /// What the section says when it could not be read.
    #[must_use]
    pub const fn failed(self) -> &'static str {
        match self {
            Self::LiveView => "Could not read your preferences.",
            Self::Storage => "Could not read the storage status.",
            Self::System => "Could not read the service status.",
            Self::OwnAccount | Self::Users | Self::Cameras | Self::Accounts => "",
        }
    }
}

/// The `data-state` of a section that is read from the server.
#[must_use]
pub const fn state_attribute(load: Load) -> &'static str {
    match load {
        Load::Loading => "loading",
        Load::Ready => "ready",
        Load::Failed => "error",
    }
}

/// How far the page is with its first data load: [`Load::Ready`] once every section that reads the server has its answer, well
/// or not (a section that failed shows that itself).
#[must_use]
pub fn page_load(sections: [Load; 3]) -> Load {
    if sections.contains(&Load::Loading) {
        Load::Loading
    } else {
        Load::Ready
    }
}

/// The element id of the input of a preference.
#[must_use]
pub fn input_id(field: Field) -> String {
    format!("settings-{}", field.name())
}

/// The text of a value the server does not give.
pub const NOT_KNOWN: &str = "Not known";

/// One line of a read-only section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fact {
    /// What it is.
    pub label: &'static str,
    /// The value in words; [`NOT_KNOWN`] when there is none.
    pub value: String,
}

fn fact(label: &'static str, value: Option<String>) -> Fact {
    Fact {
        label,
        value: value.unwrap_or_else(|| NOT_KNOWN.to_owned()),
    }
}

/// A titled group of facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// The heading.
    pub title: &'static str,
    /// The lines.
    pub facts: Vec<Fact>,
}

/// `1234567` as `1,234,567`.
pub(crate) fn grouped(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len().saturating_add(digits.len() / 3));
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && digits.len().saturating_sub(at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// A size in the largest binary unit it fills, with the exact number of bytes: `1.8 TiB (1,979,120,929,996 bytes)`. The
/// decimal is cut, not rounded, so free space is never overstated.
#[must_use]
pub fn size_text(bytes: u64) -> String {
    const UNITS: [(u32, &str); 6] = [
        (60, "EiB"),
        (50, "PiB"),
        (40, "TiB"),
        (30, "GiB"),
        (20, "MiB"),
        (10, "KiB"),
    ];
    let unit = if bytes == 1 { "byte" } else { "bytes" };
    let exact = format!("{} {unit}", grouped(bytes));
    let Some((shift, unit)) = UNITS.into_iter().find(|(shift, _)| bytes >> shift > 0) else {
        return exact;
    };
    let tenths = (u128::from(bytes) * 10) >> shift;
    format!("{}.{} {unit} ({exact})", tenths / 10, tenths % 10)
}

/// `2026-01-15 11:57:00 UTC (3 min ago)`; `None` for a time outside the dates the UI can write.
fn time_text(at_ms: i64, now_ms: i64) -> Option<String> {
    rfc3339(at_ms)?;
    Some(format!(
        "{} ({} ago)",
        start_text(at_ms),
        offline_duration(at_ms, now_ms)
    ))
}

/// The groups of the storage section at the time `now_ms`.
#[must_use]
pub fn storage_groups(storage: &StorageDto, now_ms: i64) -> Vec<Group> {
    let mut archive = tier_facts(&storage.archive.tier(), storage, now_ms);
    archive.insert(0, fact("State", archive_text(&storage.archive, storage)));
    vec![
        Group {
            title: "Main storage",
            facts: tier_facts(&storage.hot, storage, now_ms),
        },
        Group {
            title: "Archive storage",
            facts: archive,
        },
        Group {
            title: "Storage checks",
            facts: check_facts(storage, now_ms),
        },
    ]
}

fn tier_facts(tier: &TierDto, storage: &StorageDto, now_ms: i64) -> Vec<Fact> {
    // Before the first check, and when a check failed before any had read the index, the server counts 0 without having
    // looked: that 0 is not a fact.
    let counted =
        tier.segments > 0 || (storage.last_tick.is_some() && storage.last_error.is_none());
    let used = tier
        .total_bytes
        .zip(tier.free_bytes)
        .and_then(|(total, free)| total.checked_sub(free));
    let edge = |at: Option<i64>| match at {
        None if counted && tier.segments == 0 => Some("No recordings here".to_owned()),
        at => at.and_then(|at| time_text(at, now_ms)),
    };
    vec![
        fact("Capacity", tier.total_bytes.map(size_text)),
        fact("Used", used.map(size_text)),
        fact("Free", tier.free_bytes.map(size_text)),
        fact("Free, percent", tier.free_percent.map(percent)),
        fact("Must stay free", tier.min_free_percent.map(percent)),
        fact(
            "Free space check",
            tier.below_floor.map(|below| {
                if below {
                    "Below what must be kept free"
                } else {
                    "Enough"
                }
                .to_owned()
            }),
        ),
        fact("Recorded segments", counted.then(|| grouped(tier.segments))),
        fact("Oldest recording", edge(tier.oldest_segment)),
        fact("Newest recording", edge(tier.newest_segment)),
    ]
}

fn percent(value: u32) -> String {
    format!("{value}%")
}

fn archive_text(archive: &ArchiveDto, storage: &StorageDto) -> Option<String> {
    let cause = match (archive.state, archive.unavailable_cause) {
        (ArchiveState::Available, _) => return Some("Available".to_owned()),
        (ArchiveState::Full, _) => {
            return Some("Full: it cannot take more recordings".to_owned());
        }
        // What the server says before it has looked at the archive.
        (ArchiveState::Unavailable, None | Some(UnavailableCause::Other))
            if storage.last_tick.is_none() =>
        {
            return None;
        }
        (ArchiveState::Unavailable, cause) => cause,
    };
    let why = match cause {
        Some(UnavailableCause::Missing) => "its folder is missing or cannot be opened",
        Some(UnavailableCause::SameFilesystem) => {
            "it is on the disk of the main storage (is its own disk mounted?)"
        }
        Some(UnavailableCause::ReadOnly) => "it is mounted read-only",
        Some(UnavailableCause::NoMarker) => "its marker file is missing",
        Some(UnavailableCause::MoveFailures) => "moving recordings to it kept failing",
        Some(UnavailableCause::Unusable) => "its disk reports an impossible size",
        Some(UnavailableCause::ProbeFailed) => "it could not be checked",
        Some(UnavailableCause::Other) | None => "the server names no cause",
    };
    Some(format!("Unavailable: {why}"))
}

fn check_facts(storage: &StorageDto, now_ms: i64) -> Vec<Fact> {
    let last = match storage.last_tick {
        None => Some("Not checked yet".to_owned()),
        Some(at) => time_text(at, now_ms),
    };
    let result = match (storage.last_error, storage.last_tick) {
        (Some(TickError::HotVolume), _) => {
            Some("Failed: the main storage could not be read".to_owned())
        }
        (Some(TickError::Index), _) => {
            Some("Failed: the recording index could not be read".to_owned())
        }
        (Some(TickError::Plan), _) => {
            Some("Failed: no clean-up plan fits the current state".to_owned())
        }
        (Some(TickError::Other), _) => Some("Failed: the server names no cause".to_owned()),
        (None, Some(_)) => Some("Succeeded".to_owned()),
        (None, None) => None,
    };
    let since_start = |count: u64| Some(format!("{} since the service started", grouped(count)));
    vec![
        // The ages above are counted from here and do not move while the page is open.
        fact(
            "Shown as of",
            rfc3339(now_ms).map(|_| format!("{}. Reload the page to update.", start_text(now_ms))),
        ),
        fact("Last check", last),
        fact("Result", result),
        fact(
            "Found too little free space",
            since_start(storage.floor_breaches_total),
        ),
        fact(
            "Files put in quarantine",
            since_start(storage.quarantined_total),
        ),
        fact(
            "Segments left alone, state unclear",
            since_start(storage.unverified_total),
        ),
    ]
}

/// The lines about the service.
#[must_use]
pub fn service_facts(health: &Health) -> Vec<Fact> {
    let remote = match health.remote {
        RemoteState::NotConfigured => Some("Off"),
        RemoteState::Up => Some("Connected"),
        RemoteState::LoginRequired => {
            Some("Waiting: Tailscale on the server needs a sign-in or an approval")
        }
        RemoteState::Down => Some("Not connected: Tailscale on the server is not running"),
        RemoteState::Unknown => None,
    };
    vec![
        fact(
            "Service",
            (health.status == "ok").then(|| "Running".to_owned()),
        ),
        fact("Remote access", remote.map(str::to_owned)),
    ]
}

/// The line about the UI bundle, which does not wait for the service's answer.
#[must_use]
pub fn bundle_fact(ui_bundle: Option<String>) -> Fact {
    fact("Web interface bundle", ui_bundle)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "settings_tests.rs"]
mod tests;
