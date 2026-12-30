//! Unit tests of `targets`.

use super::*;
use crate::layers::Layers;

fn targets(types: &[(&str, &str)]) -> Value {
    let infos: Vec<Value> = types
        .iter()
        .enumerate()
        .map(|(i, (t, u))| json!({"targetId": format!("T{i}"), "type": t, "url": u}))
        .collect();
    json!({ "targetInfos": infos })
}

#[test]
fn exactly_one_page_is_picked_among_other_target_types() {
    let t = targets(&[
        ("browser_ui", "chrome://omnibox-popup.top-chrome/"),
        ("page", "about:blank"),
    ]);
    assert_eq!(single_page(&t).unwrap().as_deref(), Some("T1"));
}

#[test]
fn no_page_yet_is_not_an_error_so_the_caller_can_wait() {
    assert_eq!(single_page(&targets(&[])).unwrap(), None);
    assert_eq!(
        single_page(&targets(&[("browser_ui", "chrome://x/")])).unwrap(),
        None
    );
}

#[test]
fn two_pages_fail_naming_the_list() {
    let t = targets(&[
        ("page", "about:blank"),
        ("page", "http://127.0.0.1:1/"),
        ("browser_ui", "chrome://x/"),
    ]);
    let err = single_page(&t).unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, Error::StartingTargets { .. }), "{msg}");
    assert!(
        msg.contains("page about:blank")
            && msg.contains("page http://127.0.0.1:1/")
            && msg.contains("browser_ui chrome://x/"),
        "{msg}"
    );
}

#[test]
fn a_target_list_without_the_array_is_a_protocol_error() {
    assert!(matches!(
        single_page(&json!({})).unwrap_err(),
        Error::Protocol(_)
    ));
    assert!(matches!(
        single_page(&json!({"targetInfos": 3})).unwrap_err(),
        Error::Protocol(_)
    ));
}

#[test]
fn auto_attach_is_flat_waits_for_the_debugger_and_excludes_by_type_ending_in_a_catch_all() {
    let p = auto_attach_params();
    assert_eq!(p["autoAttach"], true);
    assert_eq!(p["waitForDebuggerOnStart"], true);
    assert_eq!(p["flatten"], true);
    // #469: exclude-style, so an unknown type is attached and refused, not silently never seen.
    assert_eq!(
        p["filter"],
        json!([
            {"type": "browser", "exclude": true},
            {"type": "tab", "exclude": true},
            {"type": "browser_ui", "exclude": true},
            {}
        ])
    );
}

#[test]
fn the_filter_never_names_an_included_type_so_no_type_is_missed_by_a_list() {
    let p = auto_attach_params();
    let entries = p["filter"].as_array().unwrap();
    let (last, rest) = entries.split_last().unwrap();
    assert_eq!(*last, json!({}), "the catch-all comes last");
    for e in rest {
        assert_eq!(e["exclude"], true, "{e}");
    }
}

#[test]
fn a_page_target_without_a_target_id_is_a_protocol_error_not_an_empty_id() {
    for infos in [
        json!([{"type": "page", "url": "about:blank"}]),
        json!([{"type": "page", "targetId": "", "url": "about:blank"}]),
        json!([{"type": "page", "targetId": 7, "url": "about:blank"}]),
    ] {
        let err = single_page(&json!({ "targetInfos": infos })).unwrap_err();
        assert!(matches!(err, Error::Protocol(_)), "{err}");
    }
}

// ---- adoption (the handlers themselves are tested in `monitor_tests`) ----

mod adoption {
    use super::*;
    use crate::testkit::{done, fake_peer, ok};

    fn attach_page(cmd: &Value) -> Vec<Value> {
        vec![
            ok(cmd, &json!({})),
            json!({"method": "Target.attachedToTarget", "params": {
                "sessionId": "S1", "waitingForDebugger": false,
                "targetInfo": {"targetId": "P", "type": "page", "url": "about:blank"}}}),
        ]
    }

