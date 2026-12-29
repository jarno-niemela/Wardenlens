//! The Live page (wasm only, task #303): the adaptive grid of camera tiles.
//!
//! Everything that is a decision lives in the pure `layout` and `tiles` modules and is tested natively; this file
//! fetches the cameras (and has the user's grid preferences read), measures the grid area with a `ResizeObserver` and renders
//! what the pure functions return. Video in tiles is task #305.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::time::Duration;

use leptos::leptos_dom::helpers::{
    IntervalHandle, WindowListenerHandle, set_interval_with_handle, set_timeout,
    window_event_listener,
};
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos::wasm_bindgen::JsCast;
use leptos_router::NavigateOptions;
use leptos_router::hooks::{use_location, use_navigate};

use crate::api::ops::{LIST_CAMERAS, LIST_EVENTS};
use crate::api::types::{CameraDto, CameraList, EventList};
use crate::app::ArchiveMemory;
use crate::archive_open::opened_from_archive;
use crate::event_link::EventLink;
use crate::event_stream::{LinkState, Step};
use crate::layout::{Layout, Viewport, layout, more_count};
use crate::motion::{ListingRead, Motion, MotionStore, RecapLedger, RecapStatus, recap_attribute};
use crate::player::{Status, TileStream, page_capabilities, when_capabilities_known};
use crate::preferences_owner::PreferencesOwner;
use crate::ready::live_data_ready;
use crate::recap::{RecapPlayer, RecapSignals};
use crate::recent::{AfterRequery, PENDING_WAIT_MS, Pass, REPEAT_REQUERY_MS, Requeries, unsettled};
use crate::recorded::{EventSpans, playback_bar};
use crate::routes::{Section, fullscreen_camera, fullscreen_path, playback_path, playback_time};
use crate::session::{
    SessionState, authed_client, end_session_from, recheck_session, session_token,
};
use crate::stream::capabilities_cache::RETRY_BACKOFF_MS;
use crate::stream::plan::{Profile, is_swipe_down};
use crate::stream::{Mode, Role};
use crate::tiles::{
    FocusKey, GridPrefs, Load, Notice, TileState, click_is_keyboard, dedupe_by_id, dom_slots, flag,
    focus_step, hooks, keyboard_fresh, may_start_refresh, offline_time_text, order, press_is_of,
    restore_target, stale_text, tab_stop, tile_profile, tile_state, tile_streams,
};
use crate::web::{
    SizeObserver, ViewObserver, VisibilityWatch, focus_came_from_after, focus_left_grid,
    focus_on_page, focus_tile_link, history_back, monotonic_ms, now_ms, page_visible,
    set_css_property, sleep_ms, target_in, tile_link_camera,
};

/// How often the page's motion clock moves, seconds. A recent-motion window that has passed turns its tile idle within this long
/// (the browser's own timer: the clock it reads is `Date`).
const MOTION_TICK_SECONDS: u64 = 1;

/// The Live page's part of the readiness signal (`crate::ready`): the shell provides it and the page says whether
/// its first data load has rendered (the camera list answered, the preferences answered, the grid measured).
#[derive(Clone, Copy)]
pub(crate) struct LiveReady(pub(crate) RwSignal<bool>);

/// What the tiles and the full-screen view share about playing video (task #305).
#[derive(Clone, Copy)]
struct Playback {
    /// The page is visible (`visibilitychange`, `freeze`): a hidden page holds no live request.
    visible: RwSignal<bool>,
    /// The full-screen view is open: the tiles under it hold no live request.
    covered: Memo<bool>,
    /// The session: the CSRF token of the HTTP requests, and the session a tile ends on a `401` (#647).
    session: RwSignal<SessionState>,
    /// The full-screen view was opened from the grid, so closing it is a step back in the history.
    from_grid: RwSignal<bool>,
}

impl Playback {
    fn csrf(self) -> Rc<dyn Fn() -> Option<String>> {
        Rc::new(move || {
            self.session
                .try_get_untracked()
                .and_then(|state| state.csrf_token())
        })
    }
}

/// What the tiles and the full-screen view share about motion (task #326). All signals, so the struct is `Copy`.
#[derive(Clone, Copy)]
struct Motions {
    store: RwSignal<MotionStore>,
    /// The page's clock, UTC Unix milliseconds; moves every [`MOTION_TICK_SECONDS`].
    clock: RwSignal<i64>,
    /// Follows the application's one copy of the preferences (`preferences_owner`), so a change made on the Settings page shows
    /// without a reload.
    prefs: Memo<GridPrefs>,
    /// The tiles that hold a recap slot and the event each plays, worked out once per tick (`MotionStore::recap_holders`), so a
    /// tile looks itself up instead of walking the list.
    holders: Memo<BTreeMap<String, u64>>,
    /// The page's one-recap-fetch-at-a-time gate (`recap`).
    gate: RwSignal<bool>,
    /// What the page has learnt about asking for each event's recap, per event and not per tile (`motion::RecapLedger`).
    ledger: RwSignal<RecapLedger>,
    /// The listing has answered, well or not.
    answered: RwSignal<bool>,
}

impl Motions {
    fn state(self, camera: &str) -> Motion {
        let window = self.prefs.with(|p| p.recent_window_ms);
        let now = self.clock.get();
        self.store.with(|s| s.state(camera, now, window))
    }

    fn recap_key(self, camera: &str) -> Option<u64> {
        self.holders.with(|h| h.get(camera).copied())
    }

    /// Whether the recap of the event the tile of `camera` would ask for was given up on (`data-recap="gave-up"`); only a tile
    /// that can hold a recap says so (`MotionStore::recap_given_up`).
    fn recap_given_up(self, camera: &str) -> bool {
        let window = self.prefs.with(|p| p.recent_window_ms);
        let now = self.clock.get();
        self.store.with(|s| {
            self.ledger
                .with(|g| s.recap_given_up(camera, g.gave_up(), now, window))
        })
    }
}

/// Asks the page's capabilities document for the server's recap window, and says when the first ask has settled.
///
/// `recap_ready` turns true once the first fetch has ended, well or not (a fetch is bounded by the player's own timeout), so no
/// recap is asked for under a window that is not known. If that fetch gave no document, the page asks once more after the
/// cache's backoff: `page_capabilities` goes to the server only when the cache allows it (a transient failure, at most twice per
/// session; a final one is not asked again), and a document that arrives takes the window through `when_capabilities_known`.
/// This is the only thing a late document does here: it sets the window. (The transport of a stream that is running is never
/// changed by it; a tile that connects afterwards reads the document as it reads any other, ADR 0008 section 8, #717.)
fn ask_capabilities_for_the_window(
    session: RwSignal<SessionState>,
    store: RwSignal<MotionStore>,
    recap_ready: RwSignal<bool>,
) {
    let got = Rc::new(Cell::new(false));
    {
        let got = Rc::clone(&got);
        when_capabilities_known(move |known| {
            got.set(true);
            let _ = store.try_update(|s| s.set_recap_window_secs(known.recap_window_secs));
        });
    }
    spawn_local(async move {
        let _ = page_capabilities(session).await;
        // The page may be gone by now.
        // (`take`, not a `Cell` read by `get`: the source scan of plain reads after an await cannot tell a `Cell` from a signal.)
        if recap_ready.try_set(true).is_some() || got.take() {
            return;
        }
        let backoff = i32::try_from(RETRY_BACKOFF_MS.saturating_add(CAPABILITIES_RETRY_MARGIN_MS))
            .unwrap_or(i32::MAX);
        sleep_ms(backoff).await;
        if recap_ready.try_get_untracked().is_none() {
            return;
        }
        let _ = page_capabilities(session).await;
    });
}

/// What the event socket's handlers and the listing share; dropped with the page.
struct MotionLink {
    /// Cleared when the page goes: answers that outlive it end themselves.
    alive: Cell<bool>,
    /// The socket's snapshot has arrived on this connection (`motion::MotionStore::apply_listing`).
    synced: Cell<bool>,
    /// The order of the listings: the rules of the Recent page's requeries.
    listings: RefCell<Requeries>,
}

