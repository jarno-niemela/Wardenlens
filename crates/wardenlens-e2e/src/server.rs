//! The real `wardenlens-api` router, served for one test (ADR 0011 section 4): **one router, one listener,
//! one [`World`] and one fake clock per test**, on the test's own tokio runtime, listening on
//! `127.0.0.1:0` and dying with the test. The router is the one the product builds, from
//! `router_with_sessions`, served with `axum::serve` (the hand-written accept loop of the `cli` crate, with
//! its connection bounds, is **not** exercised). Plain HTTP on loopback, which ADR 0009 permits: the
//! browser's `Origin` is `http://127.0.0.1:<port>`, the same as the `Host`, so the `Origin` rule is
//! exercised for real.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, OnceLock};

use tokio::net::TcpListener;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot};
use tokio::task::JoinHandle;
use tower::ServiceExt as _;
use wardenlens_api::{
    ClipSettings, CsrfKey, EventSettings, EventSocketSettings, LiveSettings, SessionConfig,
    SessionPorts, UiAssets, router_with_sessions, with_clips, with_event_socket, with_events,
    with_live, with_motion_masks, with_remote_status,
};
use wardenlens_core::config::{AllowedOrigin, Environment};
use wardenlens_core::session::SessionLimits;

use crate::error::Error;
use crate::world::World;

/// How many Chromes may run at once in a test process (ADR 0011 section 4). One hardened Chrome holding a
/// 2560 px page after a screenshot measured 370 MiB of proportional set size over 16 processes (M19), so
/// two are about 0.75 GiB on a host with 23 GiB and 4 cores whose gate shares them with cargo and other
/// agents; determinism does not depend on the number, only wall time and memory do. A host with less
/// memory lowers the constant by editing it; it is not an environment knob.
pub const E2E_BROWSERS: usize = 2;

/// A bound on how many holders of a resource there can be at once; a process-wide one limits the Chromes.
#[derive(Debug, Clone)]
pub(crate) struct Permits(Arc<Semaphore>);

impl Permits {
    pub(crate) fn new(n: usize) -> Self {
        Self(Arc::new(Semaphore::new(n)))
    }

    /// Waits for a permit. The permit is released when it is dropped: the caller drops it only after
    /// Chrome is killed, waited for and its directory deleted.
    pub(crate) async fn acquire(&self) -> Result<OwnedSemaphorePermit, Error> {
        self.0
            .clone()
            .acquire_owned()
            .await
            .map_err(|_closed| Error::Router("the browser semaphore was closed".to_owned()))
    }

    #[cfg(test)]
    pub(crate) fn available(&self) -> usize {
        self.0.available_permits()
    }
}

/// The process-wide permits of [`E2E_BROWSERS`] Chromes. A `tokio` semaphore belongs to no runtime, so
/// the first test to finish does not take it away from the others (unlike a shared listener).
pub(crate) fn browser_permits() -> &'static Permits {
    static PERMITS: OnceLock<Permits> = OnceLock::new();
    PERMITS.get_or_init(|| Permits::new(E2E_BROWSERS))
}

/// How many event sockets the test router allows at all, and per user: a page reconnects while its old socket is closing.
const EVENT_SOCKETS: usize = 8;
const EVENT_SOCKETS_PER_USER: usize = 4;

/// The live capabilities route (`World::describe_connections_as_h2` acts on this one path).
const CAPABILITIES_PATH: &str = "/api/v1/live/capabilities";

/// The CSRF key of the test router: synthetic, a key for nothing.
const CSRF_KEY: [u8; 32] = [9; 32];

/// The key the router answers with after [`World::rotate_csrf_key`]: another synthetic key.
const ROTATED_CSRF_KEY: [u8; 32] = [10; 32];

