//! The consistency check of the baselines directory (ADR 0011 section 6), split from [`crate::baseline`].

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use crate::baseline::BaselineError;
use crate::baseline_io::io_err;
use crate::error::escape_controls;

/// Lists `dir` and fails on a `.png` no test names, a `.chrome` without its `.png`, a `.png` without its
/// `.chrome`, a name a test uses that has no file, and any other entry (a renamed test cannot leave stale
/// baselines or sidecars behind, ADR 0011 section 6).
///
/// # Errors
///
/// [`BaselineError::Audit`] listing every problem, or [`BaselineError::Io`].
pub fn audit(dir: &Path, used: &[String]) -> Result<(), BaselineError> {
    let mut pngs = BTreeSet::new();
    let mut sidecars = BTreeSet::new();
    let mut problems = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| io_err("listing", dir, e))? {
        let entry = entry.map_err(|e| io_err("listing", dir, e))?;
        let file_name = entry.file_name().to_string_lossy().into_owned();
        let is_file = entry
            .file_type()
            .map_err(|e| io_err("inspecting", &entry.path(), e))?
            .is_file();
        match file_name.rsplit_once('.') {
            Some((stem, "png")) if is_file => {
                pngs.insert(stem.to_owned());
            }
            Some((stem, "chrome")) if is_file => {
                sidecars.insert(stem.to_owned());
            }
            _ => problems.push(format!(
                "{} is not a baseline or a sidecar",
                escape_controls(&file_name)
            )),
        }
    }
    let used: BTreeSet<&String> = used.iter().collect();
    for stem in &pngs {
        if !used.contains(stem) {
            problems.push(format!("{stem}.png is used by no test"));
        }
        if !sidecars.contains(stem) {
            problems.push(format!("{stem}.png has no {stem}.chrome"));
        }
    }
    for stem in &sidecars {
        if !pngs.contains(stem) {
            problems.push(format!("{stem}.chrome has no {stem}.png"));
        }
    }
    for name in used {
        if !pngs.contains(name) {
            problems.push(format!("{name}.png is named by a test and does not exist"));
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(BaselineError::Audit { problems })
    }
}