    #[tokio::test]
    async fn adoption_sets_auto_attach_once_and_never_creates_or_attaches_a_target() {
        let seen =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::<(String, Option<String>)>::new()));
        let s = seen.clone();
        let (cdp, peer) = fake_peer(move |cmd| {
            s.lock().unwrap().push((
                cmd["method"].as_str().unwrap().to_owned(),
                cmd["sessionId"].as_str().map(str::to_owned),
            ));
            if cmd["method"] == "Target.setAutoAttach" && cmd.get("sessionId").is_none() {
                attach_page(cmd)
            } else {
                vec![ok(cmd, &json!({"identifier": "script"}))]
            }
        });
        let layers = Layers::new();
        let session = adopt(&cdp, &layers, "P", Duration::from_secs(30))
            .await
            .unwrap();
        assert_eq!(session.id(), "S1");
        let seen = seen.lock().unwrap().clone();
        let browser_level: Vec<&str> = seen
            .iter()
            .filter(|(_, s)| s.is_none())
            .map(|(m, _)| m.as_str())
            .collect();
        assert_eq!(
            browser_level,
            ["Target.setDiscoverTargets", "Target.setAutoAttach"]
        );
        for (method, _) in &seen {
            assert!(
                !matches!(
                    method.as_str(),
                    "Target.createTarget" | "Target.attachToTarget"
                ),
                "{method}"
            );
        }
        done(&cdp, peer);
    }

    #[tokio::test]
    async fn another_attached_target_is_recorded_and_closed_while_the_page_is_still_adopted() {
        let (cdp, peer) = fake_peer(|cmd| {
            if cmd["method"] == "Target.setAutoAttach" && cmd.get("sessionId").is_none() {
                let mut out = vec![json!({"method": "Target.attachedToTarget", "params": {
                    "sessionId": "S0", "waitingForDebugger": true,
                    "targetInfo": {"targetId": "U", "type": "browser_ui", "url": "chrome://omnibox-popup.top-chrome/"}}})];
                out.extend(attach_page(cmd));
                out
            } else {
                vec![ok(cmd, &json!({"identifier": "script"}))]
            }
        });
        let layers = Layers::new();
        let session = adopt(&cdp, &layers, "P", Duration::from_secs(30))
            .await
            .unwrap();
        assert_eq!(session.id(), "S1");
        assert_eq!(
            layers.report().entries(),
            [crate::Violation::UnexpectedTarget {
                kind: "browser_ui".to_owned(),
                url: "chrome://omnibox-popup.top-chrome/".to_owned()
            }]
        );
        assert!(
            layers.report().check().is_err(),
            "the test must fail at its end"
        );
        done(&cdp, peer);
    }

    #[tokio::test]
    async fn adoption_times_out_naming_the_missing_event_when_the_page_is_never_attached() {
        let (cdp, peer) = fake_peer(|cmd| vec![ok(cmd, &json!({}))]);
        let err = adopt(&cdp, &Layers::new(), "P", Duration::from_millis(150))
            .await
            .unwrap_err();
        assert!(
            matches!(&err, Error::CommandTimeout { method, .. } if method == "Target.attachedToTarget"),
            "{err}"
        );
        done(&cdp, peer);
    }

    #[tokio::test]
    async fn adoption_after_the_connection_ended_names_the_cause() {
        let (cdp, peer) = fake_peer(|cmd| vec![ok(cmd, &json!({}))]);
        cdp.shutdown();
        let err = adopt(&cdp, &Layers::new(), "P", Duration::from_secs(30))
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Closed(_)), "{err}");
        done(&cdp, peer);
    }

    #[tokio::test]
    async fn adoption_fails_with_the_step_when_a_layer_cannot_be_enabled_on_the_page() {
        let (cdp, peer) = fake_peer(|cmd| {
            if cmd["method"] == "Fetch.enable" {
                vec![json!({"id": cmd["id"], "error": {"code": -1, "message": "nope"}})]
            } else if cmd["method"] == "Target.setAutoAttach" && cmd.get("sessionId").is_none() {
                attach_page(cmd)
            } else {
                vec![ok(cmd, &json!({}))]
            }
        });
        let err = adopt(&cdp, &Layers::new(), "P", Duration::from_secs(30))
            .await
            .unwrap_err();
        assert!(
            matches!(&err, Error::LayerSetup { step, .. } if step == "Fetch.enable"),
            "{err}"
        );
        done(&cdp, peer);
    }

    /// The guard of a command must not end the wait for the page first (#898): then comes the list for the error, which has it.
    /// Time is paused, so it jumps from one guard to the next.
    #[tokio::test(start_paused = true)]
    async fn a_chrome_that_never_lists_its_targets_has_the_whole_guard_of_the_page() {
        let (cdp, peer) = fake_peer(|_| Vec::new());
        let (begin, guard) = (tokio::time::Instant::now(), Duration::from_secs(60));
        let err = wait_for_the_starting_page(&cdp, guard).await.unwrap_err();
        assert!(matches!(err, Error::CommandTimeout { .. }), "{err}");
        assert_eq!(begin.elapsed(), guard + crate::cdp::COMMAND_TIMEOUT);
        done(&cdp, peer);
    }
}
