//! Unit tests of `targets`.

use super::*;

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
fn auto_attach_is_flat_waits_for_the_debugger_and_filters_to_exactly_five_types() {
    let p = auto_attach_params();
    assert_eq!(p["autoAttach"], true);
    assert_eq!(p["waitForDebuggerOnStart"], true);
    assert_eq!(p["flatten"], true);
    assert_eq!(
        p["filter"],
        json!([
            {"type": "page"}, {"type": "iframe"}, {"type": "worker"},
            {"type": "shared_worker"}, {"type": "service_worker"}
        ])
    );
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
