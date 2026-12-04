//! One test's whole rig (ADR 0011 section 4): a [`World`], the real router served by a [`Server`], and one
//! Chrome with every no-network layer on, holding one of the [`E2E_BROWSERS`](crate::E2E_BROWSERS)
//! process-wide permits from before it is launched until it is gone and its directory deleted.

use tokio::sync::OwnedSemaphorePermit;
use wardenlens_api::UiAssets;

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
        let layers = Layers::with_ice_ports(world.ice_ports());
        let browser = Browser::launch_with_layers_and_env(permit, parent_env, layers).await?;
        Self::with_browser(browser, world, ui).await
    }

    async fn with_browser(browser: Browser, world: World, ui: UiAssets) -> Result<Self, Error> {
        let server = match Server::start(&world, ui).await {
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

    /// Navigates the page to `path` (which starts with `/`) on the test's server.
    ///
    /// # Errors
    ///
    /// See [`Session::navigate`].
    pub async fn open(&self, path: &str) -> Result<(), Error> {
        self.browser.page().navigate(&self.server.url(path)).await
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
