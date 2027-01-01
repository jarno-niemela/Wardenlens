//! Tests of [`super`] (task #880).

use super::*;
use crate::api::client::TransportError;

const LATE: &str =
    "The server did not answer in time. It may be done all the same: look at the list.";

fn who(name: &str) -> Who {
    Who {
        id: 7,
        name: name.to_owned(),
    }
}

fn new_password(remove_passkeys: bool, revoke_keys: bool) -> Action {
    Action::NewPassword {
        who: who("ann"),
        disabled: false,
        remove_passkeys,
        revoke_keys,
    }
}

fn all() -> Vec<Action> {
    vec![
        Action::Add {
            name: "ann".to_owned(),
            role: RoleDto::Viewer,
        },
        Action::Role(who("ann"), RoleDto::Admin),
        Action::Role(who("ann"), RoleDto::Viewer),
        Action::Disable(who("ann")),
        Action::Enable(who("ann")),
        new_password(false, false),
        Action::Delete(who("ann")),
    ]
}

/// What takes something away asks first and names the user; what cannot be undone says so. Every text names the user.
#[test]
fn each_action_asks_what_it_has_to_and_names_the_user() {
    let asked: Vec<_> = all().iter().map(Action::question).collect();
    let titles: Vec<_> = asked
        .iter()
        .map(|q| q.as_ref().map(|q| (q.title.as_str(), q.confirm)))
        .collect();
    assert_eq!(
        titles,
        [
            None,
            Some(("Make ann an admin?", "Make admin")),
            Some(("Make ann a viewer?", "Make viewer")),
            Some(("Disable ann?", "Disable")),
            None,
            Some(("Make a new password for ann?", "Make new password")),
            Some(("Delete ann?", "Delete")),
        ]
    );
    let lasting: Vec<bool> = asked
        .iter()
        .flatten()
        .map(|q| q.text.contains("This cannot be undone."))
        .collect();
    assert_eq!(lasting, [false, false, false, true, true]);
    assert!(asked.iter().flatten().all(|q| q.text.contains("ann")));
    let mut texts: Vec<_> = all().iter().flat_map(|a| [a.purpose(), a.done()]).collect();
    assert!(texts.iter().all(|t| t.contains("ann")));
    texts.sort();
    texts.dedup();
    assert_eq!(texts.len(), 14, "each has its own words");
}

