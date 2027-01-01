//! Tests of the pure half of the Settings page. Synthetic figures only.

use super::*;

/// 2026-01-15T12:00:00Z.
const NOW: i64 = 1_768_478_400_000;
const HOUR: i64 = 3_600_000;

fn tier() -> TierDto {
    TierDto {
        segments: 1_234_567,
        free_bytes: Some(1_979_120_929_996),
        free_percent: Some(49),
        total_bytes: Some(4_000_000_000_000),
        min_free_percent: Some(10),
        below_floor: Some(false),
        newest_segment: Some(NOW - 60_000),
        oldest_segment: Some(NOW - 50 * HOUR),
    }
}

/// A tier the server has not measured.
fn unmeasured() -> TierDto {
    TierDto {
        segments: 0,
        free_bytes: None,
        free_percent: None,
        total_bytes: None,
        min_free_percent: None,
        below_floor: None,
        newest_segment: None,
        oldest_segment: None,
    }
}

fn archive(t: &TierDto, state: ArchiveState, cause: Option<UnavailableCause>) -> ArchiveDto {
    ArchiveDto {
        segments: t.segments,
        free_bytes: t.free_bytes,
        free_percent: t.free_percent,
        total_bytes: t.total_bytes,
        min_free_percent: t.min_free_percent,
        below_floor: t.below_floor,
        newest_segment: t.newest_segment,
        oldest_segment: t.oldest_segment,
        state,
        unavailable_cause: cause,
    }
}

fn storage() -> StorageDto {
    StorageDto {
        hot: tier(),
        archive: archive(&tier(), ArchiveState::Available, None),
        unverified_total: 0,
        quarantined_total: 1_000,
        floor_breaches_total: 2,
        last_tick: Some(NOW - 30_000),
        last_error: None,
    }
}

/// What the server answers before its first check.
fn unchecked() -> StorageDto {
    StorageDto {
        hot: unmeasured(),
        archive: archive(
            &unmeasured(),
            ArchiveState::Unavailable,
            Some(UnavailableCause::Other),
        ),
        unverified_total: 0,
        quarantined_total: 0,
        floor_breaches_total: 0,
        last_tick: None,
        last_error: None,
    }
}

fn values(group: &Group) -> Vec<(&'static str, &str)> {
    group
        .facts
        .iter()
        .map(|f| (f.label, f.value.as_str()))
        .collect()
}

fn value(group: &Group, label: &str) -> String {
    group
        .facts
        .iter()
        .find(|f| f.label == label)
        .map_or_else(|| format!("no line {label}"), |f| f.value.clone())
}

#[test]
fn a_measured_tier_shows_every_figure_of_the_answer() {
    let groups = storage_groups(&storage(), NOW);
    let tier = [
        ("Capacity", "3.6 TiB (4,000,000,000,000 bytes)"),
        ("Used", "1.8 TiB (2,020,879,070,004 bytes)"),
        ("Free", "1.7 TiB (1,979,120,929,996 bytes)"),
        ("Free, percent", "49%"),
        ("Must stay free", "10%"),
        ("Free space check", "Enough"),
        ("Recorded segments", "1,234,567"),
        ("Oldest recording", "2026-01-13 10:00:00 UTC (2 d ago)"),
        ("Newest recording", "2026-01-15 11:59:00 UTC (1 min ago)"),
    ];
    assert_eq!(groups[0].title, "Main storage");
    assert_eq!(values(&groups[0]), tier);
    assert_eq!(groups[1].title, "Archive storage");
    let mut with_state = vec![("State", "Available")];
    with_state.extend(tier);
    assert_eq!(values(&groups[1]), with_state);
    assert_eq!(
        values(&groups[2]),
        [
            (
                "Shown as of",
                "2026-01-15 12:00:00 UTC. Reload the page to update."
            ),
            ("Last check", "2026-01-15 11:59:30 UTC (under a minute ago)"),
            ("Result", "Succeeded"),
            ("Found too little free space", "2 since the service started"),
            ("Files put in quarantine", "1,000 since the service started"),
            (
                "Segments left alone, state unclear",
                "0 since the service started"
            ),
        ]
    );
}

