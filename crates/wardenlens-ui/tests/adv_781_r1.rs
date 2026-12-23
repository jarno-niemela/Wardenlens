//! Adversarial tests for task #781 (the Settings page), round 1. Host only, public API. Synthetic figures only.

#![cfg(not(target_arch = "wasm32"))]

use proptest::prelude::*;
use wardenlens_ui::api::types::Preferences;
use wardenlens_ui::preferences::{Field, Form, ReadTicket, Shared};

fn prefs(grid_max: u32, recap_speed: u32) -> Preferences {
    Preferences {
        grid_max,
        recap_speed,
        recent_motion_minutes: 10,
        tile_min_height: 180,
        tile_min_width: 320,
    }
}

/// The user saves 6 over 8 and, before the answer, types the 8 back. The page then says "Saved, without the changes you made
/// since. Save again to keep them.", so the 8 must still be there to save.
#[test]
fn a_value_typed_back_while_its_save_is_on_its_way_stays_typed() {
    let mut form = Form::default();
    form.rebase(&prefs(8, 2));
    form.edit(Field::GridMax, "6".to_owned());
    let sent = form.values().expect("valid");
    form.edit(Field::GridMax, "8".to_owned());
    // The order of `PreferencesOwner::save`: the outcome first, then the effect that follows the saved values.
    form.save_ended(&sent, Ok(()));
    assert!(form.status(false).text.contains("Save again to keep them"));
    form.rebase(&sent);
    assert_eq!(form.text(Field::GridMax), "8", "the user's latest typing");
}

/// What one browser does with the preferences, against a server that applies a save at once when it receives it.
#[derive(Debug, Clone, Copy)]
enum Step {
    StartRead,
    /// The server answers the oldest read it has not looked at yet, with what it has now.
    ServeRead,
    /// The answer of one served read arrives, in any order.
    ReadArrives(usize),
    StartSave(u32),
    ServeSave {
        fails: bool,
    },
    SaveArrives,
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        Just(Step::StartRead),
        Just(Step::ServeRead),
        (0_usize..4).prop_map(Step::ReadArrives),
        (1_u32..=16).prop_map(Step::StartSave),
        any::<bool>().prop_map(|fails| Step::ServeSave { fails }),
        Just(Step::SaveArrives),
    ]
}

proptest! {
    /// With one browser, whatever order the answers arrive in, the shared copy is what the server has whenever no save is
    /// on its way.
    #[test]
    fn the_shared_copy_is_the_servers_whenever_no_save_runs(steps in prop::collection::vec(step(), 1..60)) {
        let mut server = prefs(8, 2);
        let mut shared = Shared::default();
        let mut asked: Vec<ReadTicket> = Vec::new();
        let mut served: Vec<(ReadTicket, Preferences)> = Vec::new();
        let mut sent: Option<Preferences> = None;
        let mut answer: Option<Option<Preferences>> = None;
        for step in steps {
            match step {
                Step::StartRead => asked.push(shared.read_started()),
                Step::ServeRead => {
                    if !asked.is_empty() {
                        served.push((asked.remove(0), server.clone()));
                    }
                }
                Step::ReadArrives(at) => {
                    if at < served.len() {
                        let (ticket, body) = served.remove(at);
                        shared.read_answered(ticket, body);
                    }
                }
                Step::StartSave(value) => {
                    let started = shared.save_started();
                    prop_assert_eq!(started, sent.is_none() && answer.is_none());
                    if started {
                        sent = Some(prefs(value, 2));
                    }
                }
                Step::ServeSave { fails } => {
                    if let Some(values) = sent.take() {
                        if fails {
                            answer = Some(None);
                        } else {
                            server = values.clone();
                            answer = Some(Some(values));
                        }
                    }
                }
                Step::SaveArrives => {
                    if let Some(stored) = answer.take() {
                        shared.save_ended(stored);
                    }
                }
            }
            if !shared.saving() && let Some(saved) = shared.saved() {
                prop_assert_eq!(saved, &server);
            }
        }
    }

    /// Any text is refused or is exactly the number a naive reading of its digits gives, and never panics.
    #[test]
    fn a_text_is_its_number_or_refused(text in prop_oneof![any::<String>(), "[ \t]{0,2}0{0,30}[0-9]{1,5}[ \u{a0}]{0,2}"]) {
        for field in Field::ALL {
            let (low, high) = field.range();
            let digits = text.trim();
            let naive = (!digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()))
                .then(|| digits.trim_start_matches('0'))
                .filter(|d| d.len() <= 9)
                .map(|d| d.chars().fold(0_u32, |n, c| n.saturating_mul(10).saturating_add(c.to_digit(10).unwrap_or(0))))
                .filter(|n| (low..=high).contains(n));
            prop_assert_eq!(field.parse(&text), naive);
        }
    }
}
