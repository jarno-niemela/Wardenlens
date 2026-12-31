//! `camera motion`: shows and changes how motion is detected in the video of a camera (ADR 0019
//! section 6). The settings are in the registry. The vault is only asked whether the camera has a
//! login, to say what `auto` means for it; without a usable vault all else works.

use wardenlens_core::camera::CameraId;
use wardenlens_core::config::Config;
use wardenlens_core::entry::EntryKind;
use wardenlens_core::motion::{
    BuiltDevice, BuiltMethod, ChannelFault, Detection, Fallback, MotionDetect, MotionSettings,
    MotionSettingsEdit, Setting,
};
use wardenlens_index::MotionSettingsChange;
use wardenlens_vault::Vault;

use super::catalogue::{StoredLogin, camera_motion};
use super::{CameraCmdError, catalogue, load_key, now, open_existing_index, vault_path};
use crate::args::CameraMotionArgs;
use crate::terminal::Terminal;

/// Until #849 connects the settings to the service.
const NOT_YET: &str =
    "note: this version stores these settings, but the service does not detect motion itself yet";

/// What the owner has to know who chooses the difference (`docs/deploy.md`).
const MISSES_SLOW: &str = "note: the method difference can miss slow movement and somebody who walks towards or away from the camera; average does not have this weakness to that degree";

/// The same for the census.
const NOISE_AND_FAINT: &str = "note: the method census can take noise at night for movement, and can miss somebody who hardly stands out; average does not have these weaknesses to that degree";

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
    // Last, so that a vault that is in use or damaged never holds up a change.
    let login = match settings.detect {
        MotionDetect::Auto => stored_login(config, &id),
        MotionDetect::On | MotionDetect::Off => StoredLogin::NotChecked,
    };
    let of_camera = camera_motion(&entries, record.model(), &record.streams().main, login);
    let detect = reason(settings.detect.decide(of_camera), login);
    show(&id, settings, detect, term).map_err(CameraCmdError::Output)
}

/// Whether the vault has a login for the camera. Why it cannot be read is not told: the message could
/// name an entry.
fn stored_login(config: &Config, id: &CameraId) -> StoredLogin {
    let look = || {
        let entry = id.entry_id(EntryKind::Credential).ok()?;
        let key = load_key(config.key_file()).ok()?;
        let vault = Vault::open(&vault_path(config), key).ok()?;
        vault.get(&entry).ok()
    };
    match look() {
        Some(Some(_)) => StoredLogin::Present,
        Some(None) => StoredLogin::Missing,
        None => StoredLogin::NotChecked,
    }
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
    detect: &str,
    term: &mut impl Terminal,
) -> std::io::Result<()> {
    let choice = settings.detector();
    let (method, weakness) = match choice.method {
        BuiltMethod::Difference => ("difference", Some(MISSES_SLOW)),
        BuiltMethod::Average => ("average", None),
        BuiltMethod::Census => ("census", Some(NOISE_AND_FAINT)),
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
    writeln!(out, "  detect       {}{}", settings.detect.as_str(), detect)?;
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
    if let Some(weakness) = weakness {
        writeln!(term.err(), "{weakness}")?;
    }
    writeln!(term.err(), "{NOT_YET}")
}

/// What `auto` means for the camera. It says that the camera reports motion only if nothing that is
/// known speaks against it.
fn reason(detection: Detection, login: StoredLogin) -> &'static str {
    match detection {
        Detection::SetOn | Detection::SetOff => "",
        Detection::NoCameraEvents => {
            " (on for this camera: the catalogue lists no motion events that the service gets from it)"
        }
        Detection::CameraReports => match login {
            StoredLogin::Present => " (off for this camera: it reports motion itself)",
            StoredLogin::Missing => {
                " (off for this camera: the catalogue lists motion events of its own; no password is stored, and not every camera sends them without one)"
            }
            StoredLogin::NotChecked => {
                " (off for this camera: the catalogue lists motion events of its own; whether a password is stored was not checked)"
            }
        },
        Detection::ChannelUnusable(ChannelFault::NoPort) => {
            " (off for this camera: the catalogue lists motion events of its own, but no port for them)"
        }
        Detection::ChannelUnusable(ChannelFault::NoChannelNumber) => {
            " (off for this camera: the catalogue lists motion events of its own, but its channel number is not known)"
        }
        Detection::ChannelUnusable(ChannelFault::NoPassword) => {
            " (off for this camera: the catalogue lists motion events of its own, but no password is stored for it)"
        }
    }
}
