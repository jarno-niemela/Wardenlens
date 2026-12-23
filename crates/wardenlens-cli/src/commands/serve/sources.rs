//! Which event source a camera gets (ADR 0012 section 3): one decision per camera, made at
//! start-up from the catalogue entry of its model, never from its id (ARCH-7).

use tokio::sync::watch;
use wardenlens_baichuan::Target;
use wardenlens_core::camera::{Credential, Host};
use wardenlens_core::catalogue::CatalogueEntry;
use wardenlens_core::config::Config;
use wardenlens_core::events::EventSource;
use wardenlens_core::mode::Mode;
use wardenlens_egress::{SystemResolver, TokioConnector};
use wardenlens_index::CameraRecord;
use wardenlens_ingest::{InstantClock, SplitMixJitter};
use wardenlens_onvif::{OnvifClient, PullPointSource};

use super::credentials::{VaultCredentials, VaultFile};
use crate::commands::camera::{EventChannel, event_channel};
use crate::wiring::{
    BaichuanEvents, BaichuanParts, CameraEvents, EventInput, FingerprintKey,
    FingerprintKeyUnavailable, SystemClock,
};

/// The ONVIF driver of ADR 0007 section 7 on the camera's host and the ONVIF port of its catalogue
/// entry, with the camera's login (the same Camera Account the stream uses, ADR 0002). Its
/// credential copy stays in-process like the stream's.
type OnvifSource = PullPointSource<SystemClock, InstantClock, SplitMixJitter>;

/// The Baichuan driver of ADR 0012 5.1. It reads the login from the vault at every attempt.
type BaichuanSource =
    BaichuanEvents<TokioConnector<SystemResolver>, VaultCredentials, SystemClock, InstantClock>;

/// The event source of one camera.
pub(crate) type ServeSource = CameraEvents<OnvifSource, BaichuanSource>;

/// The channel number of a single camera's own events (`docs/protocols/baichuan.md` 7.3).
const OWN_CHANNEL: u16 = 0;

/// What every event source of a run is built from.
pub(super) struct Sources<'a> {
    catalogue: &'a [CatalogueEntry],
    /// The connector of the Baichuan sources. The ONVIF client, ingest and the commands move
    /// onto it with #351 to #353.
    connector: TokioConnector<SystemResolver>,
    credentials: VaultCredentials,
    /// `None` when it could not be made: then no Baichuan source is built (ADR 0012 5.4: without
    /// it a refusal could not be remembered, so no login is sent).
    key: Option<FingerprintKey>,
    mono: InstantClock,
}

impl<'a> Sources<'a> {
    /// `mono` is the origin of the event clock, shared with the engine. A `key` that could not be
    /// made is logged and costs the Baichuan sources only.
    pub(super) fn new(
        config: &Config,
        catalogue: &'a [CatalogueEntry],
        mono: InstantClock,
        key: Result<FingerprintKey, FingerprintKeyUnavailable>,
    ) -> Self {
        let key = key
            .inspect_err(|e| tracing::error!(error = %e, "no Baichuan event source can be built until the service restarts"))
            .ok();
        // The default mode of ADR 0014, until #357 passes the receiver of the effective mode
        // here. The sender is dropped: a connector then keeps the last mode.
        let (_, mode) = watch::channel(Mode::Privacy);
        Self {
            catalogue,
            connector: TokioConnector::new(mode, SystemResolver),
            credentials: VaultCredentials::new(VaultFile::new(config)),
            key,
            mono,
        }
    }

    /// The camera's event source, or none and the one log line that says so. `position` seeds
    /// the retry jitter.
    pub(super) fn build(
        &self,
        record: &CameraRecord,
        (host, credential): (&Host, Option<&Credential>),
        position: usize,
    ) -> Option<EventInput<ServeSource>> {
        let camera = record.id();
        let seed = u64::try_from(position).unwrap_or(0)
            ^ u64::try_from(crate::wiring::wall_now().as_unix_millis()).unwrap_or(0);
        let (channel, source) = match event_channel(self.catalogue, record.model()) {
            EventChannel::Onvif(port) => {
                let client = OnvifClient::new(host.clone(), port, credential.cloned());
                let source = PullPointSource::new(
                    client,
                    camera.clone(),
                    SystemClock,
                    self.mono,
                    SplitMixJitter::new(seed),
                );
                (EventSource::Onvif, CameraEvents::Onvif(source))
            }
            EventChannel::Baichuan(port) => {
                let Some(key) = &self.key else {
                    tracing::warn!(camera = %camera, "no event source: the key of the camera-credential fingerprints could not be made");
                    return None;
                };
                let source = BaichuanEvents::new(BaichuanParts {
                    target: Target {
                        camera: camera.clone(),
                        host: host.clone(),
                        port,
                        channel: OWN_CHANNEL,
                    },
                    connector: self.connector.for_camera(camera.clone()),
                    credentials: self.credentials.clone(),
                    key: key.clone(),
                    wall: SystemClock,
                    mono: self.mono,
                    seed,
                });
                (
                    EventSource::Baichuan,
                    CameraEvents::Baichuan(Box::new(source)),
                )
            }
            EventChannel::NotListed => {
                tracing::info!(camera = %camera, "no event source: the catalogue entry of the camera's model lists no events of a kind that is supported (ONVIF, Baichuan)");
                return None;
            }
            EventChannel::NoPort => {
                tracing::warn!(camera = %camera, "no event source: the catalogue entry of the camera's model lists Baichuan events but no Baichuan port");
                return None;
            }
            EventChannel::Unlisted => {
                tracing::info!(camera = %camera, "no event source: the camera's model has no catalogue entry");
                return None;
            }
        };
        Some(EventInput {
            camera: camera.clone(),
            channel,
            source,
        })
    }
}

#[cfg(test)]
mod tests;