impl MotionLink {
    /// Whether the page is still there (a plain `Cell`, no signal, so it is safe after an `.await`).
    fn is_alive(&self) -> bool {
        self.alive.get()
    }
}

/// Puts what the listing read into the store, and returns the events to look up among the false alarms
/// (`MotionStore::take_listing`): none when the page is gone. A plain function, for the reason that `finish_listing` is one.
fn take_listing(
    link: &MotionLink,
    m: Motions,
    read: &ListingRead,
    unjudged: &BTreeSet<u64>,
) -> BTreeSet<u64> {
    if !link.is_alive() {
        return BTreeSet::new();
    }
    let synced = link.synced.get();
    m.store
        .try_update(|s| s.take_listing(read, unjudged, synced))
        .unwrap_or_default()
}

/// Ends the listing. A plain function, not part of the async block: the page may be gone by the time the answer
/// comes, so every reactive access is a `try_*` form (`tests/source_scan.rs`). The store has taken what was read.
fn finish_listing(
    link: &Rc<MotionLink>,
    m: Motions,
    session: RwSignal<SessionState>,
    read: ListingRead,
) {
    let result = read.into_result();
    let after = link
        .listings
        .borrow_mut()
        .ended(result.as_deref().is_some_and(unsettled));
    if !link.alive.get() {
        return;
    }
    // A `401` already ended the session (`authed_client`). A listing whose first page failed leaves everything as it is.
    if result.is_some() {
        // The ledger forgets the events that left the recap window (or the store), so they do not crowd out the ones that
        // can still be asked for.
        let now = now_ms();
        let _ = m.ledger.try_update(|g| {
            let _ = m.store.try_with_untracked(|s| {
                g.retain(|camera, event| s.recap_candidate(camera, event, now));
            });
        });
    }
    let _ = m.answered.try_set(true);
    match after {
        AfterRequery::Nothing => {}
        AfterRequery::RunAgain => list_motion(link, m, session, Pass::First),
        AfterRequery::RepeatLater(number) => {
            let link = Rc::clone(link);
            spawn_local(async move {
                sleep_ms(REPEAT_REQUERY_MS).await;
                if link.is_alive() && link.listings.borrow().is_newest(number) {
                    list_motion(&link, m, session, Pass::Repeat);
                }
            });
        }
    }
}

/// Takes one step of the event socket.
fn on_motion_step(link: &Rc<MotionLink>, m: Motions, session: RwSignal<SessionState>, step: &Step) {
    if let Step::Event(event) = step {
        let told = m.store.try_update(|s| s.take_live(event));
        let Some(told) = told else {
            return;
        };
        if told.recap {
            let _ = m
                .ledger
                .try_update(|g| g.defer(&event.camera, event.id, monotonic_ms()));
        }
        if told.waits {
            let (camera, id) = (event.camera.clone(), event.id);
            spawn_local(async move {
                sleep_ms(PENDING_WAIT_MS).await;
                let _ = m.store.try_update(|s| s.reveal(&camera, id));
            });
        }
        return;
    }
    let _ = m.store.try_update(|s| s.apply_step(step));
    // Every snapshot follows a time without the socket, the first one too: what changed since the last listing is only on the
    // server, and the server's list can be behind the snapshot, so it is read again now and once more later.
    if let Step::Snapshot { .. } = step {
        link.listings.borrow_mut().missed();
        list_motion(link, m, session, Pass::First);
    }
}

/// Reads the listing that seeds (and, after a gap, completes) the motion store: the pages of the window, newest first, up to
/// `motion::LIST_MAX_PAGES`. The loop is a thin driver of `motion::ListingRead`, which owns the query (the first page's, repeated
/// with the cursor added: the server binds a cursor to its filter), the bound and what to log (one `warn` line when the bound is
/// hit, or when a page after the first fails: the cameras whose events are only in the unread rest load as idle). A page that
/// fails ends the read and the pages before it are kept. One listing at a time: a request made while one runs is run once more
/// after it, and one after a snapshot, or that listed an event that is being judged, is repeated some seconds later (`Requeries`). One
/// more read looks up the events whose verdict the listing cannot tell (`MotionStore::take_listing`), if there are any. The
/// loop stops when the page is gone; every reactive access after an `.await` is a `try_*` form.
fn list_motion(link: &Rc<MotionLink>, m: Motions, session: RwSignal<SessionState>, pass: Pass) {
    if !link.listings.borrow_mut().start(pass) {
        return;
    }
    let unjudged = m
        .store
        .try_with_untracked(MotionStore::unjudged_closes)
        .unwrap_or_default();
    let link = Rc::clone(link);
    spawn_local(async move {
        let mut read = ListingRead::new();
        read_pages(&link, session, &mut read).await;
        if let Some(line) = read.warning() {
            web_sys::console::warn_1(&line.into());
        }
        let omitted = take_listing(&link, m, &read, &unjudged);
        if let Some(mut alarms) = read.false_alarms(&omitted) {
            read_pages(&link, session, &mut alarms).await;
            let _ = m
                .store
                .try_update(|s| s.take_false_alarms(&omitted, &alarms));
        }
        finish_listing(&link, m, session, read);
    });
}

/// Reads the pages of `read`. The first page's query is built from the clock then, and every later page repeats it
/// (`ListingRead::query`).
async fn read_pages(link: &MotionLink, session: RwSignal<SessionState>, read: &mut ListingRead) {
    while let Some(pairs) = read.query(now_ms()) {
        let borrowed: Vec<(&str, &str)> = pairs.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let result = authed_client(session)
            .get::<EventList>(&LIST_EVENTS, &[], &borrowed)
            .await;
        // The page may be gone: stop at once (`finish_listing` sees it too).
        if !link.is_alive() || !read.accept(result) {
            break;
        }
    }
}

/// How much longer than the cache's backoff the page waits before it asks for the capabilities again, so the ask is due when it
/// comes (the cache reads a monotonic clock, the wait is a timer).
const CAPABILITIES_RETRY_MARGIN_MS: u64 = 500;

/// How often the camera list is read again, seconds. The tile states come from this until the push of task #300.
const REFRESH_SECONDS: u64 = 10;

/// Everything the camera refresh reads and writes. All signals, so the struct is `Copy`.
#[derive(Clone, Copy)]
struct Feed {
    cameras: RwSignal<Vec<CameraDto>>,
    load: RwSignal<Load>,
    now: RwSignal<i64>,
    /// When the pending request started, if one is pending (the in-flight guard).
    in_flight: RwSignal<Option<i64>>,
    /// The number of the newest request; an answer to an older one is dropped.
    seq: RwSignal<u64>,
    /// When the list was last read successfully.
    updated_at: RwSignal<Option<i64>>,
    /// The last refresh failed, so the list on screen is old.
    stale: RwSignal<bool>,
    /// The session: a `401` from any call ends it (`SessionState::after_unauthenticated_from`).
    session: RwSignal<SessionState>,
}

/// Reads the camera list. A timer tick (`force` false) is skipped while a request is pending; the retry button
/// (`force`) always starts one and supersedes the pending one. Every reactive access after the `.await` is a `try_*`
/// form, because the page may be gone by then (a plain read of a disposed signal panics; `tests/source_scan.rs`).
fn refresh_cameras(feed: Feed, force: bool) {
    let started = now_ms();
    let pending = feed.in_flight.try_get_untracked().flatten();
    if !force && !may_start_refresh(pending, started) {
        return;
    }
    let Some(id) = feed.seq.try_update_untracked(|n| {
        *n = n.wrapping_add(1);
        *n
    }) else {
        return;
    };
    feed.in_flight.set(Some(started));
    spawn_local(async move {
        let result = authed_client(feed.session)
            .get::<CameraList>(&LIST_CAMERAS, &[], &[])
            .await;
        let finished = now_ms();
        // A newer request owns the page now (or the page is gone): drop this answer.
        if feed.seq.try_get_untracked() != Some(id) {
            return;
        }
        feed.in_flight.set(None);
        feed.now.set(finished);
        match result {
            Ok(list) => {
                feed.cameras.set(dedupe_by_id(list.cameras));
                feed.load.set(Load::Ready);
                feed.updated_at.set(Some(finished));
                feed.stale.set(false);
            }
            Err(_) => {
                // A `401` already ended the session (`authed_client`).
                // A refresh that fails keeps the last list on screen and says so; only the first read fails the page.
                if feed.load.try_get_untracked() == Some(Load::Ready) {
                    feed.stale.set(true);
                } else {
                    feed.load.set(Load::Failed);
                }
            }
        }
    });
}

