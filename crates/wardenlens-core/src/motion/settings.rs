//! How motion is detected in the video of one camera (ADR 0019 section 6).
//!
//! | setting | values | default |
//! |---|---|---|
//! | [`MotionDetect`] | `auto`, `on`, `off` | `auto`: [on](MotionDetect::decide) if the camera gives no motion events |
//! | [`MotionMethod`] | `difference`, `average`, `mixture`, `census`, `flow` | `average` |
//! | [`Sensitivity`] | `low`, `medium`, `high` | `medium` |
//! | [`MotionDevice`] | `auto`, `cpu`, `gpu` | `auto`, which is the CPU for now |
//!
//! Every value has one spelling, the same in the index, on the command line, in the log and in the
//! API: [`Setting::as_str`].
//!
//! A value can be set before this build can do it. It is kept, so that it works after an update,
//! and [`MotionSettings::detector`] says what is used until then, and why.

use super::rules::Sensitivity;

/// A setting: a closed list of values with one spelling each.
pub trait Setting: Copy + Eq + 'static {
    /// The name of the setting, as in the index and the log.
    const NAME: &'static str;
    /// Every value.
    const ALL: &'static [Self];

    /// The spelling of the value.
    #[must_use]
    fn as_str(self) -> &'static str;

    /// The value that is spelled exactly like `text`: no other case, no blanks.
    #[must_use]
    fn from_name(text: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|v| v.as_str() == text)
    }
}

/// Whether Wardenlens looks for motion in the video of a camera itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MotionDetect {
    /// Only if the camera gives no motion events.
    #[default]
    Auto,
    /// Always.
    On,
    /// Never.
    Off,
}

impl Setting for MotionDetect {
    const NAME: &'static str = "motion_detect";
    const ALL: &'static [Self] = &[Self::Auto, Self::On, Self::Off];

    fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::On => "on",
            Self::Off => "off",
        }
    }
}

/// How the active cells of a picture are found (ADR 0019 section 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MotionMethod {
    /// Against the two pictures before.
    Difference,
    /// Against the running average.
    #[default]
    Average,
    /// Against a mixture of Gaussians per pixel.
    Mixture,
    /// Texture instead of brightness.
    Census,
    /// Blocks that travel.
    Flow,
}

impl Setting for MotionMethod {
    const NAME: &'static str = "motion_method";
    const ALL: &'static [Self] = &[
        Self::Difference,
        Self::Average,
        Self::Mixture,
        Self::Census,
        Self::Flow,
    ];

    fn as_str(self) -> &'static str {
        match self {
            Self::Difference => "difference",
            Self::Average => "average",
            Self::Mixture => "mixture",
            Self::Census => "census",
            Self::Flow => "flow",
        }
    }
}

impl Setting for Sensitivity {
    const NAME: &'static str = "motion_sensitivity";
    const ALL: &'static [Self] = &[Self::Low, Self::Medium, Self::High];

    fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

/// Where the method runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MotionDevice {
    /// Wardenlens chooses. That is the CPU until a measurement shows where a GPU is
    /// better (ADR 0019 section 5).
    #[default]
    Auto,
    /// The CPU.
    Cpu,
    /// The GPU, or the CPU while no GPU can be used.
    Gpu,
}

impl Setting for MotionDevice {
    const NAME: &'static str = "motion_device";
    const ALL: &'static [Self] = &[Self::Auto, Self::Cpu, Self::Gpu];

    fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Cpu => "cpu",
            Self::Gpu => "gpu",
        }
    }
}

/// The settings of one camera. The default is that of every new camera.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct MotionSettings {
    /// Whether to look for motion.
    pub detect: MotionDetect,
    /// How to find it.
    pub method: MotionMethod,
    /// How large something must be to count.
    pub sensitivity: Sensitivity,
    /// Where to compute.
    pub device: MotionDevice,
}

impl MotionSettings {
    /// Name and value of every setting, in the order of the table above.
    #[must_use]
    pub fn named(self) -> [(&'static str, &'static str); 4] {
        fn of<T: Setting>(value: T) -> (&'static str, &'static str) {
            (T::NAME, value.as_str())
        }
        [
            of(self.detect),
            of(self.method),
            of(self.sensitivity),
            of(self.device),
        ]
    }

