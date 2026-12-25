//! What the event service runs: a [`SignalSource`] that can also be closed, and the one enum over
//! the drivers this build has (ADR 0004 section 1: generics and enums, never `dyn`).

use std::future::Future;

use wardenlens_core::events::{SignalSource, SourceError, SourceItem};

/// An event source the service can end cleanly.
pub(crate) trait EventDriver: SignalSource {
    /// Ends the camera session on a clean stop, within a bound the driver sets (it counts against
    /// the shutdown deadline). The default does nothing: dropping the source is enough.
    fn close(&mut self) -> impl Future<Output = ()> + Send {
        std::future::ready(())
    }
}

/// The event source of one camera: which driver was chosen for it. A driver that is added later
/// is a variant here.
pub(crate) enum CameraEvents<O, B, D> {
    /// ONVIF `PullPoint`.
    Onvif(O),
    /// Reolink Baichuan push; boxed because it is larger than the first.
    Baichuan(Box<B>),
    /// Dahua CGI `eventManager`; boxed like Baichuan.
    Dahua(Box<D>),
}

impl<O, B, D> SignalSource for CameraEvents<O, B, D>
where
    O: SignalSource + Send,
    B: SignalSource + Send,
    D: SignalSource + Send,
{
    async fn next(&mut self) -> Result<SourceItem, SourceError> {
        match self {
            Self::Onvif(s) => s.next().await,
            Self::Baichuan(s) => s.next().await,
            Self::Dahua(s) => s.next().await,
        }
    }
}

impl<O, B, D> EventDriver for CameraEvents<O, B, D>
where
    O: SignalSource + Send,
    B: EventDriver + Send,
    D: EventDriver + Send,
{
    async fn close(&mut self) {
        match self {
            // The PullPoint driver has no farewell: its subscription expires on the camera.
            Self::Onvif(_) => {}
            Self::Baichuan(s) => s.close().await,
            Self::Dahua(s) => s.close().await,
        }
    }
}