/// Tile size and column count reach the stylesheet through the CSSOM, never a `style` attribute.
fn publish_layout(grid_ref: NodeRef<leptos::html::Div>, layout_now: Memo<Layout>) {
    Effect::new(move |_| {
        let (Some(grid), l) = (grid_ref.get(), layout_now.get()) else {
            return;
        };
        let element: &web_sys::Element = grid.as_ref();
        set_css_property(element, "--live-columns", &l.columns.max(1).to_string());
        set_css_property(element, "--live-tile-width", &format!("{}px", l.tile_width));
        set_css_property(
            element,
            "--live-tile-height",
            &format!("{}px", l.tile_height),
        );
    });
}

/// The notice above the grid and the stale notice. Two fixed elements whose text and attributes follow the state, so
/// the page builds few distinct views.
#[component]
fn Notices(feed: Feed) -> impl IntoView {
    let notice = Memo::new(move |_| Notice::of(feed.load.get(), feed.cameras.with(Vec::is_empty)));
    let updated = move || feed.updated_at.get().unwrap_or_default();
    view! {
        <p
            class="status"
            id=hooks::NOTICE
            role="status"
            hidden=move || notice.get() == Notice::None
            data-notice=move || notice.get().attribute()
        >
            {move || notice.get().text()}
        </p>
        {move || {
            (notice.get() == Notice::Error)
                .then(|| {
                    view! {
                        <button
                            id=hooks::RETRY
                            type="button"
                            on:click=move |_| {
                                feed.load.set(Load::Loading);
                                refresh_cameras(feed, true);
                            }
                        >
                            "Try again"
                        </button>
                    }
                })
        }}
        {move || {
            feed.stale
                .get()
                .then(|| {
                    view! {
                        <p class="stale" id=hooks::STALE role="status" data-updated-at=updated()>
                            {stale_text(updated(), feed.now.get())}
                        </p>
                    }
                })
        }}
    }
}

/// The Live page, for the router.
pub(crate) fn live_page(
    session: RwSignal<SessionState>,
    preferences: PreferencesOwner,
) -> impl IntoView {
    view! { <LivePage session preferences /> }
}

