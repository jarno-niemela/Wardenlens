//! The colour theme choice. Pure, so the cycle is tested natively; the browser side applies [`Theme::attribute`] as
//! the `data-theme` attribute of the document element (the stylesheet reads it; see `style/app.css`).

/// The theme the user chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Theme {
    /// Follow the operating system (`prefers-color-scheme`).
    #[default]
    Auto,
    /// Dark regardless of the system.
    Dark,
    /// Light regardless of the system.
    Light,
}

impl Theme {
    /// The next theme in the toggle cycle: auto, dark, light, auto.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Theme::Auto => Theme::Dark,
            Theme::Dark => Theme::Light,
            Theme::Light => Theme::Auto,
        }
    }

    /// The value of the `data-theme` attribute, or `None` to remove the attribute (follow the system).
    pub const fn attribute(self) -> Option<&'static str> {
        match self {
            Theme::Auto => None,
            Theme::Dark => Some("dark"),
            Theme::Light => Some("light"),
        }
    }

    /// The short name of the choice (the visible part of the toggle on a phone).
    pub const fn name(self) -> &'static str {
        match self {
            Theme::Auto => "auto",
            Theme::Dark => "dark",
            Theme::Light => "light",
        }
    }

    /// The label of the toggle button.
    pub const fn label(self) -> &'static str {
        match self {
            Theme::Auto => "Theme: auto",
            Theme::Dark => "Theme: dark",
            Theme::Light => "Theme: light",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cycle_visits_every_theme_and_returns() {
        let mut t = Theme::default();
        let mut seen = vec![t];
        for _ in 0..3 {
            t = t.next();
            seen.push(t);
        }
        assert_eq!(seen, [Theme::Auto, Theme::Dark, Theme::Light, Theme::Auto]);
    }

    #[test]
    fn the_label_is_the_prefix_and_the_name_for_every_theme() {
        for t in [Theme::Auto, Theme::Dark, Theme::Light] {
            assert_eq!(t.label(), format!("Theme: {}", t.name()));
        }
    }

    #[test]
    fn attributes_match_the_stylesheet_selectors() {
        assert_eq!(Theme::Auto.attribute(), None);
        assert_eq!(Theme::Dark.attribute(), Some("dark"));
        assert_eq!(Theme::Light.attribute(), Some("light"));
        let css = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/style/app.css"))
            .expect("css");
        assert!(css.contains(r#"[data-theme="dark"]"#));
        assert!(css.contains(r#"[data-theme="light"]"#));
    }
}
