//! The bundled font set and the private fontconfig file (ADR 0011 section 5 item 3).
//!
//! Chrome gets `FONTCONFIG_FILE=<browser dir>/fonts.conf` in its cleared environment. That file names
//! **only** the committed font directory (no system directory, no `<include>` of a system configuration),
//! so the host's installed fonts and the host's fontconfig rules cannot change a pixel. The cache goes
//! to the browser's own temp directory and is deleted with it.

use std::path::{Path, PathBuf};

/// The committed fonts, beside the crate's manifest: the four Liberation faces (OFL-1.1, `fonts/LICENSE`).
pub(crate) const FONT_FILES: [&str; 4] = [
    "LiberationSans-Regular.ttf",
    "LiberationSans-Bold.ttf",
    "LiberationMono-Regular.ttf",
    "LiberationMono-Bold.ttf",
];

/// The family every pattern ends with, so a family nobody has installed falls back to a bundled font.
pub(crate) const FALLBACK_FAMILY: &str = "Liberation Sans";
/// The family `monospace` is aliased to.
pub(crate) const MONO_FAMILY: &str = "Liberation Mono";

/// The directory of the bundled fonts. A compile-time path: the crate is dev-only and is run from its own
/// checkout, so nothing is copied at run time.
pub(crate) fn font_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fonts")
}

/// Text for an XML element body: `&`, `<` and `>` escaped, so a path cannot add configuration.
fn xml_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
    out
}

/// The `fonts.conf` text: `fonts` is the only font directory and `cache` the fontconfig cache directory.
///
/// `sans-serif` and `serif` are aliased to Liberation Sans (Liberation Serif is not bundled), `monospace`
/// to Liberation Mono, and Liberation Sans is **appended to every pattern**, so an unknown family falls back
/// to a bundled font and not to whichever face fontconfig ranks first.
pub(crate) fn fonts_conf(fonts: &str, cache: &str) -> String {
    format!(
        r#"<?xml version="1.0"?>
<!DOCTYPE fontconfig SYSTEM "fonts.dtd">
<fontconfig>
  <dir>{fonts}</dir>
  <cachedir>{cache}</cachedir>
  <alias binding="same"><family>sans-serif</family><prefer><family>{sans}</family></prefer></alias>
  <alias binding="same"><family>serif</family><prefer><family>{sans}</family></prefer></alias>
  <alias binding="same"><family>monospace</family><prefer><family>{mono}</family></prefer></alias>
  <match target="pattern">
    <edit name="family" mode="append_last"><string>{sans}</string></edit>
  </match>
</fontconfig>
"#,
        fonts = xml_text(fonts),
        cache = xml_text(cache),
        sans = FALLBACK_FAMILY,
        mono = MONO_FAMILY,
    )
}

#[cfg(test)]
#[path = "fonts_tests.rs"]
mod tests;