#[component]
fn LivePage(session: RwSignal<SessionState>, preferences: PreferencesOwner) -> impl IntoView {
    let cameras = RwSignal::new(Vec::<CameraDto>::new());
    let load = RwSignal::new(Load::Loading);
    let prefs = preferences.grid();
    let size = RwSignal::new(None::<Viewport>);
    let now = RwSignal::new(now_ms());
    let grid_ref = NodeRef::<leptos::html::Div>::new();

    let location = use_location();
    let selected =
        Memo::new(move |_| fullscreen_camera(&location.pathname.get()).map(str::to_owned));
    let covered = Memo::new(move |_| selected.with(Option::is_some));
    let visible = RwSignal::new(page_visible());
    let watch = StoredValue::new_local(VisibilityWatch::new(move || {
        // The page may be gone by the time the browser reports.
        let _ = visible.try_set(page_visible());
    }));
    let playback = Playback {
        visible,
        covered,
        session,
        from_grid: RwSignal::new(false),
    };
    provide_context(playback);
    let feed = Feed {
        cameras,
        load,
        now,
        in_flight: RwSignal::new(None),
        seq: RwSignal::new(0),
        updated_at: RwSignal::new(None),
        stale: RwSignal::new(false),
        session,
    };
    refresh_cameras(feed, false);
    let prefs_answered = RwSignal::new(false);
    // A failed read keeps what the application knows, or the defaults. The page may be gone by the time it answers.
    preferences.read(move |_| {
        let _ = prefs_answered.try_set(true);
    });

    // Motion (task #326): the events of the last two hours seed a store, which the event socket then keeps current; the page's
    // clock moves every second, so a window that has passed turns its tile idle.
    let clock = RwSignal::new(now_ms());
    let store = RwSignal::new(MotionStore::new());
    // Built for the cameras on the grid only: a camera removed from the registry in the last two hours is still in the listing
    // and must take neither a place nor a recap slot.
    let grid = Memo::new(move |_| {
        cameras.with(|c| c.iter().map(|c| c.id.clone()).collect::<BTreeSet<String>>())
    });
    let lists = Memo::new(move |_| {
        let window = prefs.with(|p| p.recent_window_ms);
        let now = clock.get();
        grid.with(|g| store.with(|s| s.lists_on(now, window, g)))
    });
    // The server's recap window (#618): the capabilities document of the page (one fetch, or a later retry; shared with the player) says how long an event
    // stays recap-able. Until it answers, or when it says nothing valid, the store uses `RECAP_WINDOW_FALLBACK_MS`.
    // A fetch that failed is asked again later (a tile's restart, #717), so the window is taken when the document arrives, not
    // only from this first answer.
    //
    // No recap is asked for before the first fetch has settled (`recap_ready`, #724): a server window shorter than the fallback
    // would otherwise be asked for an event it refuses. And a first fetch that failed is asked again by the page itself once
    // (`ask_capabilities_for_the_window`), so a tile that never restarts still gets the window (ADR 0008 section 8, #724).
    let recap_ready = RwSignal::new(false);
    ask_capabilities_for_the_window(session, store, recap_ready);
    let ledger = RwSignal::new(RecapLedger::new());
    let holders = Memo::new(move |_| {
        let window = prefs.with(|p| p.recent_window_ms);
        let now = clock.get();
        // Nothing holds a recap slot until the capabilities have settled: the window is not known before (#724).
        if !recap_ready.get() {
            return BTreeMap::new();
        }
        lists
            .with(|l| store.with(|s| ledger.with(|g| s.recap_holders(l, g.gave_up(), now, window))))
    });
    let motions = Motions {
        store,
        clock,
        prefs,
        holders,
        gate: RwSignal::new(false),
        ledger,
        answered: RwSignal::new(false),
    };
    provide_context(motions);
    let feed_live = RwSignal::new(LinkState::Connecting);
    let link = Rc::new(MotionLink {
        alive: Cell::new(true),
        synced: Cell::new(false),
        listings: RefCell::new(Requeries::default()),
    });
    list_motion(&link, motions, session, Pass::First);
    // One socket per page session, shared by every tile: the Recent page opens its own while it is on screen, and the two pages
    // are never on screen together.
    let events = EventLink::new(
        move || session_token(session),
        {
            let link = Rc::clone(&link);
            move |step| {
                if link.alive.get() {
                    on_motion_step(&link, motions, session, &step);
                }
            }
        },
        {
            let link = Rc::clone(&link);
            move |state| {
                link.synced.set(state == LinkState::Live);
                let _ = feed_live.try_set(state);
            }
        },
        // A definite revoke (`4401`): end the session the revoked connection was opened under; the route guard sends the
        // user to the login page.
        move |opened_under| end_session_from(session, opened_under),
        move || Box::pin(recheck_session(session)),
    );
    events.open();
    let socket = StoredValue::new_local(Some(events));
    let guard = StoredValue::new_local(Some(link));

    let timer = StoredValue::new_local(
        set_interval_with_handle(
            move || refresh_cameras(feed, false),
            Duration::from_secs(REFRESH_SECONDS),
        )
        .ok(),
    );
    let tick = StoredValue::new_local(
        set_interval_with_handle(
            move || {
                // The page may be gone by the time the browser's timer fires.
                let _ = clock.try_set(now_ms());
            },
            Duration::from_secs(MOTION_TICK_SECONDS),
        )
        .ok(),
    );
    let observer = StoredValue::new_local(None::<SizeObserver>);
    on_cleanup(move || {
        for handles in [timer, tick] {
            if let Some(Some(handle)) = handles.try_with_value(|h: &Option<IntervalHandle>| *h) {
                handle.clear();
            }
        }
        // The socket closes and the answers still on their way end themselves.
        let _ = socket.try_update_value(|slot| {
            if let Some(events) = slot.take() {
                events.stop();
            }
        });
        let _ = guard.try_update_value(|slot| {
            if let Some(link) = slot.take() {
                link.alive.set(false);
            }
        });
        // Dropping the observer disconnects it.
        let _ = observer.try_update_value(|o| *o = None);
        // Dropping the watch stops its listeners.
        let _ = watch.try_update_value(|w| *w = None);
    });
    Effect::new(move |_| {
        if let Some(grid) = grid_ref.get() {
            let element: &web_sys::Element = grid.as_ref();
            observer.set_value(SizeObserver::new(element, move |v| size.set(Some(v))));
        }
    });

    // Active motion first, then recent motion, then the registry order (nothing is pinned yet).
    let ordered =
        Memo::new(move |_| lists.with(|l| cameras.with(|c| order(c, &l.active, &l.recent, &[]))));
    let layout_now = Memo::new(move |_| {
        let p = prefs.get();
        let total = cameras.with(Vec::len);
        size.get()
            .map_or(Layout::EMPTY, |v| layout(v, p.min_tile, p.max_tiles, total))
    });
    publish_layout(grid_ref, layout_now);
    if let Some(LiveReady(flag)) = use_context::<LiveReady>() {
        Effect::new(move |_| {
            flag.set(live_data_ready(
                load.get(),
                prefs_answered.get(),
                motions.answered.get(),
                size.with(Option::is_some),
            ));
        });
        on_cleanup(move || {
            // The shell may be gone first.
            let _ = flag.try_set(false);
        });
    }
    // The tile link that holds keyboard focus, or last did while focus is in the grid (#619): the place of the roving tabindex.
    // It is `None` once focus has left the grid.
    let roving = RwSignal::new(None::<String>);
    // How the focus got here (#619, #706). `keyboard` is `true` once a navigation key (Tab, an arrow in the grid, Home, End, no
    // Ctrl/Alt/Meta) has been pressed, and `false` before any has been. It ends on: a pointer click (`detail` and `pointerType`
    // say a pointer made it, not Enter or Space on a link or button); a focus move that came with a pointer press (a drag off the
    // tile, Ctrl+click on macOS, a long press, which make no click); a right or middle press, once it is over (`pointerup`, or
    // the `pointermove` with no button down of a release the page never saw, both of the pointer that made the press, after
    // `mouseup` and `auxclick`, so the pinned tile stays under the pointer for the whole gesture); a mouse or pen press the
    // browser took over (`pointercancel` of that pointer; a cancelled touch changes nothing); and `KEYBOARD_IDLE_MS` with no
    // key down (a wall display nobody is at). Unknown is not keyboard: focus a script placed (a close that restores it, a deep
    // link) never pins on its own. A mode that has ended never comes back by itself: only a navigation key turns it on again.
    // `last_key` is the clock of the last key down; and whether the window has focus: a blurred window is not navigating.
    let keyboard = RwSignal::new(false);
    let last_key = RwSignal::new(now_ms());
    // A pointer press is down (set by `pointerdown`, cleared by `pointerup`, `pointercancel` of its pointer, a key down or a
    // blur): a focus move while it is set is the pointer's, whatever happens to the click. A plain cell, nothing renders from it.
    let pressing = StoredValue::new(false);
    // The pointer (`PointerEvent.pointerId`) and button (`MouseEvent.button`) of that press, kept so that a release the page never
    // sees (a context menu takes it) can be told from a left press and ended the same way (see `end_press`), and so that only
    // that pointer's `pointermove`, `pointercancel` and `pointerup` end it: a pen hovering, or a touch cancelled, while a mouse
    // button is held is another pointer's event.
    let pressed_button = StoredValue::new(None::<(i32, i16)>);
    let window_focused = RwSignal::new(
        web_sys::window()
            .and_then(|w| w.document())
            .is_none_or(|d| d.has_focus().unwrap_or(true)),
    );
    // Keyboard mode that counts: set, in a focused window, with a key down in the last `KEYBOARD_IDLE_MS` (the page clock ticks
    // every second, so the pin drops within a second of the limit), or with a full-screen view open over the grid: the count is
    // paused while the view is open (the user is watching, not away), so a gap between ticks cannot end the mode under it. A mode
    // that had expired before the view opened is ended when it opens (the effect on `covered` below), so it cannot be held.
    let pin_on = Memo::new(move |_| {
        keyboard.get()
            && window_focused.get()
            && (covered.get() || keyboard_fresh(last_key.get(), clock.get()))
    });
    // The tiles shown, in the order the grid shows them (motion first). A tile that holds keyboard focus is pinned (#619): when
    // motion would push it into the "+N more" overflow it keeps the last place instead, so a reorder never unmounts the element
    // a keyboard user is on (focus would drop to the page). The pin applies only to keyboard focus in a focused window and ends
    // when focus leaves the grid; for a pointer, motion wins and focus moves to the tile now at the old place.
    let shown_ids = Memo::new(move |_| {
        let shown = usize::try_from(layout_now.get().visible).unwrap_or(0);
        let pinned = roving.get().filter(|_| pin_on.get());
        cameras.with(|c| {
            let mut ids = ordered
                .get()
                .into_iter()
                .take(shown)
                .filter_map(|i| c.get(i).map(|camera| camera.id.clone()))
                .collect::<Vec<String>>();
            if let Some(pinned) = pinned
                && !ids.contains(&pinned)
                && c.iter().any(|camera| camera.id == pinned)
                && let Some(last) = ids.last_mut()
            {
                *last = pinned;
            }
            ids
        })
    });
    // The same tiles in the order of the DOM: a tile keeps its slot while it is shown (`dom_slots`, #731), and is placed by its
    // `--tile-order` (CSS `order`). A tile that moves up the grid keeps its place in the document (moving a `<video>` in the DOM
    // would pause it), and so does a tile that stays shown while others come and go: the keyed `<For>` takes a tile whose index
    // changed out of the document and puts it back, which blurs a focused tile and ends the pin with its roving place.
    let visible_ids = Memo::new(move |previous: Option<&Vec<String>>| {
        let registry: Vec<String> =
            cameras.with(|c| c.iter().map(|camera| camera.id.clone()).collect());
        shown_ids.with(|shown| dom_slots(previous.map_or(&[][..], Vec::as_slice), shown, &registry))
    });
    // Keyboard focus follows the visual order, not the DOM's (#619). The DOM keeps each tile's slot (a moved `<video>`
    // pauses), so a plain Tab would walk the tiles in the wrong order after a motion reorder. One tile link is in the tab order
    // (a roving tabindex: the tile that holds focus, else the first visual one), and Tab, the arrows, Home and End move focus to
    // the tile at the wanted place. Focus never moves a tile, so a reorder under focus keeps it.
    // Shift+Tab is down (set by the bare keydown, cleared by any keyup, a press, a blur or a hidden page): the focus that arrives
    // in between is the browser's backwards step, never a script's or a click's. A keyup that goes to the browser's own UI never
    // reaches the page, so the other clears keep the flag from sticking.
    let shift_tab_down = RwSignal::new(false);
    let down_listener = window_event_listener(leptos::ev::keydown, move |ev| {
        let key = ev.key();
        let bare_shift_tab =
            key == "Tab" && ev.shift_key() && !ev.ctrl_key() && !ev.alt_key() && !ev.meta_key();
        let _ = shift_tab_down.try_set(bare_shift_tab);
        let _ = window_focused.try_set(true);
        // A key is the keyboard's: no pointer press is in progress any more. A mode that expired is over for good (a later key
        // that is no navigation key must not bring it back), and any key down restarts the idle count. Under a full-screen view
        // the count is paused, so the mode has not expired whatever the clock says (a sleep or a throttled tab can leave a gap
        // of a minute or more): the effect on `covered` ended a mode that was stale when the view opened.
        let _ = pressing.try_set_value(false);
        let _ = pressed_button.try_set_value(None);
        let now = now_ms();
        if !covered.try_get_untracked().unwrap_or(false)
            && !last_key
                .try_get_untracked()
                .is_some_and(|at| keyboard_fresh(at, now))
        {
            let _ = keyboard.try_set(false);
        }
        let _ = last_key.try_set(now);
        // The grid's own filter (`on_key_down`): no Ctrl, Alt or Meta, and Shift only with Tab, so Alt+Left (history), Shift+Arrow
        // (selection) and Ctrl+Home are the browser's and do not make a keyboard user. Arrows, Home and End count only inside the
        // grid (they scroll the page or drive the full-screen view elsewhere); Tab counts anywhere, it is how one gets in.
        let plain = !ev.ctrl_key() && !ev.alt_key() && !ev.meta_key();
        if plain
            && let Some(focus_key) = FocusKey::from_key(&key)
            && focus_key.taken_with_shift(ev.shift_key())
            && (matches!(focus_key, FocusKey::Tab)
                || grid_ref
                    .get_untracked()
                    .is_some_and(|grid| target_in(grid.as_ref(), ev.target())))
        {
            let _ = keyboard.try_set(true);
        }
    });
    let up_listener = window_event_listener(leptos::ev::keyup, move |_| {
        let _ = shift_tab_down.try_set(false);
    });
    // The end of a pointer press of `button`, however the page learns of it (`pointerup`, or a pointer event with no button down
    // after a release that never came). A right or middle press ends keyboard mode here, one task later: `mouseup` and `auxclick`
    // (and `contextmenu`) are dispatched in the same task, after `pointerup`, and the pinned tile must stay under the pointer for
    // all of them. The tile that took the press had its focus placed in `on_focus_in`.
    let end_press = move |button: i16| {
        let _ = pressing.try_set_value(false);
        let _ = pressed_button.try_set_value(None);
        if button != 0 {
            set_timeout(
                move || {
                    let _ = keyboard.try_set(false);
                },
                Duration::ZERO,
            );
        }
    };
    let press_listener = window_event_listener(leptos::ev::pointerdown, move |ev| {
        // No press ends keyboard mode here: the tile under the pointer must stay put until the gesture is over (a click on it,
        // a right press's menu, a middle click's `auxclick`). A right or middle press ends the mode in `end_press`, a click on
        // `click`, and a press that moves focus to another tile in `on_focus_in` (`pressing`).
        let _ = shift_tab_down.try_set(false);
        let _ = window_focused.try_set(true);
        let _ = pressing.try_set_value(true);
        let _ = pressed_button.try_set_value(Some((ev.pointer_id(), ev.button())));
    });
    let release_listener = window_event_listener(leptos::ev::pointerup, move |ev| {
        // Another pointer's release (a pen lifted while a mouse button is held) is not this press's.
        if press_is_of(pressed_button.try_get_value().flatten(), ev.pointer_id()) {
            end_press(ev.button());
        }
    });
    // A press whose release the page never sees (Chrome on Linux and macOS opens the context menu on a right press, and the menu
    // takes the release): a pointer event that reports no button down means the gesture is over.
    let move_listener = window_event_listener(leptos::ev::pointermove, move |ev| {
        if ev.buttons() == 0
            && let Some((pointer, button)) = pressed_button.try_get_value().flatten()
            && pointer == ev.pointer_id()
        {
            end_press(button);
        }
    });
    // The browser took a mouse or pen press over (a link dragged off its tile): no `pointerup` and no `click` come. That is a
    // pointer's gesture, and it ends keyboard mode. A cancelled touch (a scroll, a palm) changes nothing (#619): the pin stays.
    let cancel_listener = window_event_listener(leptos::ev::pointercancel, move |ev| {
        if !press_is_of(pressed_button.try_get_value().flatten(), ev.pointer_id()) {
            return;
        }
        if ev.pointer_type() != "touch" && pressing.try_get_value().unwrap_or(false) {
            let _ = keyboard.try_set(false);
        }
        let _ = pressing.try_set_value(false);
        let _ = pressed_button.try_set_value(None);
    });
    // A pointer click (after the tile's own handler) ends keyboard mode: from then on motion wins. The `click` that Enter or Space
    // makes on a link or button is the keyboard's and must not end the mode (the pin would drop under an open full-screen view
    // and focus would go to the mover on Escape). Chromium gives it `detail` 0; `pointerType` "" is the standard's mark of it,
    // for an engine that gives it a `detail` of 1 (Firefox and Safari were not checked here: see `click_is_keyboard`).
    let click_listener = window_event_listener(leptos::ev::click, move |ev| {
        let pointer_type = ev
            .dyn_ref::<web_sys::PointerEvent>()
            .map(web_sys::PointerEvent::pointer_type);
        if !click_is_keyboard(ev.detail(), pointer_type.as_deref()) {
            let _ = keyboard.try_set(false);
        }
    });
    let blur_listener = window_event_listener(leptos::ev::blur, move |_| {
        let _ = shift_tab_down.try_set(false);
        let _ = pressing.try_set_value(false);
        let _ = pressed_button.try_set_value(None);
        let _ = window_focused.try_set(false);
    });
    let focus_listener = window_event_listener(leptos::ev::focus, move |_| {
        let _ = window_focused.try_set(true);
    });
    let hidden_listener = window_event_listener(leptos::ev::visibilitychange, move |_| {
        let _ = shift_tab_down.try_set(false);
    });
    on_cleanup(move || {
        down_listener.remove();
        up_listener.remove();
        press_listener.remove();
        release_listener.remove();
        move_listener.remove();
        cancel_listener.remove();
        click_listener.remove();
        blur_listener.remove();
        focus_listener.remove();
        hidden_listener.remove();
    });
    // Where the focused tile is in the visual order, for the tile that takes its place when it goes: kept current as motion
    // moves it (it stops changing once the tile is not shown any more).
    let last_place = StoredValue::new(0_usize);
    Effect::new(move |_| {
        let at = roving.with(|r| {
            let id = r.as_deref()?;
            shown_ids.with(|shown| shown.iter().position(|x| x == id))
        });
        if let Some(at) = at {
            let _ = last_place.try_set_value(at);
        }
    });
    let on_focus_in = move |ev: leptos::ev::FocusEvent| {
        let Some(id) = tile_link_camera(ev.target()) else {
            return;
        };
        // Shift+Tab from after the grid enters at the last visual tile, the mirror of Tab from before it: the browser puts focus
        // on the one tab stop, so move on to the last tile. Only keyboard focus on the tab stop is moved, never a click.
        let to = shown_ids.with_untracked(|shown| {
            let stop = roving.with_untracked(|r| tab_stop(r.as_deref(), shown));
            let at = shown.iter().position(|x| *x == id);
            let entered_backwards = shift_tab_down.get_untracked()
                && stop.is_some()
                && stop == at
                && focus_came_from_after(ev.related_target(), ev.target());
            entered_backwards.then(|| shown.last().cloned()).flatten()
        });
        if let (Some(last), Some(grid)) = (to, grid_ref.get_untracked())
            && last != id
        {
            let grid: &web_sys::Element = grid.as_ref();
            if focus_tile_link(grid, &last) {
                return;
            }
        }
        // Focus that came with a pointer press is the pointer's, not the keyboard's, whether or not a click follows (a press dragged
        // off the tile, Ctrl+click on macOS, a touch long press): the new tile must not be pinned.
        if pressing.try_get_value().unwrap_or(false) {
            let _ = keyboard.try_set(false);
        }
        if roving.with_untracked(|r| r.as_deref() != Some(id.as_str())) {
            roving.set(Some(id));
        }
    };
    // Declared below: the restore needs `shown_ids` and the roving place, and the focusout of a removed tile needs the restore.
    let restore_focus = move || {
        let Some(grid) = grid_ref.try_get_untracked().flatten() else {
            return;
        };
        let grid: &web_sys::Element = grid.as_ref();
        let target = shown_ids
            .try_with_untracked(|shown| {
                let place = last_place.try_get_value()?;
                let at = roving
                    .try_with_untracked(|r| restore_target(r.as_deref(), place, shown))
                    .flatten()?;
                shown.get(at).cloned()
            })
            .flatten();
        if let Some(target) = target {
            let _ = focus_tile_link(grid, &target);
        }
    };
    let on_focus_out = move |ev: leptos::ev::FocusEvent| {
        let Some(grid) = grid_ref.get_untracked() else {
            return;
        };
        let grid: &web_sys::Element = grid.as_ref();
        // A full-screen view over the grid makes it inert, which blurs the tile that opened it: the place is kept for the close.
        if covered.get_untracked() {
            return;
        }
        if !focus_left_grid(grid, ev.related_target()) || roving.with_untracked(Option::is_none) {
            return;
        }
        let lost = tile_link_camera(ev.target());
        if ev.related_target().is_some() {
            // Out of the grid, the next Tab in enters at the first visual tile.
            roving.set(None);
            return;
        }
        // Focus went to nothing. A tile that is removed from the page (motion moved it into the overflow, or its camera went)
        // blurs the same way, so look again once the tiles have been added and removed: a tile that is gone hands focus to the
        // tile at its old place, anything else is focus leaving the grid.
        spawn_local(async move {
            leptos::task::tick().await;
            let Some(grid) = grid_ref.try_get_untracked().flatten() else {
                return;
            };
            let grid: &web_sys::Element = grid.as_ref();
            let gone = lost.is_some_and(|id| {
                shown_ids
                    .try_with_untracked(|shown| !shown.contains(&id))
                    .unwrap_or(false)
            });
            if gone && focus_on_page() {
                restore_focus();
            } else if focus_left_grid(grid, None) {
                let _ = roving.try_set(None);
            }
        });
    };
    // The idle count follows the page clock (#706). While a full-screen view is open it is paused (`pin_on` holds whatever the
    // count says): the user is watching, not away, the grid is covered, and the tile that opened the view must still be shown
    // when it closes (focus goes back to it, #619). Nothing ticks the count while covered, so a gap between ticks cannot end a
    // live hold, and a mode that had expired before the view opened is ended when it opens (a view opened by the Forward button
    // must not bring it back). When the view closes the count restarts: the mode lasts the limit from then. A wall clock that
    // stepped back (NTP, a user) must not hold the mode past the limit either: the count restarts from the earlier instant, so
    // the step costs at most the limit.
    Effect::new(move |was_covered: Option<bool>| {
        let is_covered = covered.get();
        if is_covered && was_covered != Some(true) {
            if !last_key
                .try_get_untracked()
                .is_some_and(|at| keyboard_fresh(at, now_ms()))
            {
                let _ = keyboard.try_set(false);
            }
        } else if !is_covered && was_covered == Some(true) {
            let _ = last_key.try_set(now_ms());
        }
        is_covered
    });
    // Each tick, with no view open: a mode whose count has run out ends here for good (before the clamp below, which would make
    // a stale `last_key` look fresh again and bring the mode back), then a wall clock that stepped back restarts the count.
    Effect::new(move |_| {
        let at = clock.get();
        if covered.get_untracked() {
            return;
        }
        let Some(key_at) = last_key.try_get_untracked() else {
            return;
        };
        if !keyboard_fresh(key_at, at) {
            let _ = keyboard.try_set(false);
        } else if key_at > at {
            let _ = last_key.try_set(at);
        }
    });
    // `restore_focus` (above) puts focus on the tile that has the roving place, or on the tile now at its old place when it is
    // gone (moved into the overflow by motion for a pointer, or removed): never on the page while the grid has tiles.
    // Closing the full-screen view puts focus back on the tile that opened it, which is the tab stop again.
    Effect::new(move |was_covered: Option<bool>| {
        let is_covered = covered.get();
        if was_covered == Some(true) && !is_covered {
            restore_focus();
        }
        is_covered
    });
    // The focused tile left the shown set (a pointer's reorder, no pin) or the camera list, and focus fell to the page: restore it.
    // A roving place whose camera is gone is cleared (no focusout comes when an element is removed).
    Effect::new(move |_| {
        let Some(id) = roving.get() else {
            return;
        };
        let present = cameras.with(|c| c.iter().any(|x| x.id == id));
        let shown = shown_ids.get();
        if !covered.get_untracked() && !shown.contains(&id) {
            // After the tiles have been added and removed: only then has focus fallen to the page.
            spawn_local(async move {
                leptos::task::tick().await;
                if focus_on_page() {
                    restore_focus();
                }
                if !present && roving.try_get_untracked().flatten().as_deref() == Some(id.as_str())
                {
                    let _ = roving.try_set(None);
                }
            });
        } else if !present {
            roving.set(None);
        }
    });
    let on_key_down = move |ev: leptos::ev::KeyboardEvent| {
        if ev.default_prevented() || ev.ctrl_key() || ev.alt_key() || ev.meta_key() {
            return;
        }
        let (Some(key), Some(id), Some(grid)) = (
            FocusKey::from_key(&ev.key()),
            tile_link_camera(ev.target()),
            grid_ref.get_untracked(),
        ) else {
            return;
        };
        // Shift is Tab's own; with an arrow, Home or End it is the browser's (selection, caret browsing).
        if !key.taken_with_shift(ev.shift_key()) {
            return;
        }
        let columns = usize::try_from(layout_now.get_untracked().columns).unwrap_or(1);
        let to = shown_ids.with_untracked(|shown| {
            let at = shown.iter().position(|x| *x == id)?;
            let to = focus_step(key, ev.shift_key(), at, shown.len(), columns)?;
            shown.get(to).cloned()
        });
        if let Some(to) = to {
            let grid: &web_sys::Element = grid.as_ref();
            if focus_tile_link(grid, &to) {
                ev.prevent_default();
            }
        }
    };
    let more = Memo::new(move |_| more_count(cameras.with(Vec::len), layout_now.get().visible));

    view! {
        <section
            class="live"
            id=hooks::PAGE
            data-ws-sessions=crate::player::ws_sessions()
            data-motion-feed=move || match feed_live.get() {
                LinkState::Live => "synced",
                LinkState::Connecting => "connecting",
                LinkState::Busy => "busy",
                LinkState::SignedOut => "signed-out",
            }
            data-motion-now=move || clock.get()
        >
            <h1 class="sr-only">"Live"</h1>
            <Notices feed />
            {move || {
                (feed_live.get() == LinkState::Busy)
                    .then(|| {
                        view! {
                            <p class="notice" id="live-busy" role="status">
                                "Server busy, retrying: motion updates will resume."
                            </p>
                        }
                    })
            }}
            <div
                class="live-grid"
                id=hooks::GRID
                node_ref=grid_ref
                data-columns=move || layout_now.get().columns
                data-rows=move || layout_now.get().rows
                data-visible=move || layout_now.get().visible
                data-total=move || cameras.with(Vec::len)
                data-tile-width=move || layout_now.get().tile_width
                data-tile-height=move || layout_now.get().tile_height
                data-below-minimum=move || flag(layout_now.get().below_minimum)
                inert=move || covered.get()
                on:focusin=on_focus_in
                on:focusout=on_focus_out
                on:keydown=on_key_down
            >
                <For
                    each=move || visible_ids.get()
                    key=|id| id.clone()
                    children=move |id| view! { <Tile id cameras now shown_ids roving /> }
                />
            </div>
            <p class="live-more" id=hooks::MORE data-more-count=move || more.get() aria-live="polite">
                {move || {
                    let n = more.get();
                    (n > 0).then(|| format!("+{n} more"))
                }}
            </p>
            {move || selected.get().map(|id| view! { <FullScreen id cameras playback /> })}
        </section>
    }
}