#[test]
fn each_action_has_its_request() {
    let change = |role, disabled| Call::Change(7, UserChangeRequest { role, disabled });
    let requests: Vec<_> = all().iter().map(Action::request).collect();
    let keep = ResetRequest {
        remove_passkeys: false,
        revoke_keys: false,
    };
    assert_eq!(
        requests,
        [
            Call::Add(NewUserRequest {
                name: "ann".to_owned(),
                role: RoleDto::Viewer,
            }),
            change(Some(RoleDto::Admin), None),
            change(Some(RoleDto::Viewer), None),
            change(None, Some(true)),
            change(None, Some(false)),
            Call::Reset(7, keep),
            Call::Delete(7),
        ]
    );
    for (passkeys, keys) in [(true, false), (false, true)] {
        let want = ResetRequest {
            remove_passkeys: passkeys,
            revoke_keys: keys,
        };
        assert_eq!(new_password(passkeys, keys).request(), Call::Reset(7, want));
    }
    // Exactly one key, or the server refuses the body.
    let sent = |c: UserChangeRequest| serde_json::to_string(&c).unwrap();
    let body = |role, disabled| sent(UserChangeRequest { role, disabled });
    assert_eq!(body(Some(RoleDto::Admin), None), r#"{"role":"admin"}"#);
    assert_eq!(body(None, Some(false)), r#"{"disabled":false}"#);
}

fn failed(action: &Action, error: ApiError, code: Option<&str>) -> Failure {
    let failure = CallFailure {
        error,
        code: code.map(str::to_owned),
        retry_after: Some(120),
    };
    Failure::of(action, &failure)
}

#[test]
fn every_refusal_says_why_and_reads_the_list_again_when_it_may_be_old() {
    use ApiError::{Decode, Status, Transport};
    let delete = Action::Delete(who("ann"));
    for (error, code, want, stale) in [
        (
            Status(403),
            Some("forbidden"),
            "Only an admin can do this.",
            false,
        ),
        (
            Status(403),
            Some("csrf_failed"),
            "That did not go through. Try again.",
            false,
        ),
        (
            Status(404),
            Some("not_found"),
            "There is no user ann any more.",
            true,
        ),
        (
            Status(409),
            Some("own_account"),
            "You cannot do this to your own account. Another admin can.",
            true,
        ),
        (
            Status(409),
            Some("last_admin"),
            "ann is the only admin. Make another user an admin first.",
            true,
        ),
        (
            Status(409),
            Some("name_taken"),
            "There is already a user ann. Choose another name.",
            true,
        ),
        (
            Status(409),
            Some("user_limit"),
            "There are too many users. Delete one that is not needed first.",
            true,
        ),
        (Status(409), None, "That did not work. Try again.", false),
        (
            Status(422),
            Some("invalid_name"),
            NameProblem::Characters.message(),
            false,
        ),
        (
            Status(429),
            Some("too_many_changes"),
            "Too many changes. Try again in 2 minutes.",
            false,
        ),
        (Status(503), Some("unavailable"), LATE, true),
        (Transport(TransportError::Network), None, LATE, true),
        (Decode, None, LATE, true),
    ] {
        let text = want.to_owned();
        let want = if want == LATE {
            Failure::Unknown(text)
        } else {
            Failure::Refused { text, stale }
        };
        assert_eq!(
            failed(&delete, error.clone(), code),
            want,
            "{error:?} {code:?}"
        );
    }
}

/// An ended session and an old check are no refusals: the page goes to the login or asks for the password.
#[test]
fn an_ended_session_and_an_old_check_lead_somewhere_else() {
    use ApiError::{Status, Unauthenticated};
    let delete = delete();
    assert_eq!(
        failed(&delete, Unauthenticated, Some("unauthorized")),
        Failure::SessionEnded
    );
    assert_eq!(
        failed(&delete, Status(403), Some("fresh_check_required")),
        Failure::CheckTooOld
    );
}

/// A generated password that nobody saw: the text says how to get one.
#[test]
fn an_unknown_outcome_says_how_to_get_a_password() {
    for (action, hint) in [
        (&all()[0], "New password"),
        (&new_password(false, false), "make another new one"),
    ] {
        let Failure::Unknown(text) = failed(action, ApiError::Status(503), None) else {
            panic!("not known");
        };
        assert!(text.starts_with(LATE) && text.contains(hint), "{text}");
        assert!(text.contains("ann"));
    }
}

fn delete() -> Action {
    Action::Delete(who("ann"))
}

fn enable() -> Action {
    Action::Enable(who("ann"))
}

/// A flow that waits for the password of `delete`.
fn confirming() -> Flow {
    let mut flow = Flow::default();
    assert_eq!(flow.begin(delete(), false), None);
    assert_eq!(flow.step, Step::Asking(delete()));
    assert_eq!(flow.confirm(false, |_| ()), None);
    assert_eq!(flow.step, Step::Confirming(delete(), None));
    flow
}

#[test]
fn with_a_check_the_action_goes_out_after_the_question_or_at_once_when_there_is_none() {
    let mut flow = Flow::default();
    assert_eq!(flow.begin(delete(), true), None, "asked first");
    let job = flow.confirm(true, |_| ()).unwrap();
    assert_eq!(job.action, delete());
    assert_eq!(flow.step, Step::Working(delete()));
    // A second yes sends nothing.
    assert_eq!(flow.confirm(true, |_| ()), None);

    let mut flow = Flow::default();
    assert_eq!(flow.begin(enable(), true).unwrap().action, enable());
    let mut flow = Flow::default();
    assert_eq!(flow.begin(enable(), false), None);
    assert_eq!(flow.step, Step::Confirming(enable(), None));
}

/// The choice in the question is part of what is sent.
#[test]
fn the_question_completes_the_action() {
    let mut flow = Flow::default();
    assert_eq!(flow.begin(new_password(false, false), true), None);
    let job = flow
        .confirm(true, |action| {
            if let Action::NewPassword { revoke_keys, .. } = action {
                *revoke_keys = true;
            }
        })
        .unwrap();
    assert_eq!(job.action, new_password(false, true));
}

#[test]
fn after_the_right_password_the_action_goes_out_exactly_once() {
    let mut flow = confirming();
    let ticket = flow.check().unwrap();
    assert_eq!(flow.step, Step::Checking(delete()));
    assert_eq!(flow.check(), None, "one check at a time");
    let job = flow.checked(ticket, Ok(())).unwrap();
    assert_eq!(job.action, delete());
    assert_eq!(flow.checked(ticket, Ok(())), None, "the answer counts once");
    assert_eq!(flow.checked(job.ticket, Ok(())), None);
}

#[test]
fn a_wrong_password_asks_again_and_an_ended_session_asks_nothing() {
    for refusal in [
        Refusal::Wrong,
        Refusal::Throttled(Some(60)),
        Refusal::Again,
        Refusal::Unsure,
    ] {
        let mut flow = confirming();
        let ticket = flow.check().unwrap();
        assert_eq!(flow.checked(ticket, Err(refusal)), None);
        assert_eq!(flow.step, Step::Confirming(delete(), refusal.message()));
        // And the next one works.
        let ticket = flow.check().unwrap();
        assert!(flow.checked(ticket, Ok(())).is_some());
    }
    let mut flow = confirming();
    let ticket = flow.check().unwrap();
    assert_eq!(flow.checked(ticket, Err(Refusal::SessionEnded)), None);
    assert_eq!(flow.step, Step::Idle);
}

/// A check that was cancelled does not go on, not even when the same action waits for a password again.
#[test]
fn a_cancelled_check_never_goes_on() {
    let mut flow = confirming();
    let old = flow.check().unwrap();
    flow.cancel();
    assert_eq!(flow.step, Step::Idle);
    assert_eq!(flow.checked(old, Ok(())), None);
    assert_eq!(flow.step, Step::Idle);

    assert_eq!(flow.begin(delete(), false), None);
    assert_eq!(flow.confirm(false, |_| ()), None);
    let new = flow.check().unwrap();
    assert_ne!(old, new);
    assert_eq!(flow.checked(old, Ok(())), None, "the old answer");
    assert_eq!(flow.checked(old, Err(Refusal::Wrong)), None);
    assert_eq!(flow.step, Step::Checking(delete()));
    assert!(flow.checked(new, Ok(())).is_some());
}

/// The server ends the check at 600 s, so it can say no to a page that has a token: ask, and go on.
#[test]
fn a_check_that_became_too_old_is_asked_for_again_and_forgotten() {
    let mut flow = Flow::default();
    let job = flow.begin(enable(), true).unwrap();
    let after = flow.finished(job.ticket, Err(Failure::CheckTooOld));
    let want = After {
        reload: false,
        reload_later: false,
        forget_check: true,
    };
    assert_eq!(after, want);
    assert_eq!(flow.step, Step::Confirming(enable(), None));
    let ticket = flow.check().unwrap();
    let again = flow.checked(ticket, Ok(())).unwrap();
    assert_eq!(again.action, enable());
    // The late first answer is not the answer to the second request.
    assert_eq!(flow.finished(job.ticket, Ok(None)), After::default());
    assert_eq!(flow.step, Step::Working(enable()));
}

#[test]
fn what_was_done_is_said_and_the_list_is_read_again() {
    let reload = After {
        reload: true,
        reload_later: false,
        forget_check: false,
    };
    let mut flow = Flow::default();
    let job = flow.begin(enable(), true).unwrap();
    assert_eq!(flow.finished(job.ticket, Ok(None)), reload);
    assert_eq!(flow.step, Step::Idle);
    assert_eq!(flow.done.as_deref(), Some("ann can sign in again."));
    // An answer counts once.
    assert_eq!(flow.finished(job.ticket, Ok(None)), After::default());
    // The next action takes the old text away.
    assert_eq!(flow.begin(delete(), true), None);
    assert_eq!(flow.done, None);
}

#[test]
fn a_refused_action_shows_why_and_only_a_stale_list_is_read_again() {
    for stale in [false, true] {
        let mut flow = Flow::default();
        let job = flow.begin(enable(), true).unwrap();
        let text = "why".to_owned();
        let after = flow.finished(job.ticket, Err(Failure::Refused { text, stale }));
        let want = After {
            reload: stale,
            reload_later: false,
            forget_check: false,
        };
        assert_eq!(after, want);
        assert_eq!(flow.step, Step::Failed("why".to_owned()));
        assert_eq!(flow.done, None);
        // Nothing else begins behind it.
        assert_eq!(flow.begin(delete(), true), None);
        assert_eq!(flow.step, Step::Failed("why".to_owned()));
        flow.cancel();
        assert_eq!(flow.step, Step::Idle);
    }
    // Nobody knows whether it was done: not said to be refused, not sent again, and the list says more.
    let mut flow = Flow::default();
    let job = flow.begin(enable(), true).unwrap();
    let after = flow.finished(job.ticket, Err(Failure::Unknown("late".to_owned())));
    assert!(after.reload && after.reload_later && !after.forget_check);
    assert_eq!(flow.step, Step::Unknown("late".to_owned()));
    assert_eq!(flow.done, None);
    let mut flow = Flow::default();
    let job = flow.begin(enable(), true).unwrap();
    let after = flow.finished(job.ticket, Err(Failure::SessionEnded));
    assert_eq!((after, flow.step), (After::default(), Step::Idle));
}

/// The one copy of a generated password is the step: no Escape loses it, and after `close` it is nowhere.
#[test]
fn a_generated_password_is_shown_until_it_is_closed_and_then_gone() {
    let mut flow = Flow::default();
    assert_eq!(flow.begin(new_password(false, false), true), None);
    let job = flow.confirm(true, |_| ()).unwrap();
    flow.cancel();
    flow.close();
    assert_eq!(
        flow.step,
        Step::Working(new_password(false, false)),
        "an action on its way cannot be stopped"
    );
    let secret = "synth-etic0-passw-ord12";
    let answer = Ok(Some(Secret::new(secret.to_owned())));
    assert!(flow.finished(job.ticket, answer).reload);
    let shown = Step::Password {
        name: "ann".to_owned(),
        disabled: false,
        password: Secret::new(secret.to_owned()),
    };
    assert_eq!(flow.step, shown);
    assert!(!format!("{flow:?}").contains(secret));
    flow.cancel();
    assert_eq!(flow.step, shown);
    assert_eq!(flow.begin(delete(), true), None, "nothing covers it");
    assert_eq!(flow.step, shown);
    flow.close();
    assert_eq!(flow.step, Step::Idle);
    assert_eq!(flow.done.as_deref(), Some("ann has a new password."));
}

/// The texts that `data-step` and Escape go by.
#[test]
fn every_step_has_its_attribute_and_says_whether_escape_closes_it() {
    let password = Step::Password {
        name: "ann".to_owned(),
        disabled: false,
        password: Secret::new("x".to_owned()),
    };
    for (step, attribute, dismissed) in [
        (Step::Idle, "idle", true),
        (Step::Asking(delete()), "asking", true),
        (Step::Confirming(delete(), None), "confirming", true),
        (Step::Checking(delete()), "checking", true),
        (Step::Working(delete()), "working", false),
        (password, "password", false),
        (Step::Failed(String::new()), "failed", true),
        (Step::Unknown(String::new()), "unknown", true),
    ] {
        assert_eq!(step.attribute(), attribute);
        assert_eq!(step.can_be_dismissed(), dismissed, "{attribute}");
    }
}

#[test]
fn a_new_name_has_the_rules_of_the_server() {
    let longest = "a".repeat(MAX_NAME);
    let long = "a".repeat(MAX_NAME + 1);
    for (typed, want) in [
        ("ann", Ok("ann")),
        ("  ann\u{a0}", Ok("ann")),
        ("0.a_b-c", Ok("0.a_b-c")),
        (longest.as_str(), Ok(longest.as_str())),
        ("", Err(NameProblem::Empty)),
        ("  ", Err(NameProblem::Empty)),
        (long.as_str(), Err(NameProblem::TooLong)),
        ("Ann", Err(NameProblem::Uppercase)),
        ("\u{c4}nn", Err(NameProblem::Uppercase)),
        ("ann lee", Err(NameProblem::Characters)),
        ("-ann", Err(NameProblem::Characters)),
        (".ann", Err(NameProblem::Characters)),
        ("_ann", Err(NameProblem::Characters)),
        ("j\u{e4}rn", Err(NameProblem::Characters)),
        ("a/b", Err(NameProblem::Characters)),
    ] {
        assert_eq!(new_name(typed), want.map(str::to_owned), "{typed:?}");
    }
    assert!(
        NameProblem::TooLong
            .message()
            .contains(&format!(" {MAX_NAME} "))
    );
}

fn user(name: &str, role: RoleDto, disabled: bool) -> UserDto {
    UserDto {
        id: 3,
        name: name.to_owned(),
        role,
        disabled,
        created_at_ms: 1_700_000_000_000,
        must_change_password: false,
        password_enabled: true,
        passkeys: 0,
        active_keys: 0,
        active_logins: 0,
    }
}

/// The own row says why nothing is offered; the only admin hears what to do first. A disabled admin does not count.
#[test]
fn the_own_row_says_why_and_whether_there_is_another_admin() {
    use RoleDto::{Admin, Viewer};
    for (other, only) in [
        (user("ben", Admin, false), false),
        (user("ben", Admin, true), true),
        (user("ben", Viewer, false), true),
    ] {
        let rows = rows(vec![user("ann", Admin, false), other], "ann");
        let own = rows[0].own.unwrap();
        assert!(own.starts_with("This is you"));
        assert_eq!(own.contains("you are the only admin"), only);
        assert_eq!(rows[1].own, None);
        assert_eq!(rows[1].who.name, "ben");
        assert_eq!(rows[1].who.id, 3);
    }
}

#[test]
fn a_row_shows_what_there_is_and_no_empty_lines() {
    let added = start_text(1_700_000_000_000);
    let plain = rows(vec![user("ben", RoleDto::Viewer, false)], "ann").remove(0);
    let line = |label, value: &str| (label, value.to_owned());
    assert_eq!(
        plain.facts,
        [
            line("Role", "Viewer"),
            line("Sign-in", "Not signed in anywhere"),
            line("Added", &added),
        ]
    );
    let mut full = user("ben", RoleDto::Admin, true);
    full.must_change_password = true;
    full.password_enabled = false;
    full.passkeys = 2;
    full.active_keys = 1;
    full.active_logins = 4;
    let full = rows(vec![full], "ann").remove(0);
    assert!(full.disabled);
    assert_eq!(full.role, RoleDto::Admin);
    assert_eq!(
        full.facts,
        [
            line("Role", "Admin"),
            line("Sign-in", "Disabled: cannot sign in"),
            line(
                "Password",
                "Made for the user, who chooses their own at the next sign-in"
            ),
            line("Password", "Switched off"),
            line("Passkeys", "2"),
            line("API keys", "1"),
            line("Added", &added),
        ]
    );
    for (n, want) in [(1, "Signed in on 1 device"), (2, "Signed in on 2 devices")] {
        let mut signed_in = user("ben", RoleDto::Viewer, false);
        signed_in.active_logins = n;
        assert_eq!(rows(vec![signed_in], "ann")[0].facts[1].1, want);
    }
}

#[test]
fn a_disabled_user_has_to_be_enabled_before_the_password_is_of_use() {
    let action = Action::NewPassword {
        who: who("ann"),
        disabled: true,
        remove_passkeys: false,
        revoke_keys: false,
    };
    let mut flow = Flow::default();
    assert_eq!(flow.begin(action, true), None);
    let job = flow.confirm(true, |_| ()).unwrap();
    let _ = flow.finished(job.ticket, Ok(Some(Secret::new("x".to_owned()))));
    assert!(matches!(flow.step, Step::Password { disabled: true, .. }));
    let text = password_text("ann", true);
    assert!(text.contains("can sign in only once you enable them again"));
    let text = password_text("ann", false);
    assert!(text.ends_with("ann chooses another one at the next sign-in."));
}

#[test]
fn delete_says_that_recordings_stay() {
    let text = delete().question().unwrap().text;
    assert!(text.contains("Recordings stay."), "{text}");
}

#[test]
fn only_the_newest_read_of_the_list_counts() {
    let mut reads = Reads::default();
    let (first, second) = (reads.begin(), reads.begin());
    assert!(!reads.is_newest(first));
    assert!(reads.is_newest(second));
}