#[test]
fn nothing_is_shown_as_zero_before_the_first_check() {
    let groups = storage_groups(&unchecked(), NOW);
    for group in &groups[..2] {
        for fact in &group.facts {
            assert_eq!(fact.value, NOT_KNOWN, "{}: {}", group.title, fact.label);
        }
    }
    assert_eq!(value(&groups[2], "Last check"), "Not checked yet");
    assert_eq!(value(&groups[2], "Result"), NOT_KNOWN);
}

#[test]
fn a_zero_count_is_a_fact_only_after_a_check_that_succeeded() {
    let mut s = unchecked();
    s.last_tick = Some(NOW);
    let main = |s: &StorageDto| storage_groups(s, NOW).remove(0);
    assert_eq!(value(&main(&s), "Recorded segments"), "0");
    assert_eq!(value(&main(&s), "Oldest recording"), "No recordings here");
    assert_eq!(value(&main(&s), "Capacity"), NOT_KNOWN);
    s.last_error = Some(TickError::Index);
    assert_eq!(value(&main(&s), "Recorded segments"), NOT_KNOWN);
    assert_eq!(value(&main(&s), "Oldest recording"), NOT_KNOWN);
    // Rows an earlier check read stay shown when a later one fails.
    s.hot.segments = 3;
    assert_eq!(value(&main(&s), "Recorded segments"), "3");
    assert_eq!(value(&main(&s), "Oldest recording"), NOT_KNOWN);
}

#[test]
fn impossible_figures_are_not_known() {
    let mut s = storage();
    s.hot.total_bytes = Some(1);
    s.hot.free_bytes = Some(2);
    s.hot.oldest_segment = Some(i64::MIN);
    s.hot.newest_segment = Some(i64::MAX);
    s.last_tick = Some(i64::MAX);
    let groups = storage_groups(&s, NOW);
    assert_eq!(value(&groups[0], "Used"), NOT_KNOWN);
    assert_eq!(value(&groups[0], "Oldest recording"), NOT_KNOWN);
    assert_eq!(value(&groups[0], "Newest recording"), NOT_KNOWN);
    assert_eq!(value(&groups[2], "Last check"), NOT_KNOWN);
}

#[test]
fn a_tier_below_its_floor_says_so() {
    let mut s = storage();
    s.hot.below_floor = Some(true);
    let groups = storage_groups(&s, NOW);
    assert_eq!(
        value(&groups[0], "Free space check"),
        "Below what must be kept free"
    );
    assert_eq!(value(&groups[1], "Free space check"), "Enough");
}

#[test]
fn every_archive_state_and_cause_has_its_own_text() {
    use UnavailableCause::{
        Missing, MoveFailures, NoMarker, Other, ProbeFailed, ReadOnly, SameFilesystem, Unusable,
    };
    let text = |state, cause, checked: bool| {
        let mut s = storage();
        s.archive = archive(&tier(), state, cause);
        if !checked {
            s.last_tick = None;
        }
        value(&storage_groups(&s, NOW)[1], "State")
    };
    let mut seen = vec![
        text(ArchiveState::Available, None, true),
        text(ArchiveState::Full, None, true),
    ];
    assert_eq!(seen, ["Available", "Full: it cannot take more recordings"]);
    for cause in [
        Missing,
        SameFilesystem,
        ReadOnly,
        NoMarker,
        MoveFailures,
        Unusable,
        ProbeFailed,
        Other,
    ] {
        let shown = text(ArchiveState::Unavailable, Some(cause), true);
        assert!(shown.starts_with("Unavailable: "), "{shown}");
        assert!(!seen.contains(&shown), "{cause:?} repeats {shown}");
        // The start-up check can find a cause before the first regular one; only "other" then means "not looked yet".
        let early = text(ArchiveState::Unavailable, Some(cause), false);
        if cause == Other {
            assert_eq!(early, NOT_KNOWN);
        } else {
            assert_eq!(early, shown);
        }
        seen.push(shown);
    }
    assert_eq!(text(ArchiveState::Available, None, false), "Available");
    assert_eq!(text(ArchiveState::Unavailable, None, false), NOT_KNOWN);
}

#[test]
fn every_check_failure_has_its_own_text() {
    let mut seen = vec!["Succeeded".to_owned()];
    for error in [
        TickError::HotVolume,
        TickError::Index,
        TickError::Plan,
        TickError::Other,
    ] {
        let mut s = storage();
        s.last_error = Some(error);
        let shown = value(&storage_groups(&s, NOW)[2], "Result");
        assert!(shown.starts_with("Failed: "), "{shown}");
        assert!(!seen.contains(&shown), "{shown}");
        seen.push(shown);
    }
}