#[component]
fn Tile(
    id: String,
    cameras: RwSignal<Vec<CameraDto>>,
    now: RwSignal<i64>,
    shown_ids: Memo<Vec<String>>,
    roving: RwSignal<Option<String>>,
) -> impl IntoView {
    let playback = expect_context::<Playback>();
    let motions = expect_context::<Motions>();
    let navigate = use_navigate();
    let camera = {
        let id = id.clone();
        Memo::new(move |_| cameras.with(|c| c.iter().find(|x| x.id == id).cloned()))
    };
    let state = Memo::new(move |_| {
        camera.with(|c| tile_state(c.as_ref().and_then(|c| c.connection.as_ref())))
    });
    // Motion (task #326): the outline, the place in the order, and the recap that replaces the live picture while the motion is
    // recent.
    let motion = {
        let id = id.clone();
        Memo::new(move |_| motions.state(&id))
    };
    let position = {
        let id = id.clone();
        Memo::new(move |_| shown_ids.with(|ids| ids.iter().position(|x| *x == id)))
    };
    // The one tile link in the tab order (#619).
    let in_tab_order = Memo::new(move |_| {
        position.get().is_some()
            && roving.with(|r| shown_ids.with(|ids| tab_stop(r.as_deref(), ids)) == position.get())
    });
    let recap_key = {
        let id = id.clone();
        Memo::new(move |_| motions.recap_key(&id))
    };
    let recap_given_up = {
        let id = id.clone();
        Memo::new(move |_| motions.recap_given_up(&id))
    };
    let recap_status = RwSignal::new(RecapStatus::None);
    let recap_nudge = RwSignal::new(0_u32);

    // Live video (task #305): the sub stream while the tile is in the viewport, the page is visible, nothing covers it
    // and the camera is not offline.
    let article_ref = NodeRef::<leptos::html::Article>::new();
    let video_ref = NodeRef::<leptos::html::Video>::new();
    // Not in view until the observer says so: a tile below the fold must never open a request on its way to being
    // reported out of view (the observer reports once on `observe`).
    let in_view = RwSignal::new(false);
    let status = RwSignal::new(Status::Stopped);
    let transport = RwSignal::new("none");
    let view_observer = StoredValue::new_local(None::<ViewObserver>);
    let stream = StoredValue::new_local(None::<TileStream>);
    let recap_ref = NodeRef::<leptos::html::Video>::new();
    let recap = StoredValue::new_local(None::<RecapPlayer>);
    // The tile is placed by CSS `order`, through the CSSOM (the CSP refuses a `style` attribute).
    Effect::new(move |_| {
        if let (Some(article), Some(place)) = (article_ref.get(), position.get()) {
            let element: &web_sys::Element = article.as_ref();
            set_css_property(element, "--tile-order", &place.to_string());
        }
    });
    Effect::new(move |_| {
        if let Some(article) = article_ref.get() {
            let element: &web_sys::Element = article.as_ref();
            view_observer.set_value(ViewObserver::new(element, move |inside| {
                let _ = in_view.try_set(inside);
            }));
        }
    });
    {
        let id = id.clone();
        Effect::new(move |_| {
            let Some(video) = video_ref.get() else {
                return;
            };
            // A recap that loops on the tile takes the place of the live picture, and with it the live request.
            let want = tile_streams(
                in_view.get(),
                playback.visible.get(),
                playback.covered.get(),
                &state.get(),
            ) && !recap_status.get().shows_recap();
            stream.update_value(|slot| {
                let tile = slot.get_or_insert_with(|| {
                    // Read once, untracked, on purpose: the stream is created with the tile and keeps its profile and its
                    // fallbacks for the tile's life, so a camera list refresh never swaps a playing stream. A camera that
                    // gains or loses its sub stream is picked up when the page next builds its tiles.
                    let has_sub = camera
                        .with_untracked(|c| c.as_ref().is_some_and(|c| c.streams.sub.is_some()));
                    TileStream::new(
                        video,
                        id.clone(),
                        tile_profile(has_sub),
                        has_sub,
                        playback.session,
                        status,
                        transport,
                    )
                });
                if want {
                    tile.start();
                } else {
                    tile.stop();
                }
            });
        });
    }
    {
        let id = id.clone();
        Effect::new(move |_| {
            let Some(video) = recap_ref.get() else {
                return;
            };
            let key = recap_key.get();
            let run = in_view.get()
                && playback.visible.get()
                && !playback.covered.get()
                && matches!(state.get(), TileState::Idle);
            let speed = motions.prefs.with(|p| p.recap_speed);
            let gate_free = !motions.gate.get();
            recap_nudge.track();
            recap.update_value(|slot| {
                // Made when the tile first wants a recap; a tile that never has one holds no player.
                if slot.is_none() && key.is_none() {
                    return;
                }
                let player = slot.get_or_insert_with(|| {
                    RecapPlayer::new(
                        video,
                        id.clone(),
                        playback.csrf(),
                        playback.session,
                        RecapSignals {
                            status: recap_status,
                            gate: motions.gate,
                            ledger: motions.ledger,
                            nudge: recap_nudge,
                        },
                    )
                });
                player.drive(key, run, speed, gate_free);
            });
        });
    }
    on_cleanup(move || {
        // Dropping the stream aborts its request and closes its socket; dropping the recap ends its request, revokes its object
        // URL and gives the page's fetch gate back.
        let _ = stream.try_update_value(|s| *s = None);
        let _ = recap.try_update_value(|r| *r = None);
        let _ = view_observer.try_update_value(|o| *o = None);
    });

    let href = fullscreen_path(&id).unwrap_or_default();
    let open = {
        let href = href.clone();
        move |ev: leptos::ev::MouseEvent| {
            // A modified click or another button is the browser's own (a new tab, a download).
            if ev.default_prevented()
                || ev.button() != 0
                || ev.ctrl_key()
                || ev.meta_key()
                || ev.shift_key()
                || ev.alt_key()
            {
                return;
            }
            ev.prevent_default();
            playback.from_grid.set(true);
            navigate(
                &href,
                NavigateOptions {
                    scroll: false,
                    ..NavigateOptions::default()
                },
            );
        }
    };
    let label = move || {
        camera.with(|c| {
            c.as_ref()
                .map(|c| format!("Open {} full screen", c.display_name))
        })
    };
    view! {
        <article
            class=hooks::TILE_CLASS
            node_ref=article_ref
            data-camera-id=id
            data-tile-state=move || state.get().attribute()
            data-stream-state=move || status.get().attribute()
            data-transport=move || transport.get()
            data-motion=move || motion.get().attribute()
            data-position=move || position.get()
            data-recap=move || recap_attribute(recap_status.get(), recap_given_up.get())
            data-recap-speed=move || {
                recap_status.get().shows_recap().then(|| motions.prefs.with(|p| p.recap_speed))
            }
            data-offline-reason=move || match state.get() {
                TileState::Offline { reason, .. } => Some(reason.attribute()),
                TileState::Idle => None,
            }
            data-offline-since=move || match state.get() {
                TileState::Offline { since_ms, .. } => Some(since_ms),
                TileState::Idle => None,
            }
        >
            <h2 class="tile-name" data-hook=hooks::HOOK_NAME>
                {move || camera.with(|c| c.as_ref().map(|c| c.display_name.clone()))}
            </h2>
            // `data-wl-live` marks the box that holds every moving picture of the tile (the live video and the recap loop), so
            // the harness's inspector sheet masks it in a screenshot (ADR 0011 section 5 item 7, #637). Its size comes from
            // the tile's CSS, never from the stream.
            <div class="tile-media" data-wl-live="">
                <video class="tile-video" node_ref=video_ref muted playsinline aria-hidden="true"></video>
                <video
                    class=hooks::RECAP_VIDEO_CLASS
                    node_ref=recap_ref
                    muted
                    loop
                    playsinline
                    aria-hidden="true"
                    hidden=move || !recap_status.get().shows_recap()
                ></video>
            </div>
            {move || match state.get() {
                TileState::Idle => ().into_any(),
                TileState::Offline { reason, .. } => {
                    view! {
                        <p class="tile-offline">
                            <span data-hook=hooks::HOOK_REASON>{reason.text()}</span>
                            " \u{b7} "
                            <span data-hook=hooks::HOOK_SINCE>
                                {move || {
                                    camera
                                        .with(|c| {
                                            c.as_ref()
                                                .and_then(|c| c.connection.as_ref())
                                                .map(|conn| offline_time_text(conn, now.get()))
                                        })
                                }}
                            </span>
                        </p>
                    }
                        .into_any()
                }
            }}
            <a
                class=hooks::OPEN_CLASS
                href=href
                aria-label=label
                data-hook=hooks::HOOK_OPEN
                tabindex=move || if in_tab_order.get() { "0" } else { "-1" }
                on:click=open
            ></a>
        </article>
    }
}

