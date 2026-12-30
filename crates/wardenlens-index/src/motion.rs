//! How motion is detected in the video of each camera (ADR 0019 section 6; ticket #848).
//!
//! Four columns of `cameras`. Only this module reads them, so **a value that this build does not
//! know costs that one setting of that one camera**: the camera is still listed, and its default is
//! used in place of the value ([`StoredMotionSettings`]). The CHECKs of the schema refuse such a value,
//! so only a tool that ignores them can write one. It stays until the next change of a setting of the
//! camera, and stops no later migration, because those run without the CHECKs (`migrate::run`).
//!
//! The settings belong to the id. They stay when the model, the port, a stream or the host changes
//! (`camera add`, `import`), and they go when the camera is removed.

use rusqlite::params;
use rusqlite::types::ValueRef;
use wardenlens_core::camera::CameraId;
use wardenlens_core::motion::{MotionSettings, MotionSettingsEdit, Setting};
use wardenlens_core::time::UnixMs;

use crate::error::IndexError;
use crate::{Index, sql};

/// The motion settings of a camera as they are stored.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use = "a setting that could not be read has to be reported"]
pub struct StoredMotionSettings {
    /// The settings to use. One that could not be read has its default.
    pub settings: MotionSettings,
    /// The [names](Setting::NAME) of those that could not be read. Whoever uses the settings warns
    /// about them.
    pub unknown: Vec<&'static str>,
}

/// What [`Index::edit_motion_settings`] did to the settings of a camera.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use = "every change is logged"]
pub struct MotionSettingsChange {
    /// The settings before.
    pub old: StoredMotionSettings,
    /// The settings now.
    pub new: MotionSettings,
}

/// One setting that has another value now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChangedSetting {
    /// Its [name](Setting::NAME).
    pub name: &'static str,
    /// The value before; `unknown` if it could not be read.
    pub old: &'static str,
    /// The value now.
    pub new: &'static str,
}

impl MotionSettingsChange {
    /// The settings that changed, for the log. Empty if nothing did.
    pub fn changed(&self) -> impl Iterator<Item = ChangedSetting> + '_ {
        let old = self.old.settings.named().into_iter();
        old.zip(self.new.named())
            .map(|((name, old), (_, new))| ChangedSetting {
                name,
                old: if self.old.unknown.contains(&name) {
                    "unknown"
                } else {
                    old
                },
                new,
            })
            .filter(|c| c.old != c.new)
    }
}

/// The setting in a column; its default, and its name in `unknown`, if the value is none of its.
fn setting_col<T: Setting + Default>(value: ValueRef<'_>, unknown: &mut Vec<&'static str>) -> T {
    let text = match value {
        ValueRef::Text(bytes) => std::str::from_utf8(bytes).ok(),
        _ => None,
    };
    text.and_then(T::from_name).unwrap_or_else(|| {
        unknown.push(T::NAME);
        T::default()
    })
}

fn read(
    db: &sql::Db,
    id: &CameraId,
    op: &'static str,
) -> Result<Option<StoredMotionSettings>, IndexError> {
    let mut stmt = sql::prepare(db, sql::MOTION_SETTINGS).map_err(IndexError::sqlite(op))?;
    let mut rows = stmt.query([id.as_str()]).map_err(IndexError::sqlite(op))?;
    let Some(row) = rows.next().map_err(IndexError::sqlite(op))? else {
        return Ok(None);
    };
    let col = |i| row.get_ref(i).map_err(IndexError::sqlite(op));
    let mut unknown = Vec::new();
    let settings = MotionSettings {
        detect: setting_col(col(0)?, &mut unknown),
        method: setting_col(col(1)?, &mut unknown),
        sensitivity: setting_col(col(2)?, &mut unknown),
        device: setting_col(col(3)?, &mut unknown),
    };
    Ok(Some(StoredMotionSettings { settings, unknown }))
}

impl Index {
    /// The motion settings of the camera `id`; `None` when it is not registered.
    ///
    /// # Errors
    /// [`IndexError::Busy`], [`IndexError::Sqlite`]. A value that is not known is no error here: see
    /// [`StoredMotionSettings::unknown`].
    pub fn motion_settings(
        &self,
        id: &CameraId,
    ) -> Result<Option<StoredMotionSettings>, IndexError> {
        read(&self.conn, id, "read motion settings")
    }

    /// Changes the motion settings of the camera `id` and returns the old and the new ones; `None`
    /// when it is not registered. Reading and writing are one write transaction, so the old values
    /// are those that were replaced. Its motion mask and registration stay.
    ///
    /// Nothing is written when nothing changes. A stored value that is not known is always replaced,
    /// by the new value or by the default that was used in its place.
    ///
    /// # Errors
    /// [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn edit_motion_settings(
        &mut self,
        id: &CameraId,
        edit: MotionSettingsEdit,
        now: UnixMs,
    ) -> Result<Option<MotionSettingsChange>, IndexError> {
        let op = "edit motion settings";
        let mut change = None;
        sql::write_tx_opt(&mut self.conn, op, |w| {
            let Some(old) = read(w.read_conn(), id, op)? else {
                return Ok(None);
            };
            let new = edit.apply(old.settings);
            let is_same = change
                .insert(MotionSettingsChange { old, new })
                .changed()
                .next()
                .is_none();
            if is_same {
                return Ok(None);
            }
            let [detect, method, sensitivity, device] = new.named().map(|(_, value)| value);
            w.write(
                sql::SET_MOTION_SETTINGS,
                params![
                    id.as_str(),
                    detect,
                    method,
                    sensitivity,
                    device,
                    now.as_i64()
                ],
            )
            .map_err(IndexError::sqlite(op))?;
            Ok(Some(()))
        })?;
        Ok(change)
    }
}
