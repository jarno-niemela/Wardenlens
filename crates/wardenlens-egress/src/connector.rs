//! [`TokioConnector`]: decide, resolve, vet, connect (ADR 0014 4.2).

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::time::{Instant, timeout_at};
use wardenlens_core::camera::CameraId;
use wardenlens_core::config::bind::classify;
use wardenlens_core::mode::{
    ApprovedAddr, Connector, EgressError, EgressPurpose, EgressRequest, Mode, decide,
};

use crate::event::{EgressEvent, Verdict};
use crate::resolver::{MAX_ANSWERS, Resolver};

/// How long one request may take, the lookup and every connection attempt together. A caller that
/// wants less wraps the call in its own timeout; dropping the call is safe.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// The cloud metadata services, refused for every purpose in every mode (ADR 0014 4.2 step 2a).
/// Compared with the canonical form of an address, so IPv4-mapped spellings match too.
const METADATA: [IpAddr; 4] = [
    IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)),
    IpAddr::V4(Ipv4Addr::new(100, 100, 100, 200)),
    IpAddr::V6(Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254)),
    IpAddr::V6(Ipv6Addr::new(0xfd20, 0x00ce, 0, 0, 0, 0, 0, 0x0254)),
];

/// The production [`Connector`]. It reads the mode for every request, so a change on the watch
/// channel applies to the next one. When the sender is gone, the last mode stays in force.
#[derive(Clone)]
pub struct TokioConnector<R> {
    mode: watch::Receiver<Mode>,
    resolver: R,
    camera: Option<CameraId>,
}

impl<R> fmt::Debug for TokioConnector<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokioConnector")
            .field("camera", &self.camera)
            .finish_non_exhaustive()
    }
}

impl<R: Resolver> TokioConnector<R> {
    /// A connector that obeys the latest value of `mode` and looks names up with `resolver`.
    #[must_use]
    pub const fn new(mode: watch::Receiver<Mode>, resolver: R) -> Self {
        Self {
            mode,
            resolver,
            camera: None,
        }
    }

    /// The same connector for the requests of one camera: its events carry the camera's id. The
    /// id changes nothing about what is allowed.
    #[must_use]
    pub fn for_camera(&self, camera: CameraId) -> Self
    where
        R: Clone,
    {
        Self {
            camera: Some(camera),
            ..self.clone()
        }
    }

    /// Steps 1 to 3: the addresses `request` may use, at least one, in answer order.
    async fn vet(
        &self,
        request: &EgressRequest,
        mode: Mode,
        deadline: Instant,
    ) -> Result<Vetted, Refusal> {
        let purpose = request.purpose;
        purpose.check_mode(mode).map_err(|error| Refusal {
            verdict: Verdict::DenyMode(purpose.min_mode()),
            error,
        })?;
        if datagram_only(purpose) {
            return Err(Refusal {
                verdict: Verdict::DenyClass(None),
                error: EgressError::DatagramOnly { mode, purpose },
            });
        }
        let addrs = self
            .answers(request, mode, deadline)
            .await
            .map_err(|error| Refusal {
                verdict: Verdict::DenyAnswers,
                error,
            })?;
        judge(&addrs, mode, purpose).map(|verdict| Vetted { addrs, verdict })
    }

    /// Step 2: every address of the host in canonical form, at most [`MAX_ANSWERS`].
    async fn answers(
        &self,
        request: &EgressRequest,
        mode: Mode,
        deadline: Instant,
    ) -> Result<Vec<IpAddr>, EgressError> {
        let purpose = request.purpose;
        let host = request.host.expose();
        if let Ok(literal) = host.parse::<IpAddr>() {
            return Ok(vec![literal.to_canonical()]);
        }
        let answers = timeout_at(deadline, self.resolver.resolve(&host))
            .await
            .map_err(|_| EgressError::ResolveTimedOut { mode, purpose })?
            // The resolver's own error may quote the name, so it is not passed on (SEC-6).
            .map_err(|_| EgressError::ResolveFailed { mode, purpose })?;
        if answers.len() > MAX_ANSWERS {
            return Err(EgressError::TooManyAnswers { mode, purpose });
        }
        Ok(answers.iter().map(IpAddr::to_canonical).collect())
    }

