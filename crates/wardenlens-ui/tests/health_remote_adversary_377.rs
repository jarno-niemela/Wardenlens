//! Adversarial tests of the UI's `Health` type after #377 added the required `remote` field.

use wardenlens_ui::api::types::{Health, RemoteState};

/// Every wire value the server can send parses, to the matching variant (literal strings).
#[test]
fn every_server_value_parses_to_its_variant() {
    for (wire, want) in [
        ("not_configured", RemoteState::NotConfigured),
        ("up", RemoteState::Up),
        ("login_required", RemoteState::LoginRequired),
        ("down", RemoteState::Down),
        ("unknown", RemoteState::Unknown),
    ] {
        let body = format!(r#"{{"status":"ok","remote":"{wire}"}}"#);
        let h: Health = serde_json::from_str(&body).unwrap();
        assert_eq!(h.remote, want, "{wire}");
        assert_eq!(h.status, "ok");
    }
}

/// A later server adds fields to health (#359 adds `mode` and `ui`): the UI still parses.
#[test]
fn extra_health_fields_from_a_newer_server_are_ignored() {
    let h: Health =
        serde_json::from_str(r#"{"status":"ok","mode":"lan","ui":"bundled","remote":"down"}"#)
            .unwrap();
    assert_eq!(h.remote, RemoteState::Down);
}

/// Case and spacing variants are not silently accepted as a known value.
#[test]
fn near_miss_values_are_never_a_known_state() {
    for wire in [
        "UP",
        "Up",
        " up",
        "up ",
        "not-configured",
        "notconfigured",
        "",
    ] {
        let body = format!(r#"{{"status":"ok","remote":"{wire}"}}"#);
        let r: Result<Health, _> = serde_json::from_str(&body);
        assert!(
            r.as_ref()
                .map_or(true, |h| h.remote == RemoteState::Unknown),
            "{wire:?} -> {r:?}"
        );
    }
}
