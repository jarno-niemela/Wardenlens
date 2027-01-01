//! The readiness signal the browser tests wait on (ADR 0011 section 5 item 6, task #494): `data-wl-ready="<route>"`
//! on `<html>`, a plain attribute (the CSP blocks only the `style` attribute, ADR 0010 M1).
//!
//! **The rule, binding on every page from #283 on:** the attribute is set only when the route has rendered its first
//! data load **and nothing is scheduled for a later frame**: no fetch the page still waits for, no layout it has not
//! applied, no deferred render. After a change of layout (a `resize`) or of the colour scheme
//! (`prefers-color-scheme`) the shell takes the attribute off at once, finishes its re-render and its fetches, and
//! sets it again only when [`SETTLE_FRAMES`] animation frames have passed without a further change. The harness
//! removes the attribute **before** it changes the layout and waits for it to come back; a page that never sets it
//! again fails the wait with the attribute's name. The harness requires three consecutive frames of it
//! (`K = 3`) as a margin for a page that breaks this rule by a frame or two, not as part of the rule.
//!
//! Everything that decides is here and is tested natively; the browser side (`web.rs`, `app.rs`, `live.rs`) only
//! reads and writes the attribute and times the frames.

use crate::routes::{Route, Section};
use crate::session::SessionState;
use crate::tiles::Load;

/// The attribute on `<html>`. The harness reads the same name (`wardenlens-e2e`, `waits.rs`).
pub const ATTRIBUTE: &str = "data-wl-ready";

/// The animation frames the shell lets pass after a change of layout or colour scheme before it says it is ready
/// again. The first frame lets the `ResizeObserver` report the new size (it is delivered in the frame's rendering
/// steps, after the `resize` event and the `requestAnimationFrame` callbacks); the second lets the re-render that
/// the report causes reach the document.
pub const SETTLE_FRAMES: u32 = 2;

/// Which change of layout or colour scheme owns the settling period: the newest. Each change takes a token; when its
/// frames are over it ends the period only if its token is still the newest, so an older change that ends later
/// cannot end a newer one's period early.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SettleOwner(u64);

impl SettleOwner {
    /// The owner after one more change; its value is the new change's token.
    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }

    /// Whether `token` (an owner value taken when a change began) is still the newest.
    #[must_use]
    pub fn is_newest(self, token: Self) -> bool {
        self == token
    }
}

/// Whether the Live page has what it needs to have rendered its first data load: the camera list answered (well or
/// not: the failure notice is what the page then shows), the preferences answered (the defaults stay when they
/// cannot be read), the motion listing answered (task #326: well or not, so a world without events still settles; a tile's
/// motion state is drawn from it), and the grid measured (the layout is `EMPTY` until the `ResizeObserver` has reported).
pub fn live_data_ready(
    cameras: Load,
    preferences_answered: bool,
    motion_answered: bool,
    measured: bool,
) -> bool {
    cameras != Load::Loading && preferences_answered && motion_answered && measured
}

/// What each page that loads data has finished (see [`ready_value`]); a flag is ignored for every other route.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PageReady {
    /// [`live_data_ready`] of the Live page.
    pub live: bool,
    /// `archive::archive_data_ready` of the Archive page.
    pub archive: bool,
    /// `recent::recent_data_ready` of the Recent page.
    pub recent: bool,
    /// The Cameras page's camera list: ready once it has answered, well or not (the page then shows its notice).
    pub cameras: Load,
    /// `settings::page_load` of the Settings page; the pages under it and the form for a password that must be changed say here
    /// when they have their first data.
    pub settings: Load,
}

