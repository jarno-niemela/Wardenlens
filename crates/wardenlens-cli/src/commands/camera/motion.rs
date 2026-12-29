//! `camera motion`: shows and changes how motion is detected in the video of a camera (ADR 0019
//! section 6). The settings are in the registry; the vault is not opened.

use wardenlens_core::camera::CameraId;
use wardenlens_core::config::Config;
use wardenlens_core::motion::{
    BuiltDevice, BuiltMethod, CameraMotion, ChannelFault, Detection, Fallback, MotionSettings,
    MotionSettingsEdit, Setting,
};
use wardenlens_index::MotionSettingsChange;

use super::catalogue::camera_motion;
use super::{CameraCmdError, catalogue, now, open_existing_index};
use crate::args::CameraMotionArgs;
use crate::terminal::Terminal;

/// Until #849 connects the settings to the service.
const NOT_YET: &str =
    "note: this version stores these settings, but the service does not detect motion itself yet";

/// The value of an option, or an error with the valid ones. What was typed is not repeated.
fn value<T: Setting>(
    option: &'static str,
    text: Option<&String>,
) -> Result<Option<T>, CameraCmdError> {
    let Some(text) = text else {
        return Ok(None);
    };
    let unknown = || {
        let valid: Vec<&str> = T::ALL.iter().map(|v| v.as_str()).collect();
        CameraCmdError::UnknownSetting {
            option,
            valid: valid.join(", "),
        }
    };
    T::from_name(text).map(Some).ok_or_else(unknown)
}

pub(super) fn motion(
    config: &Config,
    args: &CameraMotionArgs,
    term: &mut impl Terminal,
) -> Result<(), CameraCmdError> {
    let id = CameraId::new(&args.id).map_err(CameraCmdError::Camera)?;
    let edit = MotionSettingsEdit {
        detect: value("--detect", args.detect.as_ref())?,
        method: value("--method", args.method.as_ref())?,
        sensitivity: value("--sensitivity", args.sensitivity.as_ref())?,
        device: value("--device", args.device.as_ref())?,
    };
    let stamp = now()?;
    let mut index = open_existing_index(config)?.ok_or(CameraCmdError::NotFound)?;
    let entries = catalogue().map_err(CameraCmdError::Catalogue)?;
    let camera = index
        .get_camera(&id, &entries)
        .map_err(CameraCmdError::Index)?
        .ok_or(CameraCmdError::NotFound)?;
    let record = camera.record();
    let of_camera = camera_motion(&entries, record.model(), &record.streams().main);

    let settings = if edit == MotionSettingsEdit::default() {
        let stored = index
            .motion_settings(&id)
            .map_err(CameraCmdError::Index)?
            .ok_or(CameraCmdError::NotFound)?;
        for name in &stored.unknown {
            writeln!(
                term.err(),
                "warning: the stored value of {name} is not known; its default is used"
            )
            .map_err(CameraCmdError::Output)?;
        }
        stored.settings
    } else {
        let change = index
            .edit_motion_settings(&id, edit, stamp)
            .map_err(CameraCmdError::Index)?
            .ok_or(CameraCmdError::NotFound)?;
        log_change(&id, &change);
        if change.changed().next().is_none() {
            writeln!(term.out(), "{id}: nothing to change").map_err(CameraCmdError::Output)?;
        }
        change.new
    };
    show(&id, settings, of_camera, term).map_err(CameraCmdError::Output)
}

/// One line per setting that changed, because a change can blind a camera.
fn log_change(id: &CameraId, change: &MotionSettingsChange) {
    for c in change.changed() {
        tracing::info!(by = "cli", camera = %id, setting = c.name, old = c.old, new = c.new, "a motion setting was changed");
    }
}

fn show(
    id: &CameraId,
    settings: MotionSettings,
    camera: CameraMotion,
    term: &mut impl Terminal,
) -> std::io::Result<()> {
    let choice = settings.detector();
    let method = match choice.method {
        BuiltMethod::Average => "average",
    };
    let device = match choice.device {
        BuiltDevice::Cpu => "cpu",
    };
    let instead = |fallback: Option<Fallback>, used: &str| match fallback {
        None => String::new(),
        Some(Fallback::NotBuilt) => {
            format!(" (not in this version yet: {used} is used until an update brings it)")
        }
    };
    let out = term.out();
    writeln!(out, "{id}")?;
    writeln!(
        out,
        "  detect       {}{}",
        settings.detect.as_str(),
        reason(settings.detect.decide(camera))
    )?;
    writeln!(
        out,
        "  method       {}{}",
        settings.method.as_str(),
        instead(choice.method_fallback, method)
    )?;
    writeln!(out, "  sensitivity  {}", settings.sensitivity.as_str())?;
    writeln!(
        out,
        "  device       {}{}",
        settings.device.as_str(),
        instead(choice.device_fallback, device)
    )?;
    writeln!(term.err(), "{NOT_YET}")
}

/// What `auto` means for the camera.
fn reason(detection: Detection) -> &'static str {
    match detection {
        Detection::SetOn | Detection::SetOff => "",
        Detection::NoCameraEvents => {
            " (on for this camera: the catalogue lists no motion events that the service gets from it)"
        }
        Detection::CameraReports => " (off for this camera: it reports motion itself)",
        Detection::ChannelUnusable(ChannelFault::NoPort) => {
            " (off for this camera: it reports motion itself, but the catalogue names no port for that)"
        }
        Detection::ChannelUnusable(ChannelFault::NoChannelNumber) => {
            " (off for this camera: it reports motion itself, but its channel number is not known)"
        }
        Detection::ChannelUnusable(ChannelFault::NoPassword) => {
            " (off for this camera: it reports motion itself, but no password is stored for it)"
        }
    }
}
