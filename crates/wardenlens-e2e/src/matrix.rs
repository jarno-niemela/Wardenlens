//! The ten-shot matrix (ADR 0011 section 7): widths 360, 768, 1280, 1920 and 2560 at height 800, light and
//! dark, in one browser. Each shot runs the whole sequence of section 5 item 6 (the combined re-wait for the
//! view, the page's own checks, the freeze, shot A, 12 frames, shot B) and shot B is compared with its
//! baseline; no wait is shared between shots.

use std::path::PathBuf;

use crate::baseline::{
    BaselineError, Baselines, MATRIX_THEMES, MATRIX_WIDTHS, Outcome, baseline_name,
};
use crate::error::Error;
use crate::fixture::Fixture;
use crate::waits::Theme;

/// Prints the files a bless wrote (the harness never writes a baseline silently).
#[expect(
    clippy::print_stderr,
    reason = "a bless prints each file it wrote (ADR 0011 section 6); the developer runs it by hand"
)]
pub fn report_blessed(written: &[PathBuf]) {
    for path in written {
        eprintln!("wardenlens-e2e: blessed {}", path.display());
    }
}

impl Fixture {
    /// The Chrome version string this fixture's browser reported, the one the sidecars are compared with.
    #[must_use]
    pub fn chrome_version(&self) -> &str {
        &self.browser().install().version.full
    }

    /// The baselines of this run: the committed ones, failures into `<target>/e2e`, blessing as the
    /// environment says, this browser's version.
    ///
    /// # Errors
    ///
    /// [`BaselineError::BlessInCi`] (as [`Error::Baseline`]); the environment errors of reading the variables.
    pub fn baselines(&self) -> Result<Baselines, Error> {
        let env = crate::browser::env_from_os(std::env::vars_os())?;
        Ok(Baselines::from_env(
            crate::paths::diff_dir(&env),
            self.chrome_version(),
        )?)
    }

    /// Runs the ten shots of `page` in order. For each: the view is set and settled, `each(self, width,
    /// theme)` runs the page's own checks, the shot is taken and compared with `<page>.<width>.<theme>`.
    /// Every shot is run and checked even after one failed; the failures are reported together.
    ///
    /// # Errors
    ///
    /// The first error of `each`, the view or the shot ends the run at once (the browser is not in a state to
    /// go on); the baseline failures of the ten are joined into one [`BaselineError::Differs`].
    pub async fn matrix(
        &self,
        page: &str,
        baselines: &Baselines,
        each: impl AsyncFn(&Self, u32, Theme) -> Result<(), Error>,
    ) -> Result<Vec<Outcome>, Error> {
        let mut outcomes = Vec::new();
        let mut failures = Vec::new();
        for width in MATRIX_WIDTHS {
            for theme in MATRIX_THEMES {
                self.set_view(width, theme).await?;
                each(self, width, theme).await?;
                let png = self.shoot().await?;
                match baselines.check(&baseline_name(page, width, theme), &png) {
                    Ok(outcome) => {
                        if let Outcome::Blessed(written) = &outcome {
                            report_blessed(written);
                        }
                        outcomes.push(outcome);
                    }
                    Err(e) => failures.push(e.to_string()),
                }
            }
        }
        if failures.is_empty() {
            Ok(outcomes)
        } else {
            Err(BaselineError::Differs {
                message: failures.join("\n"),
            }
            .into())
        }
    }
}
