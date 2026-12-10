//! #520 (ADR 0011 section 6): the in-crate PNG decoder reads what Chrome really writes. A static page of solid
//! colour blocks at known coordinates, one `Page.captureScreenshot`, decoded and compared at those
//! coordinates against the values the page's CSS states (an independent reference: the stylesheet, not
//! another decoder).
//!
//! The committed fixture `tests/fixtures/chrome-blocks.png` is one such screenshot (the unit test of the
//! decoder reads it without a Chrome). `WARDENLENS_WRITE_PNG_FIXTURE=1` makes this test rewrite it.
//!
//! Needs a Chrome, so it is `#[ignore]`d and run by `scripts/gate-ui`. Loopback only, ephemeral ports.

#![expect(
    clippy::unwrap_used,
    reason = "helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use std::fmt::Write as _;

use common::{GUARD, fixture_with_css};
use wardenlens_e2e::png;

/// (name, left, top, width, height, colour as RGB) of each block; the page paints them over white.
type Block = (&'static str, u32, u32, u32, u32, [u8; 3]);
const BLOCKS: [Block; 5] = [
    ("red", 0, 0, 100, 50, [0xFF, 0x00, 0x00]),
    ("green", 200, 10, 60, 60, [0x00, 0xFF, 0x00]),
    ("blue", 10, 100, 40, 30, [0x00, 0x00, 0xFF]),
    ("slate", 300, 300, 20, 20, [0x12, 0x34, 0x56]),
    ("pink", 500, 200, 8, 8, [0xFE, 0xDC, 0xBA]),
];

fn css() -> String {
    let mut css =
        String::from("html, body { margin: 0; background: #ffffff; } .b { position: absolute; }\n");
    for (name, left, top, w, h, [r, g, b]) in BLOCKS {
        writeln!(
            css,
            ".{name} {{ left: {left}px; top: {top}px; width: {w}px; height: {h}px; background: #{r:02x}{g:02x}{b:02x}; }}"
        )
        .unwrap();
    }
    css
}

fn body() -> String {
    let mut body = String::new();
    for (name, ..) in BLOCKS {
        write!(body, "<div class=\"b {name}\"></div>").unwrap();
    }
    body
}

#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_real_chrome_screenshot_decodes_to_the_blocks_the_page_paints() {
    tokio::time::timeout(GUARD, async {
        let f = fixture_with_css(&body(), "", &css()).await;
        f.open("/").await.unwrap();
        let bytes = f.shoot().await.unwrap();
        f.finish().await.unwrap();

        if wardenlens_e2e::baseline::fixture_write_requested(wardenlens_e2e::baseline::env_var)
            .unwrap()
        {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/chrome-blocks.png");
            std::fs::write(&path, &bytes).unwrap();
        }

        let image = png::decode(&bytes).unwrap();
        assert!(
            image.width() >= 520 && image.height() >= 320,
            "{}x{}",
            image.width(),
            image.height()
        );
        for (name, left, top, w, h, [r, g, b]) in BLOCKS {
            let (right, bottom) = (left + w - 1, top + h - 1);
            for (x, y) in [
                (left, top),
                (right, top),
                (left, bottom),
                (right, bottom),
                (left + w / 2, top + h / 2),
            ] {
                assert_eq!(
                    image.pixel(x, y),
                    Some([r, g, b, 0xFF]),
                    "{name} at ({x}, {y})"
                );
            }
            for (x, y) in [
                (right + 1, top),
                (left, bottom + 1),
                (right + 1, bottom + 1),
            ] {
                assert_eq!(
                    image.pixel(x, y),
                    Some([0xFF; 4]),
                    "just outside {name} at ({x}, {y})"
                );
            }
        }
        // The encoder's output of what Chrome wrote reads back as the same picture.
        assert_eq!(png::decode(&png::encode(&image)).unwrap(), image);
    })
    .await
    .unwrap();
}