/// A test's HTTP server. Dropping it stops it; [`Server::stop`] does so and waits.
#[derive(Debug)]
pub struct Server {
    port: u16,
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl Server {
    /// Binds `127.0.0.1:0`, builds the real router over `world` with `ui` as the web UI (pass a
    /// [`synthetic_bundle`](crate::synthetic_bundle) for a planted page) and serves it.
    ///
    /// The port is ephemeral and never 8080. The allowed `Origin` is `http://127.0.0.1:<port>`, the
    /// cookie is not `Secure` (plain HTTP on loopback).
    ///
    /// # Errors
    ///
    /// [`Error::Server`] when the listener cannot be bound; [`Error::Router`] when the router cannot be
    /// built.
    pub async fn start(world: &World, ui: UiAssets) -> Result<Self, Error> {
        Self::start_with_live(world, ui, None).await
    }

    /// [`Server::start`] with live video: `live` (a [`LiveHub`](crate::LiveHub)'s settings) is given to the router with
    /// `with_live`, so the HTTP and WebSocket live routes serve the hub. `None` is the router without live settings
    /// (every live request is `503`).
    ///
    /// # Errors
    ///
    /// See [`Server::start`].
    pub async fn start_with_live(
        world: &World,
        ui: UiAssets,
        live: Option<LiveSettings>,
    ) -> Result<Self, Error> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|source| Error::Server {
                what: "binding 127.0.0.1:0",
                source,
            })?;
        let port = listener
            .local_addr()
            .map_err(|source| Error::Server {
                what: "reading the bound address",
                source,
            })?
            .port();
        let router = build_router(world, ui, port, live)?;
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let serve = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async {
                // A dropped sender also ends the server: it dies with the test.
                let _stopped = stopped.await;
            });
            // The only error is the listener failing; the test sees refused connections then.
            let _ended = serve.await;
        });
        Ok(Self {
            port,
            stop: Some(stop),
            task: Some(task),
        })
    }

    /// The listening port.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// `http://127.0.0.1:<port>`.
    #[must_use]
    pub fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// The URL of `path` (which starts with `/`) on this server.
    #[must_use]
    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.origin())
    }

    /// Stops the server and waits until its accept task has ended: the listener is closed when this
    /// returns. The task is aborted, not asked to finish, because a graceful shutdown waits for every open
    /// keep-alive connection to drain and nothing here needs them drained (Chrome is already gone when a
    /// [`Fixture`](crate::Fixture) stops its server). **The per-connection tasks `axum::serve` spawned are
    /// detached, not aborted**: they end when their peers close, which is at once for a dead browser, and
    /// otherwise when the test's runtime ends. (An earlier version of this comment blamed a 20 s stop on
    /// preloading connections; that delay was the round trip of a refused prerender session in the
    /// end-of-test check, now bounded, not the server.)
    pub async fn stop(mut self) {
        self.shutdown();
        if let Some(task) = self.task.take() {
            task.abort();
            // An aborted task ends as `Cancelled`; a panicked one has already printed its message.
            let _joined = task.await;
        }
    }

    fn shutdown(&mut self) {
        if let Some(tx) = self.stop.take() {
            // The task may be gone already.
            let _sent = tx.send(());
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shutdown();
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// The real router over `world`: no bearer token exists, the session routes are on, the allowed `Origin`
/// is the one `port` makes.
fn build_router(
    world: &World,
    ui: UiAssets,
    port: u16,
    live: Option<LiveSettings>,
) -> Result<axum::Router, Error> {
    // Two complete routers over the one world, differing only in the CSRF key (#672): the session store is the world's, so one
    // cookie is valid on both, and each checks and derives tokens under its own key. [`World::rotate_csrf_key`] switches every
    // later request to the second, which is the rotation of the key as the product's CLI makes it, checked by the real code.
    let first = build_keyed_router(world, ui.clone(), port, live.clone(), &CSRF_KEY)?;
    let rotated = build_keyed_router(world, ui, port, live, &ROTATED_CSRF_KEY)?;
    // The outermost layer: every request the server sees is logged, so a test can read what the page asked for.
    let log = world.request_log();
    let denied = world.clone();
    Ok(first.layer(axum::middleware::from_fn(
        move |mut request: axum::extract::Request, next: axum::middleware::Next| {
            if let Some(target) = request.uri().path_and_query() {
                // Whether the request carries the CSRF header (never its value): a test reads it back (#666).
                let csrf = request.headers().contains_key("x-wardenlens-csrf");
                log.push(target.as_str(), csrf);
            }
            // The test-only switch (`World::answer_401_on`): this one path is refused as an ended session is.
            let refused = denied.answers_401(request.uri().path());
            // The test-only switch (`World::answer_csrf_failed_once_on`): this one request is answered as a rotated CSRF key
            // answers it; the repeat gets through.
            let unavailable = !refused && denied.answers_503(request.uri().path());
            let csrf_failed =
                !refused && !unavailable && denied.take_csrf_failed(request.uri().path());
            let use_rotated = denied.csrf_rotated();
            // The test-only switch (`World::describe_connections_as_h2`): the capabilities route reads the request's HTTP
            // version, which this plain HTTP/1.1 harness cannot make h2; only that route's request is changed.
            if denied.describes_h2() && request.uri().path() == CAPABILITIES_PATH {
                *request.version_mut() = axum::http::Version::HTTP_2;
            }
            let rotated = rotated.clone();
            async move {
                if csrf_failed {
                    return axum::response::IntoResponse::into_response((
                        axum::http::StatusCode::FORBIDDEN,
                        [(axum::http::header::CONTENT_TYPE, "application/json")],
                        r#"{"error":"csrf_failed"}"#,
                    ));
                }
                if refused {
                    return axum::response::IntoResponse::into_response(
                        axum::http::StatusCode::UNAUTHORIZED,
                    );
                }
                if unavailable {
                    return axum::response::IntoResponse::into_response(
                        axum::http::StatusCode::SERVICE_UNAVAILABLE,
                    );
                }
                if use_rotated {
                    return match rotated.oneshot(request).await {
                        Ok(response) => response,
                        Err(never) => match never {},
                    };
                }
                next.run(request).await
            }
        },
    )))
}

/// The router of [`build_router`] under the CSRF key `key`, without the logging and switch layer.
fn build_keyed_router(
    world: &World,
    ui: UiAssets,
    port: u16,
    live: Option<LiveSettings>,
    key: &[u8; 32],
) -> Result<axum::Router, Error> {
    let origin = AllowedOrigin::parse_header(&format!("http://127.0.0.1:{port}"))
        .map_err(|e| Error::Router(format!("the allowed origin: {e:?}")))?;
    let config = SessionConfig {
        limits: SessionLimits::DEFAULT,
        allowed_origins: vec![origin],
        secure_origin: false,
        tls: false,
        environment: Environment::Production,
        ui_bundle: Some(ui.bundle_id().to_owned()),
        csrf_key: CsrfKey::from_bytes(key),
    };
    let router = router_with_sessions(
        Arc::new(world.clone()),
        world.clone(),
        world.clone(),
        world.clone(),
        world.clone(),
        world.segment_files(),
        SessionPorts {
            users: world.clone(),
            sessions: world.clone(),
            config,
            clock: world.clock(),
            ui: Some(ui),
        },
    )
    .map_err(|e| Error::Router(e.to_string()))?;
    // The clip routes (task #309) over the world's recordings, with the world's clock.
    // A world that serves events gives the recap its event listing too (task #326): the same store the events routes read, so
    // `/recap` answers for the closed events a test opens (without events it is `503`, as the router answers without them).
    let clips = ClipSettings::new(world.clip_limits(), world.clock());
    let clips = match world.events_port() {
        Some(events) => clips.with_events(events),
        None => clips,
    };
    let router = with_clips(router, clips);
    let router = match live {
        Some(settings) => with_live(router, settings),
        None => router,
    };
    // The events list and the event socket (task #325), only for a world that serves events: the same router without them
    // answers `503` on both, which `events_ws_adversary_300_r3` keeps checking.
    let router = match world.events_port() {
        Some(events) => {
            let stop = events.stop_signal();
            with_event_socket(
                with_events(
                    router,
                    EventSettings::new(events.clone()).with_review(events),
                ),
                EventSocketSettings::new(
                    EVENT_SOCKETS,
                    EVENT_SOCKETS_PER_USER,
                    stop,
                    world.clock(),
                ),
            )
        }
        None => router,
    };
    // Only for a world with masks (task #912): without them both routes answer `503`.
    let router = match world.masks_port() {
        Some(masks) => with_motion_masks(router, masks),
        None => router,
    };
    // Last, on the finished router, as `serve` does (ADR 0015 section 10).
    Ok(with_remote_status(router, world.remote_status()))
}

#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;