/// The full-screen view of one camera (task #305): the main stream over the grid, which stays mounted underneath so the
/// page keeps its scroll offset. Esc, the close button, the browser's back and a swipe down close it.
#[component]
fn FullScreen(id: String, cameras: RwSignal<Vec<CameraDto>>, playback: Playback) -> impl IntoView {
    let navigate = use_navigate();
    let motions = expect_context::<Motions>();
    // Where the address says the view is (task #309): `?t=<UTC ms>` is recorded playback from there, anything else is live.
    let search = use_location().search;
    let at = Memo::new(move |_| playback_time(&search.get()));
    let name = {
        let id = id.clone();
        Memo::new(move |_| {
            cameras.with(|c| {
                c.iter()
                    .find(|x| x.id == id)
                    .map(|c| c.display_name.clone())
            })
        })
    };
    // Opened with no time in the address, for a camera with no active motion and an event inside the window: playback starts at
    // that event (plan, "Full-screen camera view"). Decided once per opening, when the listing has answered: a "Go live" afterwards
    // is the user's and is not undone.
    let decided = Rc::new(Cell::new(false));
    let memory = use_context::<ArchiveMemory>();
    // Opened by a click on the Archive page (task #761): the address is the one it left in its memory, so closing is a step back
    // to it (with its camera, day and scroll), as for a tile.
    {
        let location = use_location();
        let search = location.search.get_untracked();
        let query = search.trim_start_matches('?');
        let here = if query.is_empty() {
            location.pathname.get_untracked()
        } else {
            format!("{}?{query}", location.pathname.get_untracked())
        };
        let from_archive = memory.is_some_and(|m| {
            m.0.with_untracked(|r| opened_from_archive(r.as_ref(), &here))
        });
        if from_archive {
            playback.from_grid.set(true);
        }
    }
    {
        let (id, navigate, decided) = (id.clone(), navigate.clone(), Rc::clone(&decided));
        Effect::new(move |_| {
            if !motions.answered.get() || decided.replace(true) {
                return;
            }
            if at.get_untracked().is_some() {
                return;
            }
            let window = motions.prefs.with_untracked(|p| p.recent_window_ms);
            let start = motions
                .store
                .with_untracked(|s| s.fullscreen_start(&id, now_ms(), window));
            if let Some(path) = start.and_then(|ms| playback_path(&id, ms)) {
                navigate(
                    &path,
                    NavigateOptions {
                        replace: true,
                        scroll: false,
                        ..NavigateOptions::default()
                    },
                );
            }
        });
    }
    // The events of this camera, for the markers on the timeline.
    let events: EventSpans = {
        let id = id.clone();
        std::sync::Arc::new(move |from, to| {
            let now = motions.clock.get();
            motions.store.with(|s| s.markers(&id, from, to, now))
        })
    };
    let video_ref = NodeRef::<leptos::html::Video>::new();
    let close_ref = NodeRef::<leptos::html::Button>::new();
    let status = RwSignal::new(Status::Stopped);
    let transport = RwSignal::new("none");
    let stream = StoredValue::new_local(None::<TileStream>);
    {
        let id = id.clone();
        Effect::new(move |_| {
            let Some(video) = video_ref.get() else {
                return;
            };
            // Recorded playback closes the live request: one `<video>`, one source at a time.
            let want = playback.visible.get() && at.with(Option::is_none);
            stream.update_value(|slot| {
                let full = slot.get_or_insert_with(|| {
                    // Known limit: `has_sub` is read once, untracked. On a deep link (`/live/<id>` opened before the camera
                    // list has loaded) the list is empty, so `has_sub` is false and a camera that has a sub stream
                    // falls back from main straight to keyframes instead of to its sub stream. It costs only that
                    // fallback step; filed as a follow-up.
                    TileStream::new(
                        video,
                        id.clone(),
                        Profile {
                            stream: Role::Main,
                            mode: Mode::All,
                        },
                        cameras.with_untracked(|c| {
                            c.iter()
                                .find(|x| x.id == id)
                                .is_some_and(|c| c.streams.sub.is_some())
                        }),
                        playback.session,
                        status,
                        transport,
                    )
                });
                if want {
                    full.start();
                } else {
                    full.stop();
                }
            });
        });
    }
    // Focus moves into the view, so Esc and the keyboard act on it.
    Effect::new(move |_| {
        if let Some(button) = close_ref.get() {
            let _ = button.focus();
        }
    });
    // Closing acts once per view: a second Esc (or a key repeat) before the view is gone must not step back again, out of
    // the page.
    let closing = Rc::new(Cell::new(false));
    let close = {
        let navigate = navigate.clone();
        move || {
            if closing.replace(true) {
                return;
            }
            if playback.from_grid.get_untracked() {
                history_back();
            } else {
                navigate(
                    Section::Live.path(),
                    NavigateOptions {
                        replace: true,
                        scroll: false,
                        ..NavigateOptions::default()
                    },
                );
            }
        }
    };
    let key_listener = StoredValue::new_local(Some(window_event_listener(leptos::ev::keydown, {
        let close = close.clone();
        move |ev: leptos::ev::KeyboardEvent| {
            if ev.key() == "Escape" && !ev.repeat() {
                close();
            }
        }
    })));
    on_cleanup(move || {
        let _ = key_listener.try_update_value(|h: &mut Option<WindowListenerHandle>| {
            if let Some(handle) = h.take() {
                handle.remove();
            }
        });
        // Dropping the stream aborts its request and closes its socket.
        let _ = stream.try_update_value(|s| *s = None);
        // The next opening decides again whether it is a step in the history.
        let _ = playback.from_grid.try_set(false);
    });
    let swipe_from = RwSignal::new(None::<(f64, f64)>);
    let on_down = move |ev: leptos::ev::PointerEvent| {
        if ev.pointer_type() != "mouse" {
            swipe_from.set(Some((f64::from(ev.client_x()), f64::from(ev.client_y()))));
        }
    };
    let on_up = {
        let close = close.clone();
        move |ev: leptos::ev::PointerEvent| {
            if let Some((x, y)) = swipe_from.get_untracked() {
                swipe_from.set(None);
                if is_swipe_down(f64::from(ev.client_x()) - x, f64::from(ev.client_y()) - y) {
                    close();
                }
            }
        }
    };
    view! {
        <div
            class="live-full"
            id=hooks::FULL
            role="dialog"
            aria-modal="true"
            aria-label=move || {
                name.get()
                    .map(|n| format!("{n}, {}", if at.with(Option::is_some) { "recording" } else { "live" }))
            }
            data-camera-id=id.clone()
            data-view=move || if at.with(Option::is_some) { "recorded" } else { "live" }
            data-stream-state=move || status.get().attribute()
            data-transport=move || transport.get()
            on:pointerdown=on_down
            on:pointerup=on_up
            on:pointercancel=move |_| swipe_from.set(None)
        >
            // The box that holds the picture is `data-wl-live` (ADR 0011 section 5 item 7, #637); the controls, the name
            // and the close button stay outside it, and its size is its flex share of the window. The mark is there only while
            // the view plays **live**: a recorded clip (`?t=`) is the playback page, whose picture is paused, seeked and shot
            // (ADR 0011 section 5 item 7: "masking is not used on the playback page"). The box is the same size either way.
            <div class="live-full-media" data-wl-live=move || at.with(Option::is_none).then_some("")>
                <video
                    class="live-full-video"
                    id=hooks::FULL_VIDEO
                    node_ref=video_ref
                    muted
                    playsinline
                    aria-hidden="true"
                ></video>
            </div>
            {playback_bar(
                id.clone(),
                video_ref,
                at,
                playback.visible,
                playback.session,
                playback.csrf(),
                events,
            )}
            <p class="live-full-name">{move || name.get()}</p>
            <button
                class="live-full-close"
                id=hooks::FULL_CLOSE
                type="button"
                node_ref=close_ref
                aria-label="Back to the grid"
                on:click=move |_| close()
            >
                "\u{d7}"
            </button>
        </div>
    }
}
