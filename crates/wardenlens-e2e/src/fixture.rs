//! One test's whole rig (ADR 0011 section 4): a [`World`], the real router served by a [`Server`], and one
//! Chrome with every no-network layer on, holding one of the [`E2E_BROWSERS`](crate::E2E_BROWSERS)
//! process-wide permits from before it is launched until it is gone and its directory deleted.

use std::any::Any;
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::sync::OwnedSemaphorePermit;
use wardenlens_api::{LiveSettings, UiAssets};

use crate::browser::Browser;
use crate::error::Error;
use crate::layers::Layers;
use crate::server::{Server, browser_permits};
use crate::session::Session;
use crate::world::World;

/// A permit to run one Chrome. At most [`E2E_BROWSERS`](crate::E2E_BROWSERS) exist at once in a process;
/// drop it only after the browser is torn down (Chrome killed, waited for, its directory deleted). The
/// per-test 60 s hang guard starts when it is taken, not when the test was queued.
#[derive(Debug)]
pub struct BrowserPermit {
    _held: OwnedSemaphorePermit,
}

impl BrowserPermit {
    /// Waits for a permit.
    ///
    /// # Errors
    ///
    /// [`Error::Router`] when the semaphore was closed (it never is).
    pub async fn acquire() -> Result<Self, Error> {
        browser_permits()
            .acquire()
            .await
            .map(|held| Self { _held: held })
    }
}

/// A test's backend, server and browser.
#[derive(Debug)]
pub struct Fixture {
    browser: Browser,
    world: World,
    server: Server,
}

impl Fixture {
    /// Takes a browser permit, launches Chrome, serves `ui` over `world` with the real router and names
    /// the server's origin as the page's own.
    ///
    /// # Errors
    ///
    /// Every launch failure of [`Browser::launch`]; [`Error::Server`] or [`Error::Router`] from the
    /// server (Chrome is torn down then).
    pub async fn start(world: World, ui: UiAssets) -> Result<Self, Error> {
        Self::start_with_env(crate::browser::env_from_os(std::env::vars_os())?, world, ui).await
    }

    /// [`Fixture::start`] with an explicit parent environment (`WARDENLENS_CHROME`, `PATH` and `TMPDIR`
    /// are read from it, and `PATH` is the only one passed on to Chrome), for the planted tests (c) and
    /// (d): a proxy variable or `TZ`/`LANG` in the map must change nothing in the browser.
    ///
    /// # Errors
    ///
    /// See [`Fixture::start`].
    pub async fn start_with_env(
        parent_env: std::collections::BTreeMap<String, String>,
        world: World,
        ui: UiAssets,
    ) -> Result<Self, Error> {
        let permit = BrowserPermit::acquire().await?;
        Self::start_with_permit(permit, parent_env, world, ui).await
    }

    /// [`Fixture::start_with_env`] with a permit the caller already holds, so that the test's hang guard
    /// can start after the permit is taken (`BrowserPermit::acquire`, then the guard, then this).
    ///
    /// # Errors
    ///
    /// See [`Fixture::start`].
    pub async fn start_with_permit(
        permit: BrowserPermit,
        parent_env: std::collections::BTreeMap<String, String>,
        world: World,
        ui: UiAssets,
    ) -> Result<Self, Error> {
        Self::start_inner(permit, parent_env, world, ui, None).await
    }

    /// [`Fixture::start`] with live video: the router serves `live` (see
    /// [`LiveHub::settings`](crate::LiveHub::settings)) on its HTTP and WebSocket live routes.
    ///
    /// # Errors
    ///
    /// See [`Fixture::start`].
    pub async fn start_live(world: World, ui: UiAssets, live: LiveSettings) -> Result<Self, Error> {
        let permit = BrowserPermit::acquire().await?;
        Self::start_live_with_permit(permit, world, ui, live).await
    }

    /// [`Fixture::start_live`] with a permit the caller already holds, so that the test's hang guard starts after the
    /// permit is taken (`BrowserPermit::acquire`, then the guard, then this), as [`Fixture::start_with_permit`] does.
    ///
    /// # Errors
    ///
    /// See [`Fixture::start`].
    pub async fn start_live_with_permit(
        permit: BrowserPermit,
        world: World,
        ui: UiAssets,
        live: LiveSettings,
    ) -> Result<Self, Error> {
        let parent_env = crate::browser::env_from_os(std::env::vars_os())?;
        Self::start_inner(permit, parent_env, world, ui, Some(live)).await
    }

