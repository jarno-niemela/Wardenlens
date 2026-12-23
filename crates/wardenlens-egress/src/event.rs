//! The one `egress` log event of a request (ADR 0014 4.3).

use wardenlens_core::camera::CameraId;
use wardenlens_core::config::bind::BindClass;
use wardenlens_core::mode::{Decision, EgressPurpose, Mode};

/// What was decided about a request.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Verdict {
    /// Allowed; the class is that of the address tried first.
    Allow(BindClass),
    /// The purpose, or the class of an answer, needs a higher mode.
    DenyMode(Mode),
    /// No row of the purpose admits the target. `None` when no address was looked at.
    DenyClass(Option<BindClass>),
    /// The resolver gave no list that could be judged.
    DenyAnswers,
}

impl Verdict {
    /// The verdict on one address of class `class`.
    pub(crate) const fn of(decision: Decision, class: BindClass) -> Self {
        match decision {
            Decision::Allow => Self::Allow(class),
            Decision::DenyMode { needed } => Self::DenyMode(needed),
            Decision::DenyClass { class } => Self::DenyClass(Some(class)),
        }
    }
}

/// Logs the event when dropped: after the connection was made or failed, and also when the caller
/// drops the request while it connects, so an attempt that opened a socket is always in the log.
///
/// The fields are a closed list. There is none for a host, an address or a port.
pub(crate) struct EgressEvent<'a> {
    pub(crate) purpose: EgressPurpose,
    pub(crate) camera: Option<&'a CameraId>,
    pub(crate) verdict: Verdict,
}

impl Drop for EgressEvent<'_> {
    fn drop(&mut self) {
        let purpose = self.purpose.as_str();
        let camera = self.camera.map(CameraId::as_str);
        match self.verdict {
            Verdict::Allow(class) => {
                tracing::info!(purpose, camera, decision = "allow", ?class, "egress");
            }
            Verdict::DenyMode(needed) => {
                let needed = needed.as_str();
                tracing::warn!(purpose, camera, decision = "deny_mode", needed, "egress");
            }
            Verdict::DenyClass(class) => {
                let class = class.map(tracing::field::debug);
                tracing::warn!(purpose, camera, decision = "deny_class", class, "egress");
            }
            Verdict::DenyAnswers => {
                tracing::warn!(purpose, camera, decision = "deny_answers", "egress");
            }
        }
    }
}
