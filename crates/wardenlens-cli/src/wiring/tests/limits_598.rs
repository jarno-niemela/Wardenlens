//! The service reads the configured clip, recap and transfer limits, not the built-in defaults
//! (#598). Synthetic config only.

use super::*;

const MINIMAL: &str = r#"
[api]
listen = "127.0.0.1:8080"
max_transfer_secs = 600
max_downloads = 5
max_downloads_per_principal = 2
[storage]
hot_root = "/srv/wardenlens/hot"
archive_root = "/srv/wardenlens/archive"
[recording]
[database]
path = "/srv/wardenlens/state/index.db"
[secrets]
key_file = "/srv/wardenlens/state/secrets.key"
[clip]
max_span_secs = 60
max_concurrent = 3
max_concurrent_per_principal = 1
[recap]
max_secs = 12
window_secs = 120
[live]
max_media_streams_per_connection = 5
"#;

#[test]
fn the_clip_route_gets_the_configured_caps() {
    let config = Config::from_toml_str(MINIMAL).unwrap();
    let shown = format!("{:?}", clip_limits_settings(&config));
    for want in [
        "span_secs: 60",
        "recap_max_secs: 12",
        "recap_window_secs: 120",
    ] {
        assert!(shown.contains(want), "{want} in {shown}");
    }
    // Not the defaults.
    assert_ne!(
        config.clip_limits(),
        wardenlens_core::live::ClipLimits::default()
    );
}

#[test]
fn the_live_and_transfer_limits_are_the_configured_ones() {
    let l = Config::from_toml_str(MINIMAL).unwrap().live_limits();
    assert_eq!(l.max_transfer_secs(), 600);
    assert_eq!((l.max_downloads(), l.max_downloads_per_principal()), (5, 2));
    assert_eq!(
        (
            l.clip_max_concurrent(),
            l.clip_max_concurrent_per_principal()
        ),
        (3, 1)
    );
    // One value is the media budget of live and of the transfers.
    assert_eq!(l.max_media_streams_per_connection(), 5);
}