    /// [`Fixture::start_live`] with a permit the caller already holds, so that the test's hang guard can start after the
    /// permit is taken (`BrowserPermit::acquire`, then the guard, then this; ADR 0011 section 4).
    ///
    /// # Errors
    ///
    /// See [`Fixture::start`].
    pub async fn start_live_with_permit(
        permit: BrowserPermit,
        world: World,
        ui: UiAssets,
        live: LiveSettings,
    ) -> Result<Self, Error> {
        let parent_env = crate::browser::env_from_os(std::env::vars_os())?;
        Self::start_inner(permit, parent_env, world, ui, Some(live)).await
    }

    async fn start_inner(
        permit: BrowserPermit,
        parent_env: std::collections::BTreeMap<String, String>,
        world: World,
        ui: UiAssets,
        live: Option<LiveSettings>,
    ) -> Result<Self, Error> {
        let layers = Layers::with_ice_ports(world.ice_ports());
        layers.page_clock().set(world.now().as_unix_millis());
        let browser = Browser::launch_with_layers_and_env(permit, parent_env, layers).await?;
        Self::with_browser(browser, world, ui, live).await
    }

    async fn with_browser(
        browser: Browser,
        world: World,
        ui: UiAssets,
        live: Option<LiveSettings>,
    ) -> Result<Self, Error> {
        let server = match Server::start_with_live(&world, ui, live).await {
            Ok(s) => s,
            Err(e) => {
                if let Err(secondary) = browser.teardown().await {
                    return Err(Error::Router(format!(
                        "{e}; the teardown after it also failed: {secondary}"
                    )));
                }
                return Err(e);
            }
        };
        browser.layers().allow_origin_port(server.port());
        Ok(Self {
            browser,
            world,
            server,
        })
    }

    /// The test's world.
    #[must_use]
    pub fn world(&self) -> &World {
        &self.world
    }

    /// The test's server.
    #[must_use]
    pub fn server(&self) -> &Server {
        &self.server
    }

    /// The browser.
    #[must_use]
    pub fn browser(&self) -> &Browser {
        &self.browser
    }

    /// The adopted page.
    #[must_use]
    pub fn page(&self) -> Session {
        self.browser.page()
    }

    /// Moves the fake clock by `by` **and** the page clock with it, in one call: the world's clock first,
    /// then, in every target the browser follows, the clock script is registered anew at the new instant
    /// (it also runs in the current document), and the old registration is removed (ADR 0011 section 4).
    /// `World::advance` alone moves only the server's clock: a test that wants the page to follow calls
    /// this.
    ///
    /// # Errors
    ///
    /// The CDP error of the first target that could not follow.
    pub async fn advance(&self, by: std::time::Duration) -> Result<(), Error> {
        self.world.advance(by);
        crate::clock::follow(
            self.page().cdp(),
            self.browser.layers(),
            self.world.now().as_unix_millis(),
        )
        .await
    }

    /// Navigates the page to `path` (which starts with `/`) on the test's server, and creates the inspector
    /// style sheet in the new document (ADR 0011 section 5 item 4 (b)).
    ///
    /// # Errors
    ///
    /// See [`Session::navigate`] and [`Session::install_sheet`].
    pub async fn open(&self, path: &str) -> Result<(), Error> {
        let page = self.browser.page();
        page.navigate(&self.server.url(path)).await?;
        page.install_sheet().await
    }

    /// Waits until the JavaScript `condition` holds in the page (see [`Session::wait_for`]).
    ///
    /// # Errors
    ///
    /// See [`Session::wait_for`].
    pub async fn wait_for(&self, condition: &str) -> Result<(), Error> {
        self.page().wait_for(condition).await
    }

    /// Puts the page at `width` px and `theme` and waits until it has settled (see [`Session::set_view`]).
    ///
    /// # Errors
    ///
    /// See [`Session::set_view`].
    pub async fn set_view(&self, width: u32, theme: crate::Theme) -> Result<(), Error> {
        self.page().set_view(width, theme).await
    }

