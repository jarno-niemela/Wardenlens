//! Tests of the audit record, the default mode and the `ModeStore` contract over the fake (#348).

use super::*;
use crate::config::bind::BindClass;
use crate::mode::{EgressPurpose, plan_change};
use crate::token_store::TokenId;
use crate::user::UserId;
use Mode as M;

const CLI: Actor = Actor::Cli { uid: 1000 };

fn at(offset: i64) -> UnixMs {
    UnixMs::new(1_700_000_000_000_i64.saturating_add(offset)).unwrap()
}

fn record(from: Mode, to: Mode, offset: i64) -> ModeChangeRecord {
    plan_change(from, to, M::Full, to.as_str())
        .unwrap()
        .into_record(at(offset), CLI)
}

/// A store with `count` changes, privacy to agents and back, at offsets 0, 1, 2 and so on.
fn store_with(count: usize) -> MemoryModeStore {
    let store = MemoryModeStore::default();
    let steps = [(M::Privacy, M::Agents), (M::Agents, M::Privacy)];
    for (offset, (from, to)) in (0_i64..).zip(steps.into_iter().cycle().take(count)) {
        store.apply(&record(from, to, offset)).unwrap();
    }
    store
}

#[test]
fn a_fresh_store_has_no_mode_and_defaults_to_privacy() {
    let store = MemoryModeStore::default();
    assert_eq!(store.effective(), Ok(None));
    assert_eq!(effective_or_default(&store), Ok(M::Privacy));
    assert_eq!(store.history(10), Ok(Vec::new()));
}

#[test]
fn a_stored_mode_is_not_replaced_by_the_default() {
    for to in [M::Agents, M::Backup, M::Full] {
        let store = MemoryModeStore::default();
        store.apply(&record(M::Privacy, to, 0)).unwrap();
        assert_eq!(effective_or_default(&store), Ok(to));
    }
}

#[test]
fn apply_sets_the_mode_and_appends_the_same_record() {
    let store = MemoryModeStore::default();
    let up = record(M::Privacy, M::Full, 0);
    let down = record(M::Full, M::Agents, 1);
    store.apply(&up).unwrap();
    store.apply(&down).unwrap();
    assert_eq!(store.effective(), Ok(Some(M::Agents)));
    assert_eq!(store.history(10), Ok(vec![down, up]));
}

#[test]
fn a_change_planned_on_an_outdated_mode_is_stale_and_writes_nothing() {
    let store = MemoryModeStore::default();
    let raise = record(M::Privacy, M::Agents, 0);
    let late = record(M::Privacy, M::Full, 1);
    store.apply(&raise).unwrap();
    assert_eq!(store.apply(&late), Err(ModeStoreError::Stale));
    assert_eq!(store.effective(), Ok(Some(M::Agents)));
    assert_eq!(store.history(10), Ok(vec![raise]));
}

#[test]
fn a_fresh_store_accepts_only_a_change_from_the_default() {
    let store = MemoryModeStore::default();
    let foreign = record(M::Full, M::Agents, 0);
    assert_eq!(store.apply(&foreign), Err(ModeStoreError::Stale));
    assert_eq!(store.effective(), Ok(None));
    assert_eq!(store.apply(&record(M::Privacy, M::Agents, 1)), Ok(()));
}

#[test]
fn a_store_failure_reaches_every_caller_and_never_becomes_a_mode() {
    let table = [
        (ModeStoreError::Busy, "mode store busy"),
        (ModeStoreError::Unavailable, "mode store unavailable"),
        (ModeStoreError::Corrupt, "stored operating mode is corrupt"),
        (
            ModeStoreError::Stale,
            "the operating mode changed meanwhile: read it again and repeat the change",
        ),
    ];
    for (error, message) in table {
        let store = MemoryModeStore::default();
        store.set_failure(Some(error));
        assert_eq!(store.effective(), Err(error));
        assert_eq!(effective_or_default(&store), Err(error));
        assert_eq!(store.history(1), Err(error));
        assert_eq!(store.apply(&record(M::Privacy, M::Agents, 0)), Err(error));
        store.set_failure(None);
        assert_eq!(store.effective(), Ok(None), "a failed apply wrote a mode");
        assert_eq!(store.history(1), Ok(Vec::new()));
        assert_eq!(error.to_string(), message);
    }
}

#[test]
fn history_returns_the_newest_records_up_to_the_limit() {
    let store = store_with(5);
    let offsets = |limit| -> Vec<i64> {
        let rows = store.history(limit).unwrap();
        rows.iter()
            .map(|r| r.at.as_i64() - at(0).as_i64())
            .collect()
    };
    assert_eq!(offsets(0), []);
    assert_eq!(offsets(1), [4]);
    assert_eq!(offsets(3), [4, 3, 2]);
    assert_eq!(offsets(5), [4, 3, 2, 1, 0]);
    assert_eq!(offsets(6), [4, 3, 2, 1, 0]);
}

#[test]
fn history_never_returns_more_than_one_hundred_records() {
    assert_eq!(MODE_HISTORY_MAX, 100);
    let store = store_with(103);
    for (limit, want) in [(99, 99), (100, 100), (101, 100), (usize::MAX, 100)] {
        let rows = store.history(limit).unwrap();
        assert_eq!(rows.len(), want, "limit {limit}");
        assert_eq!(rows[0].at, at(102), "limit {limit}");
    }
}

#[test]
fn clones_of_the_fake_share_one_state() {
    let store = MemoryModeStore::default();
    store
        .clone()
        .apply(&record(M::Privacy, M::Backup, 0))
        .unwrap();
    assert_eq!(store.effective(), Ok(Some(M::Backup)));
}

#[test]
fn a_record_keeps_every_field_of_the_change() {
    let change = plan_change(M::Agents, M::Privacy, M::Agents, "privacy").unwrap();
    let disabled = change.disabled.clone();
    assert_eq!(disabled.len(), 4);
    let actor = Actor::Api(PrincipalKey::User(UserId::new(7).unwrap()));
    assert_eq!(
        change.into_record(at(9), actor),
        ModeChangeRecord {
            at: at(9),
            from: M::Agents,
            to: M::Privacy,
            actor,
            disabled,
        }
    );
}

/// The whole `Debug` output is pinned: a field that carried a name or a token would show here.
#[test]
fn a_record_names_its_actor_by_id_only() {
    let token = TokenId::parse("abcdefg2").unwrap();
    let actors = [
        (CLI, "Cli { uid: 1000 }"),
        (
            Actor::Api(PrincipalKey::User(UserId::new(7).unwrap())),
            "Api(User(UserId(7)))",
        ),
        (
            Actor::Api(PrincipalKey::Token(token)),
            "Api(Token(TokenId(abcdefg2)))",
        ),
        (Actor::ConfigCeiling, "ConfigCeiling"),
    ];
    for (actor, shown) in actors {
        let row = ModeChangeRecord {
            at: at(0),
            from: M::Full,
            to: M::Backup,
            actor,
            disabled: vec![EgressPair {
                purpose: EgressPurpose::Camera,
                class: BindClass::Public,
            }],
        };
        assert_eq!(
            format!("{row:?}"),
            format!(
                "ModeChangeRecord {{ at: UnixMs(1700000000000), from: Full, to: Backup, actor: {shown}, \
                 disabled: [EgressPair {{ purpose: Camera, class: Public }}] }}"
            )
        );
    }
}