/// The value of the attribute for what the shell shows now, or `None` for "not ready: the attribute is absent".
///
/// - `session` is the session state, `route` what the path resolves to, `live_ready` is [`live_data_ready`] of the
///   Live page, `archive_ready` is [`crate::archive::archive_data_ready`] of the Archive page and `recent_ready` is
///   `recent::recent_data_ready` of the Recent page, `cameras` is how far the Cameras page's list has come, `settings` is
///   [`crate::settings::page_load`] of the Settings page (each is
///   ignored for every other route), and `settling` is true from a change of layout or colour scheme until [`SETTLE_FRAMES`] frames have passed.
/// - The bootstrap (`Loading`) is never ready. The two status pages and the login page are ready at once. A
///   signed-in user on `/login` and an anonymous one anywhere else are being redirected: not ready, the guard's
///   navigation will lead to a page that is.
pub fn ready_value(
    session: &SessionState,
    route: Route,
    pages: PageReady,
    settling: bool,
) -> Option<&'static str> {
    let PageReady {
        live: live_ready,
        archive: archive_ready,
        recent: recent_ready,
        cameras,
        settings,
    } = pages;
    if settling {
        return None;
    }
    match session {
        SessionState::Loading => None,
        SessionState::Unavailable => Some("signin-unavailable"),
        SessionState::Failed => Some("session-failed"),
        SessionState::Anonymous => (route == Route::Login).then_some("login"),
        SessionState::Active(info) => match route {
            Route::Login => None,
            // The form for the own password is all there is, at every address.
            _ if info.must_change_password => (settings != Load::Loading).then_some("own-password"),
            Route::NotFound => Some("not-found"),
            Route::Section(Section::Live) => live_ready.then_some(Section::Live.root()),
            Route::Section(Section::Archive) => archive_ready.then_some(Section::Archive.root()),
            Route::Section(Section::Recent) => recent_ready.then_some(Section::Recent.root()),
            Route::Section(Section::Cameras) => {
                (cameras != Load::Loading).then_some(Section::Cameras.root())
            }
            Route::Section(Section::Settings) => {
                (settings != Load::Loading).then_some(Section::Settings.root())
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::types::{Bootstrap, BootstrapUser, Secret};

    fn active() -> SessionState {
        signed_in(None)
    }

    fn must_change() -> SessionState {
        signed_in(Some(true))
    }

    fn signed_in(must_change_password: Option<bool>) -> SessionState {
        SessionState::from_bootstrap(Ok(Bootstrap {
            user: BootstrapUser {
                name: "ann".into(),
                role: "viewer".into(),
            },
            csrf_token: Secret::new("T".into()),
            environment: "production".into(),
            idle_expires_at_ms: 1,
            absolute_expires_at_ms: 2,
            ui_bundle: None,
            must_change_password,
            fresh: None,
        }))
    }

    #[test]
    fn the_attribute_is_data_wl_ready() {
        assert_eq!(ATTRIBUTE, "data-wl-ready");
    }

    #[test]
    fn the_live_page_is_ready_only_when_all_four_have_happened() {
        for cameras in [Load::Loading, Load::Ready, Load::Failed] {
            for prefs in [false, true] {
                for motion in [false, true] {
                    for measured in [false, true] {
                        let want = cameras != Load::Loading && prefs && motion && measured;
                        assert_eq!(live_data_ready(cameras, prefs, motion, measured), want);
                    }
                }
            }
        }
        // A failed first read is a rendered answer (the page shows its notice), so it is ready.
        assert!(live_data_ready(Load::Failed, true, true, true));
        // The motion listing not answering holds the page back: a tile would be drawn idle for an instant.
        assert!(!live_data_ready(Load::Ready, true, false, true));
    }

    /// Every combination of session, route, the Live page's state and settling, one row each (TEST-9).
    #[test]
    fn the_value_for_every_state_of_the_shell() {
        let routes = [
            Route::Login,
            Route::NotFound,
            Route::Section(Section::Live),
            Route::Section(Section::Recent),
            Route::Section(Section::Archive),
            Route::Section(Section::Cameras),
            Route::Section(Section::Settings),
        ];
        for settling in [false, true] {
            for (live_ready, archive_ready, recent_ready, cameras, settings) in [
                (false, false, false, Load::Loading, Load::Loading),
                (true, false, false, Load::Loading, Load::Loading),
                (false, true, false, Load::Loading, Load::Loading),
                (false, false, true, Load::Loading, Load::Loading),
                (false, false, false, Load::Ready, Load::Loading),
                (false, false, false, Load::Failed, Load::Loading),
                (false, false, false, Load::Loading, Load::Ready),
                (true, true, true, Load::Ready, Load::Loading),
                (true, true, true, Load::Ready, Load::Ready),
            ] {
                let pages = PageReady {
                    live: live_ready,
                    archive: archive_ready,
                    recent: recent_ready,
                    cameras,
                    settings,
                };
                for route in routes {
                    let expect = |value: Option<&'static str>| if settling { None } else { value };
                    assert_eq!(
                        ready_value(&SessionState::Loading, route, pages, settling),
                        None
                    );
                    assert_eq!(
                        ready_value(&SessionState::Unavailable, route, pages, settling),
                        expect(Some("signin-unavailable"))
                    );
                    assert_eq!(
                        ready_value(&SessionState::Failed, route, pages, settling),
                        expect(Some("session-failed"))
                    );
                    assert_eq!(
                        ready_value(&SessionState::Anonymous, route, pages, settling),
                        expect((route == Route::Login).then_some("login"))
                    );
                    let signed_in = match route {
                        Route::Login => None,
                        Route::NotFound => Some("not-found"),
                        Route::Section(Section::Live) => live_ready.then_some("live"),
                        Route::Section(Section::Archive) => archive_ready.then_some("archive"),
                        Route::Section(Section::Recent) => recent_ready.then_some("recent"),
                        Route::Section(Section::Cameras) => {
                            (cameras != Load::Loading).then_some("cameras")
                        }
                        Route::Section(Section::Settings) => {
                            (settings != Load::Loading).then_some("settings")
                        }
                    };
                    assert_eq!(
                        ready_value(&active(), route, pages, settling),
                        expect(signed_in),
                        "{route:?} live {live_ready} archive {archive_ready} recent {recent_ready} cameras {cameras:?} settings {settings:?} settling {settling}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_section_value_is_its_root_and_a_page_flag_gates_only_its_own_section() {
        for section in Section::ALL {
            let got = ready_value(
                &active(),
                Route::Section(section),
                PageReady::default(),
                false,
            );
            assert_eq!(got, None, "{section:?} waits for its data");
        }
        // The Live flag does not ready the Archive page, nor the Archive flag the Live page.
        let archive = Route::Section(Section::Archive);
        let live = Route::Section(Section::Live);
        assert_eq!(
            ready_value(
                &active(),
                archive,
                PageReady {
                    live: true,
                    archive: false,
                    recent: false,
                    cameras: Load::Loading,
                    settings: Load::Loading,
                },
                false
            ),
            None
        );
        assert_eq!(
            ready_value(
                &active(),
                live,
                PageReady {
                    live: false,
                    archive: true,
                    recent: false,
                    cameras: Load::Loading,
                    settings: Load::Loading,
                },
                false
            ),
            None
        );
        assert_eq!(
            ready_value(
                &active(),
                archive,
                PageReady {
                    live: false,
                    archive: true,
                    recent: false,
                    cameras: Load::Loading,
                    settings: Load::Loading,
                },
                false
            ),
            Some("archive")
        );
        assert_eq!(
            ready_value(
                &active(),
                live,
                PageReady {
                    live: true,
                    archive: false,
                    recent: false,
                    cameras: Load::Loading,
                    settings: Load::Loading,
                },
                false
            ),
            Some("live")
        );
    }

    #[test]
    fn the_recent_flag_readies_only_the_recent_page() {
        let recent = Route::Section(Section::Recent);
        assert_eq!(
            ready_value(
                &active(),
                recent,
                PageReady {
                    live: true,
                    archive: true,
                    recent: false,
                    cameras: Load::Loading,
                    settings: Load::Loading,
                },
                false
            ),
            None
        );
        assert_eq!(
            ready_value(
                &active(),
                recent,
                PageReady {
                    live: false,
                    archive: false,
                    recent: true,
                    cameras: Load::Loading,
                    settings: Load::Loading,
                },
                false
            ),
            Some("recent")
        );
        let only_recent = PageReady {
            recent: true,
            ..PageReady::default()
        };
        for other in [Section::Live, Section::Archive] {
            assert_eq!(
                ready_value(&active(), Route::Section(other), only_recent, false),
                None
            );
        }
    }

    #[test]
    fn the_cameras_list_readies_only_the_cameras_page() {
        let only_cameras = PageReady {
            cameras: Load::Failed,
            ..PageReady::default()
        };
        let all_others = PageReady {
            live: true,
            archive: true,
            recent: true,
            cameras: Load::Loading,
            settings: Load::Ready,
        };
        let value = |section, pages| ready_value(&active(), Route::Section(section), pages, false);
        assert_eq!(value(Section::Cameras, only_cameras), Some("cameras"));
        assert_eq!(value(Section::Cameras, all_others), None);
        for other in [Section::Live, Section::Archive, Section::Recent] {
            assert_eq!(value(other, only_cameras), None, "{other:?}");
        }
    }

    #[test]
    fn the_settings_flag_readies_only_the_settings_page() {
        let only_settings = PageReady {
            settings: Load::Ready,
            ..PageReady::default()
        };
        let all_others = PageReady {
            live: true,
            archive: true,
            recent: true,
            cameras: Load::Ready,
            settings: Load::Loading,
        };
        for section in Section::ALL {
            let value = |pages| ready_value(&active(), Route::Section(section), pages, false);
            let own = section == Section::Settings;
            assert_eq!(value(only_settings).is_some(), own, "{section:?}");
            assert_eq!(value(all_others).is_some(), !own, "{section:?}");
        }
    }

    #[test]
    fn only_the_newest_change_ends_the_settling_period() {
        let none = SettleOwner::default();
        let first = none.next();
        assert!(first.is_newest(first));
        let second = first.next();
        assert!(
            !second.is_newest(first),
            "an older change must not end the newer period"
        );
        assert!(second.is_newest(second));
        assert_ne!(first, second);
        // The counter wraps rather than panics, and a token from a full turn ago is not mistaken for the newest
        // one only because the values are equal after the wrap (the period of 2^64 changes is not reachable).
        let max = SettleOwner(u64::MAX);
        assert_eq!(max.next(), SettleOwner(0));
        assert!(!max.next().is_newest(max));
    }

    #[test]
    fn two_frames_are_what_the_resize_observer_and_its_render_need() {
        assert_eq!(SETTLE_FRAMES, 2);
    }

    /// A password that must be changed: the form stands at every address, and is ready when it has its data.
    #[test]
    fn the_form_for_a_generated_password_is_ready_at_every_address() {
        let session = must_change();
        let mut routes = vec![Route::NotFound];
        routes.extend(Section::ALL.map(Route::Section));
        for route in routes {
            for (settings, want) in [
                (Load::Loading, None),
                (Load::Ready, Some("own-password")),
                (Load::Failed, Some("own-password")),
            ] {
                // The other pages are not there, whatever their flags say.
                let pages = PageReady {
                    live: true,
                    archive: true,
                    recent: true,
                    cameras: Load::Ready,
                    settings,
                };
                assert_eq!(
                    ready_value(&session, route, pages, false),
                    want,
                    "{route:?}"
                );
                assert_eq!(ready_value(&session, route, pages, true), None);
            }
        }
        let pages = PageReady {
            settings: Load::Ready,
            ..PageReady::default()
        };
        assert_eq!(ready_value(&session, Route::Login, pages, false), None);
    }
}