    /// Runs steps 1 to 3 and returns the event to log with their result. The caller keeps the
    /// event until the request is over.
    async fn decide(
        &self,
        request: &EgressRequest,
        mode: Mode,
        deadline: Instant,
    ) -> (EgressEvent<'_>, Result<Vec<IpAddr>, EgressError>) {
        let (verdict, result) = match self.vet(request, mode, deadline).await {
            Ok(vetted) => (vetted.verdict, Ok(vetted.addrs)),
            Err(refusal) => (refusal.verdict, Err(refusal.error)),
        };
        let event = EgressEvent {
            purpose: request.purpose,
            camera: self.camera.as_ref(),
            verdict,
        };
        (event, result)
    }

    /// The mode in force now. The watch lock is released before any `.await`.
    fn mode(&self) -> Mode {
        *self.mode.borrow()
    }
}

impl<R: Resolver> Connector for TokioConnector<R> {
    type Stream = TcpStream;

    async fn connect(&self, request: EgressRequest) -> Result<TcpStream, EgressError> {
        let (mode, purpose, deadline) = (self.mode(), request.purpose, deadline());
        let (_event, vetted) = self.decide(&request, mode, deadline).await;
        let vetted = vetted?;
        timeout_at(deadline, dial(&vetted, request.port))
            .await
            .ok()
            .flatten()
            .ok_or(EgressError::Unreachable { mode, purpose })
    }

    /// The lease is for the first answer: a library that dials itself takes one address.
    async fn approve(&self, request: EgressRequest) -> Result<ApprovedAddr, EgressError> {
        let (mode, purpose) = (self.mode(), request.purpose);
        let (_event, vetted) = self.decide(&request, mode, deadline()).await;
        vetted?
            .first()
            .map(|ip| ApprovedAddr::new(SocketAddr::new(*ip, request.port), purpose))
            .ok_or(EgressError::NoAnswers { mode, purpose })
    }
}

struct Vetted {
    addrs: Vec<IpAddr>,
    verdict: Verdict,
}

struct Refusal {
    verdict: Verdict,
    error: EgressError,
}

/// Step 3: `Allow` with the class of the first address if every address passes, else the first
/// refusal. No address at all is a refusal too. The metadata addresses come first because `decide` sees only their class.
fn judge(addrs: &[IpAddr], mode: Mode, purpose: EgressPurpose) -> Result<Verdict, Refusal> {
    if let Some(ip) = addrs.iter().find(|ip| METADATA.contains(ip)) {
        return Err(Refusal {
            verdict: Verdict::DenyClass(Some(classify(*ip))),
            error: EgressError::DeniedMetadata { mode, purpose },
        });
    }
    let mut first = None;
    for ip in addrs {
        let class = classify(*ip);
        let decision = decide(mode, purpose, class);
        let verdict = Verdict::of(decision, class);
        decision
            .into_result(mode, purpose)
            .map_err(|error| Refusal { verdict, error })?;
        first.get_or_insert(verdict);
    }
    first.ok_or(Refusal {
        verdict: Verdict::DenyAnswers,
        error: EgressError::NoAnswers { mode, purpose },
    })
}

/// Step 4: the first of `addrs` that accepts, in order. Dropping the future closes the socket.
async fn dial(addrs: &[IpAddr], port: u16) -> Option<TcpStream> {
    for ip in addrs {
        // The cause of one failed address is not kept: the error of the request covers them all.
        if let Ok(stream) = TcpStream::connect(SocketAddr::new(*ip, port)).await {
            return Some(stream);
        }
    }
    None
}

/// Whether `purpose` gets no connection and no lease (ADR 0014 4.6). No wildcard: a new purpose
/// does not compile until it is decided here.
const fn datagram_only(purpose: EgressPurpose) -> bool {
    match purpose {
        EgressPurpose::Discovery | EgressPurpose::DoctorUpnp => true,
        EgressPurpose::Camera
        | EgressPurpose::LocalProbe
        | EgressPurpose::RestreamUpstream
        | EgressPurpose::IceServer
        | EgressPurpose::VendorCloud
        | EgressPurpose::Backup
        | EgressPurpose::Notify
        | EgressPurpose::UpdateCheck
        | EgressPurpose::RuntimeModelCloud => false,
    }
}

/// When a request that starts now has to be over. An overflow cannot happen with this constant; it
/// would fail the request at once.
fn deadline() -> Instant {
    let now = Instant::now();
    now.checked_add(REQUEST_TIMEOUT).unwrap_or(now)
}
