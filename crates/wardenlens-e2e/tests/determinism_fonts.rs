//! ADR 0011 section 5 item 3 (#471): Chrome renders with the **bundled** Liberation fonts and with no font
//! of the host. The probe is the platform font Chrome reports for a node (`CSS.getPlatformFontsForNode`)
//! and the measured width of a text run, for families that exist on a typical host but are **not**
//! bundled: `DejaVu Sans`, `Noto Sans`, `Nimbus Sans`, and `Liberation Serif` and `Liberation Sans Narrow`
//! (installed by the same host package, not committed here).
//!
//! Needs a Chrome, so every test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{GUARD, fixture};
use serde_json::{Value, json};
use wardenlens_e2e::Session;

/// The platform fonts Chrome used for the text of `#t`, after the page set `font-family`/`font-weight`.
async fn platform_fonts(s: &Session, family: &str, weight: &str) -> Vec<(String, String)> {
    s.evaluate(&format!(
        "(() => {{ const t = document.querySelector('#t'); t.style.fontFamily = {family:?}; t.style.fontWeight = {weight:?}; return t.getBoundingClientRect().width; }})()"
    ))
    .await
    .unwrap();
    s.send("DOM.enable", json!({})).await.unwrap();
    s.send("CSS.enable", json!({})).await.unwrap();
    let doc = s
        .send("DOM.getDocument", json!({ "depth": 0 }))
        .await
        .unwrap();
    let root = doc["root"]["nodeId"].clone();
    let node = s
        .send(
            "DOM.querySelector",
            json!({ "nodeId": root, "selector": "#t" }),
        )
        .await
        .unwrap();
    let fonts = s
        .send(
            "CSS.getPlatformFontsForNode",
            json!({ "nodeId": node["nodeId"] }),
        )
        .await
        .unwrap();
    fonts["fonts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f: &Value| {
            (
                f["familyName"].as_str().unwrap().to_owned(),
                f["postScriptName"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

/// The width of "Hamburgefonstiv iiii WWWW" in `family` at 40 px.
async fn width(s: &Session, family: &str) -> f64 {
    s.evaluate(&format!(
        "(() => {{ const t = document.querySelector('#t'); t.style.fontSize = '40px'; t.style.fontWeight = 'normal'; t.style.fontFamily = {family:?}; return t.getBoundingClientRect().width; }})()"
    ))
    .await
    .unwrap()
    .as_f64()
    .unwrap()
}

const BODY: &str = "<span id=\"t\">Hamburgefonstiv iiii WWWW</span>";

/// Families the host has and the harness does not bundle all fall back to Liberation Sans, and the generic
/// families resolve to the bundled faces: `serif` is Liberation Sans (Liberation Serif is not bundled),
/// `monospace` Liberation Mono, bold the bundled bold faces.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn only_the_bundled_fonts_are_used_whatever_the_host_has_installed() {
    tokio::time::timeout(GUARD, async {
        let f = fixture(BODY, "window.__done = Promise.resolve(1);").await;
        f.open("/").await.unwrap();
        let page = f.page();
        let sans = ("Liberation Sans".to_owned(), "LiberationSans".to_owned());
        for family in [
            "sans-serif",
            "serif",
            "DejaVu Sans",
            "Noto Sans",
            "Nimbus Sans",
            "Liberation Serif",
            "Liberation Sans Narrow",
            "Arial",
            "Helvetica",
            "No Such Family 4711",
            "system-ui",
        ] {
            let got = platform_fonts(&page, family, "normal").await;
            assert_eq!(got, std::slice::from_ref(&sans), "font-family {family}");
        }
        for family in [
            "monospace",
            "DejaVu Sans Mono",
            "Courier New",
            "Nimbus Mono PS",
        ] {
            let got = platform_fonts(&page, family, "normal").await;
            let expect = if family == "monospace" {
                vec![("Liberation Mono".to_owned(), "LiberationMono".to_owned())]
            } else {
                // Not a bundled name: Liberation Sans, like every unknown family.
                vec![sans.clone()]
            };
            assert_eq!(got, expect, "font-family {family}");
        }
        assert_eq!(
            platform_fonts(&page, "sans-serif", "bold").await,
            [(
                "Liberation Sans".to_owned(),
                "LiberationSans-Bold".to_owned()
            )]
        );
        assert_eq!(
            platform_fonts(&page, "monospace", "bold").await,
            [(
                "Liberation Mono".to_owned(),
                "LiberationMono-Bold".to_owned()
            )]
        );
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// The same fact as a measured width: every family that is not bundled has exactly the width of Liberation
/// Sans, which differs from the host's `DejaVu Sans` and from the bundled Liberation Mono; so a host font
/// would show as a different number.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_text_run_has_the_width_of_the_bundled_font_for_every_family_that_is_not_bundled() {
    tokio::time::timeout(GUARD, async {
        let f = fixture(BODY, "window.__done = Promise.resolve(1);").await;
        f.open("/").await.unwrap();
        let page = f.page();
        let sans = width(&page, "Liberation Sans").await;
        let mono = width(&page, "Liberation Mono").await;
        assert!(sans > 0.0 && mono > 0.0);
        assert!(
            (sans - mono).abs() > 1.0,
            "the control is meaningless: sans {sans} mono {mono}"
        );
        // Liberation Mono is 1229/2048 em per character: 25 characters at 40 px.
        assert!((mono - 25.0 * 40.0 * 1229.0 / 2048.0).abs() < 0.5, "{mono}");
        for family in [
            "DejaVu Sans",
            "Noto Sans",
            "Nimbus Sans",
            "Liberation Serif",
            "serif",
            "sans-serif",
            "Arial",
        ] {
            assert_eq!(width(&page, family).await, sans, "{family}");
        }
        assert_eq!(width(&page, "monospace").await, mono);
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}