#[test]
fn sizes_are_cut_not_rounded_and_carry_the_exact_bytes() {
    for (bytes, text) in [
        (0, "0 bytes"),
        (1, "1 byte"),
        (2, "2 bytes"),
        (999, "999 bytes"),
        (1_023, "1,023 bytes"),
        (1_024, "1.0 KiB (1,024 bytes)"),
        (1_048_575, "1023.9 KiB (1,048,575 bytes)"),
        (1_048_576, "1.0 MiB (1,048,576 bytes)"),
        (2_147_483_647, "1.9 GiB (2,147,483,647 bytes)"),
        (1 << 40, "1.0 TiB (1,099,511,627,776 bytes)"),
        (1 << 50, "1.0 PiB (1,125,899,906,842,624 bytes)"),
        (u64::MAX, "15.9 EiB (18,446,744,073,709,551,615 bytes)"),
    ] {
        assert_eq!(size_text(bytes), text);
    }
}

#[test]
fn the_service_lines_follow_the_health_answer() {
    let shown = |status: &str, remote| {
        let facts = service_facts(&Health {
            status: status.to_owned(),
            remote,
        });
        (facts[0].value.clone(), facts[1].value.clone())
    };
    let mut seen = Vec::new();
    for (remote, start) in [
        (RemoteState::NotConfigured, "Off"),
        (RemoteState::Up, "Connected"),
        (RemoteState::LoginRequired, "Waiting: "),
        (RemoteState::Down, "Not connected: "),
        (RemoteState::Unknown, NOT_KNOWN),
    ] {
        let (service, text) = shown("ok", remote);
        assert_eq!(service, "Running");
        assert!(text.starts_with(start), "{text}");
        assert!(!seen.contains(&text), "{text}");
        seen.push(text);
    }
    assert_eq!(shown("starting", RemoteState::Up).0, NOT_KNOWN);
    assert_eq!(bundle_fact(Some("0123abcd".to_owned())).value, "0123abcd");
    assert_eq!(bundle_fact(None).value, NOT_KNOWN);
}

#[test]
fn the_page_is_ready_when_every_section_has_its_answer() {
    let all = [Load::Loading, Load::Ready, Load::Failed];
    for a in all {
        for b in all {
            for c in all {
                let waiting = a == Load::Loading || b == Load::Loading || c == Load::Loading;
                assert_eq!(
                    page_load([a, b, c]) == Load::Ready,
                    !waiting,
                    "{a:?} {b:?} {c:?}"
                );
            }
        }
    }
}

#[test]
fn ids_are_unique_and_only_the_sections_that_wait_say_not_available() {
    let mut ids: Vec<String> = Part::ALL.iter().map(|p| p.id().to_owned()).collect();
    ids.extend(Field::ALL.map(input_id));
    ids.extend(
        [
            hooks::PAGE,
            hooks::INDEX,
            hooks::FORM,
            hooks::SAVE,
            hooks::SAVE_STATUS,
            hooks::OWN_PASSWORD,
            hooks::MANAGE_USERS,
        ]
        .map(str::to_owned),
    );
    let total = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), total);
    for part in Part::ALL {
        let waits = matches!(part, Part::Cameras | Part::Accounts);
        // Known from the session, so nothing is read that could fail.
        let known = matches!(part, Part::OwnAccount | Part::Users);
        assert_eq!(part.not_available().is_some(), waits, "{part:?}");
        assert_eq!(part.failed().is_empty(), waits || known, "{part:?}");
        if let Some(text) = part.not_available() {
            assert!(text.starts_with("Not available yet."), "{text}");
        }
    }
    assert_eq!(
        [Load::Loading, Load::Ready, Load::Failed].map(state_attribute),
        ["loading", "ready", "error"]
    );
}

/// An admin sees every section; anybody else all but the users.
#[test]
fn only_an_admin_sees_the_section_of_the_users() {
    for part in Part::ALL {
        assert!(part.is_for(true), "{part:?}");
        assert_eq!(part.is_for(false), part != Part::Users, "{part:?}");
    }
}