    /// The end of the sequence before a screenshot: freezes the animations, takes shot A, waits 12 animation
    /// frames, takes shot B and returns it (PNG) if the two are byte-identical (see
    /// [`Session::capture_static`]). On a difference both shots are written to `<target>/e2e/` (the cargo
    /// target directory) as `<this browser's directory name>-a.png` and `-b.png`.
    ///
    /// # Errors
    ///
    /// See [`Session::capture_static`]; [`Error::NonUtf8Variable`] and [`Error::ChromeVariable`] when the
    /// environment cannot be read.
    pub async fn shoot(&self) -> Result<Vec<u8>, Error> {
        let env = crate::browser::env_from_os(std::env::vars_os())?;
        let dir = crate::paths::diff_dir(&env);
        let stem = self
            .browser
            .dir()
            .file_name()
            .map_or_else(|| "shot".to_owned(), |n| n.to_string_lossy().into_owned());
        self.page().capture_static(&dir, &stem).await
    }

    /// One whole shot: [`Fixture::set_view`], then [`Fixture::shoot`]. The matrix does its own sequence for
    /// each of its ten shots (view, the page's checks, shot; never one wait for ten shots, ADR 0011 section 5
    /// item 6); this is the same pair for a single shot outside a matrix.
    ///
    /// # Errors
    ///
    /// See [`Fixture::set_view`] and [`Fixture::shoot`].
    pub async fn shot(&self, width: u32, theme: crate::Theme) -> Result<Vec<u8>, Error> {
        self.set_view(width, theme).await?;
        self.shoot().await
    }

    /// Runs `body` against this fixture and **always** runs the end of the test afterwards (the layers'
    /// check, then the async teardown: Chrome killed, its directory deleted, the permit released), **even
    /// when `body` panics**. A panic is then re-raised, after the teardown, with its original payload, so
    /// the test fails as it would have without the runner. A plain `#[tokio::test]` that panics before
    /// `finish` leaves only `Drop` to clean up, which cannot await.
    ///
    /// When `body` completes, the result is the check's failure, else the teardown's, else `body`'s value.
    /// When it panics and the end of the test **also** fails, the second failure is printed (the panic is
    /// the one that is raised).
    ///
    /// # Errors
    ///
    /// [`Error::Violations`] and the errors of [`Browser::check_layers`] and [`Browser::teardown`].
    ///
    /// # Panics
    ///
    /// Only by re-raising the panic of `body`.
    pub async fn run<T>(self, body: impl AsyncFnOnce(&Self) -> T) -> Result<T, Error> {
        let outcome = catch(body(&self)).await;
        let finished = self.finish().await;
        settle(outcome, finished)
    }

    /// The end of the test: the layers' check, then the teardown, which runs whatever the check found.
    /// The permit is released after the teardown. Returns the check's failure first, else the
    /// teardown's.
    ///
    /// # Errors
    ///
    /// [`Error::Violations`] and the errors of [`Browser::check_layers`] and [`Browser::teardown`].
    pub async fn finish(self) -> Result<(), Error> {
        let Self {
            browser, server, ..
        } = self;
        let verdict = browser.check_layers().await;
        let torn_down = browser.teardown().await;
        server.stop().await;
        verdict.and(torn_down)
    }
}

/// The payload of a panic.
type Payload = Box<dyn Any + Send>;

/// A future that turns a panic in its inner future into a value.
struct Catch<F>(Pin<Box<F>>);

impl<F: Future> Future for Catch<F> {
    type Output = Result<F::Output, Payload>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        // The unwind safety of what a test body leaves behind is the test's own concern: nothing of the
        // body is used after a panic except to tear the browser down.
        match catch_unwind(AssertUnwindSafe(|| self.0.as_mut().poll(cx))) {
            Ok(Poll::Pending) => Poll::Pending,
            Ok(Poll::Ready(value)) => Poll::Ready(Ok(value)),
            Err(payload) => Poll::Ready(Err(payload)),
        }
    }
}

/// Runs `body`, catching a panic in any of its polls.
pub(crate) async fn catch<F: Future>(body: F) -> Result<F::Output, Payload> {
    Catch(Box::pin(body)).await
}

/// Joins a body's outcome with the result of the end of the test: a panic is re-raised (after the end of
/// the test ran), else the end of the test's failure, else the body's value.
pub(crate) fn settle<T>(
    outcome: Result<T, Payload>,
    finished: Result<(), Error>,
) -> Result<T, Error> {
    match outcome {
        Ok(value) => finished.map(|()| value),
        Err(payload) => {
            if let Err(e) = finished {
                crate::browser::report(&format!(
                    "the test body panicked, and the end of the test also failed: {e}"
                ));
            }
            resume_unwind(payload)
        }
    }
}

#[cfg(test)]
#[path = "fixture_tests.rs"]
mod tests;
