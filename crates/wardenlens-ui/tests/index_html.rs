//! The generated `index.html` carries no inline script or style (ADR 0010 section 3), because the CSP of section 5
//! forbids both: no inline `<script>`, no `<style>`, no `style=` attribute, no `on*=` attribute, no `javascript:`
//! URL and no `<base>`.
//!
//! `scripts/ui-build` renders the committed template by substituting three placeholders. This test renders the same
//! template the same way and checks the result; if a real build exists in `target/ui/dist` it is checked as well.

#![expect(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test helper code: a failing helper must fail the test loudly"
)]

use std::path::Path;

/// One parsed start tag: lower-case name, lower-case attribute names with their raw values, and the text that
/// follows up to the next `<`.
struct Tag {
    name: String,
    attrs: Vec<(String, String)>,
    following_text: String,
}

fn tags(html: &str) -> Vec<Tag> {
    let b: Vec<char> = html.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] != '<' {
            i += 1;
            continue;
        }
        i += 1;
        if i < b.len() && (b[i] == '!' || b[i] == '/') {
            continue;
        }
        let mut name = String::new();
        while i < b.len() && !b[i].is_whitespace() && b[i] != '>' && b[i] != '/' {
            name.push(b[i].to_ascii_lowercase());
            i += 1;
        }
        let mut attrs = Vec::new();
        loop {
            while i < b.len() && (b[i].is_whitespace() || b[i] == '/') {
                i += 1;
            }
            if i >= b.len() || b[i] == '>' {
                break;
            }
            let mut an = String::new();
            while i < b.len() && !b[i].is_whitespace() && b[i] != '=' && b[i] != '>' {
                an.push(b[i].to_ascii_lowercase());
                i += 1;
            }
            let mut value = String::new();
            if i < b.len() && b[i] == '=' {
                i += 1;
                if i < b.len() && (b[i] == '"' || b[i] == '\'') {
                    let q = b[i];
                    i += 1;
                    while i < b.len() && b[i] != q {
                        value.push(b[i]);
                        i += 1;
                    }
                    i += 1;
                } else {
                    while i < b.len() && !b[i].is_whitespace() && b[i] != '>' {
                        value.push(b[i]);
                        i += 1;
                    }
                }
            }
            attrs.push((an, value));
        }
        i += 1;
        let mut text = String::new();
        let mut j = i;
        while j < b.len() && b[j] != '<' {
            text.push(b[j]);
            j += 1;
        }
        out.push(Tag {
            name,
            attrs,
            following_text: text,
        });
    }
    out
}

/// Every reason `html` would break the ADR 0010 CSP; empty means clean.
fn violations(html: &str) -> Vec<String> {
    let mut found = Vec::new();
    for tag in tags(html) {
        match tag.name.as_str() {
            "script" => {
                if !tag.attrs.iter().any(|(n, v)| n == "src" && !v.is_empty()) {
                    found.push("inline <script> (no src)".to_owned());
                }
                if !tag.following_text.trim().is_empty() {
                    found.push("<script> with a body".to_owned());
                }
            }
            "style" => found.push("<style> element".to_owned()),
            "base" => found.push("<base> element".to_owned()),
            _ => {}
        }
        for (n, v) in &tag.attrs {
            if n == "style" {
                found.push(format!("style= attribute on <{}>", tag.name));
            }
            if n.starts_with("on") {
                found.push(format!("{n}= attribute on <{}>", tag.name));
            }
            let compact: String = v
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>()
                .to_ascii_lowercase();
            if compact.starts_with("javascript:") {
                found.push(format!("javascript: URL in {n}="));
            }
        }
    }
    found
}

fn render_template() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("index.template.html");
    let template = std::fs::read_to_string(path).expect("index.template.html is committed");
    template
        .replace("{{BUNDLE}}", "0123456789abcdef")
        .replace("{{CSS}}", "app-0123456789abcdef.css")
        .replace("{{BOOT}}", "boot-0123456789abcdef.js")
}

#[test]
fn the_rendered_index_has_no_inline_script_or_style() {
    let html = render_template();
    assert_eq!(violations(&html), Vec::<String>::new());
    // The template still does its job: it loads the stylesheet and the boot module from /assets/.
    assert!(html.contains(r#"href="/assets/app-0123456789abcdef.css""#));
    assert!(html.contains(r#"src="/assets/boot-0123456789abcdef.js""#));
    assert!(html.contains(r#"<meta name="wl-bundle" content="0123456789abcdef">"#));
    assert!(!html.contains("{{"), "an unreplaced placeholder");
}

#[test]
fn a_real_build_is_checked_too_when_one_exists() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/ui/dist/index.html");
    if let Ok(html) = std::fs::read_to_string(path) {
        assert_eq!(violations(&html), Vec::<String>::new());
    }
}

#[test]
fn every_kind_of_inline_code_is_detected() {
    let base = render_template();
    let cases = [
        ("inline script", "<script>alert(1)</script>"),
        (
            "inline script with attributes",
            "<SCRIPT type=module>x</SCRIPT>",
        ),
        (
            "script with src and a body",
            "<script src=\"/assets/a.js\">x()</script>",
        ),
        ("script without src", "<script type=\"module\"></script>"),
        ("style element", "<style>body{}</style>"),
        ("style attribute", "<div style=\"color:red\"></div>"),
        ("style attribute, bare", "<div STYLE=x></div>"),
        (
            "event handler",
            "<img src=\"/assets/a.png\" onerror=\"x()\">",
        ),
        ("event handler, upper case", "<body ONLOAD='x()'></body>"),
        ("javascript url", "<a href=\"javascript:x()\">a</a>"),
        (
            "javascript url, spaced and cased",
            "<a href=\" JaVa\tScRiPt:x()\">a</a>",
        ),
        ("base element", "<base href=\"/x/\">"),
    ];
    for (what, injected) in cases {
        let html = base.replace("</body>", &format!("{injected}</body>"));
        assert!(!violations(&html).is_empty(), "not detected: {what}");
    }
    // A clean addition is not a false positive.
    let html = base.replace(
        "</body>",
        "<div class=\"a\"><a href=\"/live\">x</a></div></body>",
    );
    assert_eq!(violations(&html), Vec::<String>::new());
}