    /// What this build uses for these settings.
    #[must_use]
    pub const fn detector(self) -> DetectorChoice {
        let (method, method_fallback) = match self.method {
            MotionMethod::Difference => (BuiltMethod::Difference, None),
            MotionMethod::Average => (BuiltMethod::Average, None),
            MotionMethod::Census => (BuiltMethod::Census, None),
            MotionMethod::Mixture | MotionMethod::Flow => {
                (BuiltMethod::Average, Some(Fallback::NotBuilt))
            }
        };
        DetectorChoice {
            method,
            method_fallback,
            device: BuiltDevice::Cpu,
            device_fallback: match self.device {
                MotionDevice::Auto | MotionDevice::Cpu => None,
                MotionDevice::Gpu => Some(Fallback::NotBuilt),
            },
        }
    }
}

/// A change of some settings. `None` leaves a setting as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MotionSettingsEdit {
    /// The new [`MotionSettings::detect`].
    pub detect: Option<MotionDetect>,
    /// The new [`MotionSettings::method`].
    pub method: Option<MotionMethod>,
    /// The new [`MotionSettings::sensitivity`].
    pub sensitivity: Option<Sensitivity>,
    /// The new [`MotionSettings::device`].
    pub device: Option<MotionDevice>,
}

impl MotionSettingsEdit {
    /// `old` with this change.
    #[must_use]
    pub fn apply(self, old: MotionSettings) -> MotionSettings {
        MotionSettings {
            detect: self.detect.unwrap_or(old.detect),
            method: self.method.unwrap_or(old.method),
            sensitivity: self.sensitivity.unwrap_or(old.sensitivity),
            device: self.device.unwrap_or(old.device),
        }
    }
}

/// A method that this build has. A new one does not compile until every user of the list builds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuiltMethod {
    /// [`Difference`](super::Difference).
    Difference,
    /// [`Average`](super::Average).
    Average,
    /// [`Census`](super::Census).
    Census,
}

/// A device that this build can use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuiltDevice {
    /// The CPU.
    Cpu,
}

/// Why something else is used than what is set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Fallback {
    /// This build does not have it.
    NotBuilt,
}

/// The detector to run for a camera.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DetectorChoice {
    /// The method to run.
    pub method: BuiltMethod,
    /// Why that is not the method that is set.
    pub method_fallback: Option<Fallback>,
    /// Where to run it.
    pub device: BuiltDevice,
    /// Why that is not the device that is set.
    pub device_fallback: Option<Fallback>,
}

/// What the catalogue and the login say about the motion events of a camera.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CameraMotion {
    /// Wardenlens gets none: the model has no catalogue entry, or the entry lists no motion
    /// events on the channel that is used.
    None,
    /// The camera reports motion.
    Reported,
    /// The camera would report motion, but its channel cannot be used.
    Unusable(ChannelFault),
}

/// What an event channel lacks. Someone has to repair it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChannelFault {
    /// The catalogue entry lists the events, but not the port.
    NoPort,
    /// The channel number of the camera is not known.
    NoChannelNumber,
    /// No password is stored for the camera.
    NoPassword,
}

/// Whether Wardenlens looks for motion in the video of a camera, and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Detection {
    /// On, because it is set so.
    SetOn,
    /// Off, because it is set so.
    SetOff,
    /// On: the camera gives no motion events.
    NoCameraEvents,
    /// Off: the camera reports motion itself.
    CameraReports,
    /// Off, although no motion events come either: the channel for them has to be repaired.
    ChannelUnusable(ChannelFault),
}

impl Detection {
    /// Whether it is on.
    #[must_use]
    pub const fn is_on(self) -> bool {
        match self {
            Self::SetOn | Self::NoCameraEvents => true,
            Self::SetOff | Self::CameraReports | Self::ChannelUnusable(_) => false,
        }
    }
}

impl MotionDetect {
    /// Whether detection is on for a camera with these motion events of its own.
    ///
    /// A channel that is listed but cannot be used does not switch it on: that would
    /// hide a fault that can be repaired.
    #[must_use]
    pub const fn decide(self, camera: CameraMotion) -> Detection {
        match (self, camera) {
            (Self::On, _) => Detection::SetOn,
            (Self::Off, _) => Detection::SetOff,
            (Self::Auto, CameraMotion::None) => Detection::NoCameraEvents,
            (Self::Auto, CameraMotion::Reported) => Detection::CameraReports,
            (Self::Auto, CameraMotion::Unusable(fault)) => Detection::ChannelUnusable(fault),
        }
    }
}
