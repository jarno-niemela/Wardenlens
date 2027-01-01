//! The Recent page (wasm only, task #325): event cards, newest first, with filters for camera, kind and time, infinite scroll
//! by cursor, live insertion from the event socket, and a click that plays the event's clip.
//!
//! Everything that is a decision lives in the pure `recent` and `event_stream` modules and is tested natively; this file
//! fetches, listens and draws what they return. Every event field is drawn as a text node, never as markup.
//!
//! **One query per load.** A filter change (and the first render) builds a `recent::Query` once, with the bounds as of that
//! moment, and every later page repeats it with the cursor: the server binds a cursor to the parameters of its page. A
//! response for an older load (a filter changed meanwhile) is dropped by the load's number.
//!
//! **Paging.** The sentinel under the list is watched by an `IntersectionObserver`; while it is in view and another page
//! is allowed, the next page is read. "Load more" does the same by hand and is the retry after a failed page. At most
//! `recent::MAX_PAGES` pages are loaded.
//!
//! **The socket.** The event socket (`ops::EVENTS_WS`) is opened with the page and reopened after a drop with a growing delay. Its frames
//! go to `event_stream::Session`; what comes back is applied to the list. A resync or a reconnect lists again from an hour
//! before the newest card and merges by event id. The first page and the socket race: whichever arrives first, the merge by
//! id leaves one card per event. Two races are closed by `recent::Feed`: a live close that arrives before the page that lists
//! the event is remembered and applied when the page is taken; and an event that closed after the first page was read and
//! before the socket's snapshot was taken (the first page lists it open, the snapshot omits it) is found when the first page
//! arrives (`Feed::open_unconfirmed`, the same check as for a snapshot over a list) and a requery brings its end.
//!
//! **False alarms** (#823). "Show filtered" is a part of the filter: it starts a load, and like the other filters it is off again
//! on the next visit. An event that arrives while it is being judged is held back by the feed; this file only starts the timer
//! that ends the wait. A requery after a reconnect or a resync is repeated once some seconds later (`recent::Requeries`).
//!
//! Reactive reads after an `.await` are in helper functions with `try_*` forms (the page may be gone by then; the source
//! scan enforces it).

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::NavigateOptions;
use leptos_router::hooks::use_navigate;

use crate::api::client::ApiError;
use crate::api::ops::{LIST_CAMERAS, LIST_EVENTS, SET_EVENT_VERDICT};
use crate::api::types::{
    CameraDto, CameraList, EventDto, EventList, UserVerdict, VerdictRequest, VerdictResponse,
};
use crate::event_link::EventLink;
use crate::event_stream::LinkState;
use crate::event_stream::Step;
use crate::recent::{
    AfterRequery, Feed, Filter, KINDS, MAX_PAGES, Notice, PENDING_WAIT_MS, PageFailure, Pass,
    Query, REPEAT_REQUERY_MS, Range, Requeries, RequeryEnd, Rereads, Show, card_href,
    duration_text, kind_label, recent_data_ready, requery_end, start_text, unsettled,
};
use crate::review::{self, Correction, cause_text, is_offered, mask_link};
use crate::session::{
    SessionState, authed_client, end_session_from, recheck_session, session_token,
};
use crate::tiles::Load;
use crate::verdict::{Verdict, mark_text};
use crate::web::{
    ViewObserver, after_frames, focus_in_place, has_focus, near_viewport, now_ms, sleep_ms,
};

/// The Recent page's part of the readiness signal (`crate::ready`): the shell provides it and the page says whether its first
/// data load has rendered (the first page answered, the camera list answered).
#[derive(Clone, Copy)]
pub(crate) struct RecentReady(pub(crate) RwSignal<bool>);

/// How far the next page has come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum More {
    Idle,
    Loading,
    Failed,
}

/// Everything the loads and the socket read and write. All signals, so the struct is `Copy`.
#[derive(Clone, Copy)]
struct Ctx {
    /// The session: a `401` from any call ends it (`SessionState::after_unauthenticated_from`).
    session: RwSignal<SessionState>,
    filter: RwSignal<Filter>,
    /// The query of the current load; `None` when none could be built.
    query: RwSignal<Option<Query>>,
    feed: RwSignal<Feed>,
    load: RwSignal<Load>,
    more: RwSignal<More>,
    /// The number of the newest load; an answer to an older one is dropped.
    generation: RwSignal<u64>,
    /// Whether the list may be read again by itself when the server refuses a cursor.
    rereads: RwSignal<Rereads>,
    /// The state of the event socket: whether it has delivered its snapshot, is waiting to reconnect (busy or not), or ended the session.
    live: RwSignal<LinkState>,
}

async fn fetch_page(
    session: RwSignal<SessionState>,
    query: Query,
    cursor: Option<String>,
) -> Result<EventList, ApiError> {
    let owned = query.pairs(cursor.as_deref());
    let borrowed: Vec<(&str, &str)> = owned.iter().map(|(k, v)| (*k, v.as_str())).collect();
    authed_client(session)
        .get::<EventList>(&LIST_EVENTS, &[], &borrowed)
        .await
}

/// Ends the session on the event socket's definite revoke. A `401` from an HTTP call ends it inside the client
/// (`authed_client`).
/// It ends only the session the revoked connection was opened under (`captured`, [`session_token`] when it connected).
fn end_session_on_revoke(ctx: Ctx, captured: Option<&str>) {
    end_session_from(ctx.session, captured);
}

/// Starts a load: the list is emptied, a query is built for the filter as it is now, and the first page is requested.
fn load_first(ctx: Ctx, link: &Rc<Link>) {
    let Some(id) = ctx.generation.try_update(|g| {
        *g = g.wrapping_add(1);
        *g
    }) else {
        return;
    };
    let filter = ctx.filter.get_untracked();
    ctx.feed.update(|feed| feed.restart(filter.show()));
    ctx.more.set(More::Idle);
    let Some(query) = Query::new(&filter, now_ms()) else {
        ctx.query.set(None);
        ctx.load.set(Load::Failed);
        return;
    };
    ctx.feed.update(|feed| feed.asks(&query));
    ctx.query.set(Some(query.clone()));
    ctx.load.set(Load::Loading);
    let link = Rc::clone(link);
    spawn_local(async move {
        let result = fetch_page(ctx.session, query, None).await;
        finish_first(&link, ctx, id, result);
    });
}

fn finish_first(link: &Rc<Link>, ctx: Ctx, id: u64, result: Result<EventList, ApiError>) {
    if ctx.generation.try_get_untracked() != Some(id) {
        return;
    }
    match result {
        Ok(list) => {
            let unconfirmed = ctx
                .feed
                .try_update(|feed| {
                    feed.first_page(list);
                    // Both, so the deferred requery is taken even when a card is unconfirmed.
                    let deferred = feed.take_deferred_requery();
                    feed.open_unconfirmed() || deferred
                })
                .unwrap_or(false);
            let _ = ctx.load.try_set(Load::Ready);
            if unconfirmed && link.alive.get() {
                run_requery(link, ctx);
            }
            look_again_later(link, ctx);
        }
        Err(_) => {
            let _ = ctx.load.try_set(Load::Failed);
        }
    }
}

/// The page's link, while the page is alive.
type HeldLink = StoredValue<Option<Rc<Link>>, LocalStorage>;

/// Reads the list again from its start, while the page (and so its link) is alive.
fn read_again(ctx: Ctx, held: HeldLink) {
    if let Some(Some(link)) = held.try_with_value(Clone::clone) {
        load_first(ctx, &link);
    }
}

/// Reads the next page with the query of the load that is on screen. Does nothing while a page is on its way or when no
/// page is allowed (the end, or a cap).
fn load_more(ctx: Ctx, held: HeldLink) {
    if ctx.more.get_untracked() == More::Loading || ctx.load.get_untracked() != Load::Ready {
        return;
    }
    let Some(cursor) = ctx.feed.with_untracked(|f| {
        f.can_load_more()
            .then(|| f.next().map(str::to_owned))
            .flatten()
    }) else {
        return;
    };
    let Some(query) = ctx.query.get_untracked() else {
        return;
    };
    let id = ctx.generation.get_untracked();
    ctx.more.set(More::Loading);
    spawn_local(async move {
        let result = fetch_page(ctx.session, query, Some(cursor.clone())).await;
        finish_more(ctx, held, id, &cursor, result);
    });
}

/// Takes the page asked for with `cursor`. Dropped if the load changed meanwhile, or if the list has moved past that cursor
/// already (two requests for the same page would otherwise count it twice).
fn finish_more(
    ctx: Ctx,
    held: HeldLink,
    id: u64,
    cursor: &str,
    result: Result<EventList, ApiError>,
) {
    if ctx.generation.try_get_untracked() != Some(id) {
        return;
    }
    if ctx.feed.try_with_untracked(|f| f.is_next_cursor(cursor)) != Some(true) {
        let _ = ctx.more.try_set(More::Idle);
        return;
    }
    match result {
        Ok(list) => {
            let _ = ctx.feed.try_update(|feed| feed.append(list));
            if let Some(Some(link)) = held.try_with_value(Clone::clone) {
                look_again_later(&link, ctx);
            }
            let _ = ctx.more.try_set(More::Idle);
        }
        Err(error) => match ctx.rereads.try_update(|r| r.page_failed(&error)) {
            Some(PageFailure::ReadAgain) => read_again(ctx, held),
            Some(PageFailure::Say) | None => {
                let _ = ctx.more.try_set(More::Failed);
            }
        },
    }
}

// ---- the event socket ----------------------------------------------------------------------------------------------

/// What the socket's callbacks and the requery share. Held by the page (and dropped with it), by the socket's step handler and by
/// the requery task. The socket itself is the page's `EventLink` (`crate::event_link`).
struct Link {
    /// Cleared when the page goes: callbacks and timers that outlive it end themselves.
    alive: Cell<bool>,
    requeries: RefCell<Requeries>,
}

/// What the page does with a step of the event socket's session (never `Nothing`).
fn on_step(link: &Rc<Link>, ctx: Ctx, step: Step) {
    if !link.alive.get() {
        return;
    }
    let query = ctx.query.try_get_untracked().flatten();
    match step {
        Step::Nothing => {}
        Step::Event(event) => {
            if let Some(query) = query {
                let waits = ctx.feed.try_update(|feed| feed.take_live(&query, event));
                if let Some(id) = waits.flatten() {
                    reveal_later(link, ctx, id);
                }
                look_again_later(link, ctx);
            }
        }
        Step::Snapshot { open, requery } => {
            if requery {
                link.requeries.borrow_mut().missed();
            }
            let Some(query) = query else {
                return;
            };
            // The feed alone decides: before the first page it says no (the requery runs from `finish_first`, after the page, so
            // it cannot race it), after it, yes for a reconnect, a late first snapshot or an omitted open card.
            let now = ctx
                .feed
                .try_update(|feed| feed.apply_snapshot(&query, open, requery))
                .unwrap_or(false);
            if now {
                run_requery(link, ctx);
            }
        }
    }
}

/// Ends the wait of a live event for its verdict: it is shown as it is then.
fn reveal_later(link: &Rc<Link>, ctx: Ctx, id: u64) {
    let link = Rc::clone(link);
    spawn_local(async move {
        sleep_ms(PENDING_WAIT_MS).await;
        end_wait(&link, ctx, id);
    });
}

fn end_wait(link: &Link, ctx: Ctx, id: u64) {
    if !link.alive.get() {
        return;
    }
    if let Some(query) = ctx.query.try_get_untracked().flatten() {
        let _ = ctx.feed.try_update(|feed| feed.reveal(&query, id));
    }
}

/// Lists again from the base the feed gives (an hour before it after a reconnect, `REQUERY_SLACK_MS` before it otherwise) and merges what comes by event id. One at a time: a request made while
/// one runs is run once more after it.
fn run_requery(link: &Rc<Link>, ctx: Ctx) {
    run_pass(link, ctx, Pass::First);
}

fn run_pass(link: &Rc<Link>, ctx: Ctx, pass: Pass) {
    if !link.requeries.borrow_mut().start(pass) {
        return;
    }
    let now = now_ms();
    let base = ctx.query.try_get_untracked().flatten();
    // The base a snapshot saved before it merged (none: the list was empty, so the filter's start, which for "any time" is
    // no `from` at all), else the older of the unconfirmed open cards and the newest card: after a long gap the merged
    // snapshot's open events are newer than everything missed, so counting from them would skip the closes and events of
    // the gap. An old card stuck open can pull that base far back and so widen the requery, but the cost stays bounded: the
    // loop below lists at most `MAX_PAGES` pages, the kind cap of 7 days still applies (`Query::requery_for`), and requeries
    // are serialized: one runs at a time and at most one more waits. Neither the reconnect backoff nor anything else limits
    // their rate: one connection can send many `resync` and snapshot pairs without closing.
    let (saved_base, lookback, deletable) = ctx
        .feed
        .try_update(|feed| {
            let lookback = feed.requery_lookback();
            (feed.take_requery_base(), lookback, feed.deletable_in(pass))
        })
        .unwrap_or((None, true, BTreeSet::new()));
    let id = ctx.generation.try_get_untracked();
    let query = base.and_then(|base| base.requery_for(saved_base, lookback, now));
    let (Some(query), Some(id)) = (query, id) else {
        // No request can be written: never skip silently, the list is cut.
        let _ = ctx.feed.try_update(Feed::mark_cut);
        end_requery(link, ctx, false);
        return;
    };
    let link = Rc::clone(link);
    spawn_local(async move {
        let mut cursor: Option<String> = None;
        let mut errored = false;
        let mut found = Found::default();
        for _ in 0..MAX_PAGES {
            let (next, failed) = merge_requery(
                ctx,
                id,
                fetch_page(ctx.session, query.clone(), cursor.take()).await,
                &mut found,
            );
            errored |= failed;
            match next {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        let same = ctx.generation.try_get_untracked() == Some(id);
        let end = requery_end(cursor.is_some(), errored, same);
        if same && end != RequeryEnd::MarkCutAndRestoreBase {
            let _ = ctx
                .feed
                .try_update(|feed| feed.keep_repeat_base(saved_base, lookback));
        }
        match end {
            RequeryEnd::Nothing => {
                // Complete (the filter did not change): it counted from any base a failed requery left, so it lifts that cut.
                if same {
                    let _ = ctx.feed.try_update(|feed| {
                        feed.requery_complete();
                        feed.drop_deleted(&query, &deletable, &found.ids);
                    });
                }
            }
            // The repeat looks only for what the list may have wrong. It is no news that there is more than it can read, and a cut
            // would end the paging.
            RequeryEnd::MarkCut if pass == Pass::Repeat => {
                let _ = ctx.feed.try_update(Feed::stop_looking);
            }
            RequeryEnd::MarkCut => {
                let _ = ctx.feed.try_update(Feed::mark_cut);
            }
            RequeryEnd::MarkCutAndRestoreBase => {
                let _ = ctx.feed.try_update(|feed| {
                    feed.mark_requery_failed(saved_base);
                });
            }
        }
        end_requery(&link, ctx, found.unsettled);
    });
}

/// What the pages of a requery held.
#[derive(Default)]
struct Found {
    /// The ids of the events, at most `MAX_PAGES` pages of them.
    ids: BTreeSet<u64>,
    /// See `recent::unsettled`.
    unsettled: bool,
}

/// Merges one page of the requery. The cursor of the next page, or `None` when the requery is over (the last page, a
/// failure, or a filter that changed meanwhile), and whether the page failed.
fn merge_requery(
    ctx: Ctx,
    id: u64,
    result: Result<EventList, ApiError>,
    found: &mut Found,
) -> (Option<String>, bool) {
    if ctx.generation.try_get_untracked() != Some(id) {
        return (None, false);
    }
    match result {
        Ok(list) => {
            let next = list.next_cursor;
            found.ids.extend(list.events.iter().map(|e| e.id));
            found.unsettled |= unsettled(&list.events);
            let _ = ctx.feed.try_update(|feed| {
                feed.merge(list.events);
            });
            (next, false)
        }
        Err(_) => (None, true),
    }
}

fn end_requery(link: &Rc<Link>, ctx: Ctx, unsettled: bool) {
    let unlisted = ctx.feed.try_with_untracked(Feed::has_unlisted) == Some(true);
    let after = link.requeries.borrow_mut().ended(unsettled || unlisted);
    if !link.alive.get() {
        return;
    }
    match after {
        AfterRequery::Nothing => {}
        AfterRequery::RunAgain => run_requery(link, ctx),
        AfterRequery::RepeatLater(number) => repeat_later(link, ctx, number),
    }
}

fn repeat_later(link: &Rc<Link>, ctx: Ctx, number: u64) {
    let link = Rc::clone(link);
    spawn_local(async move {
        sleep_ms(REPEAT_REQUERY_MS).await;
        repeat_requery(&link, ctx, number);
    });
}

/// Plans the requery that looks for the events a page left out, if the feed says it is due.
fn look_again_later(link: &Rc<Link>, ctx: Ctx) {
    if !link.alive.get() || ctx.feed.try_update(Feed::take_look_again) != Some(true) {
        return;
    }
    let planned = link.requeries.borrow_mut().plan_repeat();
    if let Some(number) = planned {
        repeat_later(link, ctx, number);
    }
}

/// Repeats the requery, unless a later one has planned its own repeat or a load has just begun.
fn repeat_requery(link: &Rc<Link>, ctx: Ctx, number: u64) {
    let due = link.alive.get() && link.requeries.borrow().is_newest(number);
    if due && ctx.feed.try_update(Feed::begin_repeat) == Some(true) {
        run_pass(link, ctx, Pass::Repeat);
    }
}

// ---- the page ------------------------------------------------------------------------------------------------------

fn fetch_cameras(
    session: RwSignal<SessionState>,
    cameras: RwSignal<Vec<CameraDto>>,
    answered: RwSignal<bool>,
) {
    spawn_local(async move {
        let result = authed_client(session)
            .get::<CameraList>(&LIST_CAMERAS, &[], &[])
            .await;
        // A `401` ended the session inside the client (#640).
        // Without the list the cards show camera ids and the camera menu offers only "All cameras".
        if let Ok(list) = result {
            let _ = cameras.try_set(list.cameras);
        }
        let _ = answered.try_set(true);
    });
}

/// The Recent page, for the router.
pub(crate) fn recent_page(session: RwSignal<SessionState>) -> impl IntoView {
    view! { <RecentPage session /> }
}

#[component]
fn RecentPage(session: RwSignal<SessionState>) -> impl IntoView {
    let ctx = Ctx {
        session,
        filter: RwSignal::new(Filter::default()),
        query: RwSignal::new(None),
        feed: RwSignal::new(Feed::default()),
        load: RwSignal::new(Load::Loading),
        more: RwSignal::new(More::Idle),
        generation: RwSignal::new(0),
        rereads: RwSignal::new(Rereads::default()),
        live: RwSignal::new(LinkState::Connecting),
    };
    let cameras = RwSignal::new(Vec::<CameraDto>::new());
    let cameras_answered = RwSignal::new(false);
    fetch_cameras(session, cameras, cameras_answered);

    // The socket lives as long as the page.
    let link = Rc::new(Link {
        alive: Cell::new(true),
        requeries: RefCell::new(Requeries::default()),
    });
    let events = EventLink::new(
        move || session_token(session),
        {
            let link = Rc::clone(&link);
            move |step| on_step(&link, ctx, step)
        },
        move |state| {
            let _ = ctx.live.try_set(state);
        },
        // A definite revoke (`4401`): end the session the revoked connection was opened under; the route guard sends the
        // user to the login page.
        move |opened_under| end_session_on_revoke(ctx, opened_under),
        move || Box::pin(recheck_session(session)),
    );
    // The first render and every change of the filter start a load.
    let loader = Rc::clone(&link);
    Effect::new(move |_| {
        ctx.filter.track();
        ctx.rereads.update(Rereads::user_acted);
        load_first(ctx, &loader);
    });

    events.open();
    let held = StoredValue::new_local(Some(link));
    let socket = StoredValue::new_local(Some(events));

    // Infinite scroll: the sentinel under the list.
    let sentinel = NodeRef::<leptos::html::Div>::new();
    let in_view = RwSignal::new(false);
    let observer = StoredValue::new_local(None::<ViewObserver>);
    Effect::new(move |_| {
        if let Some(element) = sentinel.get() {
            let element: &web_sys::Element = element.as_ref();
            observer.set_value(ViewObserver::new(element, move |inside| {
                let _ = in_view.try_set(inside);
            }));
        }
    });
    on_cleanup(move || {
        // Dropping the observer disconnects it; dropping the socket closes it.
        let _ = observer.try_update_value(|o| *o = None);
        let _ = held.try_update_value(|slot| {
            if let Some(link) = slot.take() {
                link.alive.set(false);
            }
        });
        let _ = socket.try_update_value(|slot| {
            if let Some(events) = slot.take() {
                events.stop();
            }
        });
    });
    Effect::new(move |_| {
        let visible = in_view.get();
        let allowed = ctx.feed.with(Feed::can_load_more);
        let idle = ctx.more.get() == More::Idle;
        let loaded = ctx.load.get() == Load::Ready;
        if visible && allowed && idle && loaded {
            // The observer reports after the fact: the sentinel it last saw in view (above an empty list) may have been pushed
            // far down by the cards that have just been drawn. Two frames later the layout is final, and the sentinel's own
            // position, read then, decides.
            after_frames(2, move || {
                let near = sentinel
                    .try_get_untracked()
                    .flatten()
                    .is_some_and(|el| near_viewport(el.as_ref()));
                if near {
                    load_more(ctx, held);
                }
            });
        }
    });

    if let Some(RecentReady(flag)) = use_context::<RecentReady>() {
        Effect::new(move |_| {
            flag.set(recent_data_ready(ctx.load.get(), cameras_answered.get()));
        });
        on_cleanup(move || {
            // The shell may be gone first.
            let _ = flag.try_set(false);
        });
    }

    let notice = Memo::new(move |_| {
        let (load, page_failed) = (ctx.load.get(), ctx.more.get() == More::Failed);
        ctx.feed.with(|f| Notice::over(load, f, page_failed))
    });
    let can_more = Memo::new(move |_| ctx.feed.with(Feed::can_load_more));
    let cut = Memo::new(move |_| ctx.feed.with(Feed::is_cut));
    let filter_with = move |change: fn(&Filter, &str) -> Filter, value: String| {
        let before = ctx.filter.get_untracked();
        let after = change(&before, &value);
        if after != before {
            ctx.filter.set(after);
        }
    };
    let on_camera = move |ev: leptos::ev::Event| {
        filter_with(|f, v| f.with_camera(Some(v)), event_target_value(&ev));
    };
    let on_kind = move |ev: leptos::ev::Event| {
        filter_with(
            |f, v| f.with_kind((!v.is_empty()).then_some(v)),
            event_target_value(&ev),
        );
    };
    let on_range = move |ev: leptos::ev::Event| {
        filter_with(
            |f, v| Range::from_value(v).map_or_else(|| f.clone(), |r| f.with_range(r)),
            event_target_value(&ev),
        );
    };

    let on_filtered = move |ev: leptos::ev::Event| {
        let show = if event_target_checked(&ev) {
            Show::All
        } else {
            Show::Shown
        };
        ctx.filter.update(|f| *f = f.with_show(show));
    };

    view! {
        <section
            class="recent"
            id="recent-page"
            data-live=move || match ctx.live.get() {
                LinkState::Live => "synced",
                LinkState::Connecting => "connecting",
                LinkState::Busy => "busy",
                LinkState::SignedOut => "signed-out",
            }
            data-load=move || match ctx.load.get() {
                Load::Loading => "loading",
                Load::Ready => "ready",
                Load::Failed => "failed",
            }
            data-count=move || ctx.feed.with(|f| f.cards().len())
            data-load-id=move || ctx.generation.get()
            data-pages=move || ctx.feed.with(Feed::pages)
        >
            <h1>"Recent"</h1>
            {move || {
                (ctx.live.get() == LinkState::Busy)
                    .then(|| {
                        view! {
                            <p class="notice" id="recent-busy" role="status">
                                "Server busy, retrying: live updates will resume."
                            </p>
                        }
                    })
            }}
            <form class="recent-filters" id="recent-filters" on:submit=|ev| ev.prevent_default()>
                <label class="recent-field">
                    <span>"Camera"</span>
                    <select id="recent-camera" on:change=on_camera>
                        <option value="" prop:selected=move || ctx.filter.with(|f| f.camera().is_none())>
                            "All cameras"
                        </option>
                        <For
                            each=move || cameras.get()
                            key=|camera| camera.id.clone()
                            children=move |camera| {
                                let id = camera.id.clone();
                                view! {
                                    <option
                                        value=camera.id.clone()
                                        prop:selected=move || {
                                            ctx.filter.with(|f| f.camera() == Some(id.as_str()))
                                        }
                                    >
                                        {camera.display_name.clone()}
                                    </option>
                                }
                            }
                        />
                    </select>
                </label>
                <label class="recent-field">
                    <span>"Kind"</span>
                    <select id="recent-kind" on:change=on_kind>
                        <option value="" prop:selected=move || ctx.filter.with(|f| f.kind().is_none())>
                            "All kinds"
                        </option>
                        {KINDS
                            .into_iter()
                            .map(|(wire, label)| {
                                view! {
                                    <option
                                        value=wire
                                        prop:selected=move || ctx.filter.with(|f| f.kind() == Some(wire))
                                    >
                                        {label}
                                    </option>
                                }
                            })
                            .collect_view()}
                    </select>
                </label>
                <label class="recent-field">
                    <span>"Time"</span>
                    <select id="recent-range" on:change=on_range>
                        {Range::ALL
                            .into_iter()
                            .map(|range| {
                                view! {
                                    <option
                                        value=range.value()
                                        prop:selected=move || ctx.filter.with(|f| f.range() == range)
                                        // The server needs both bounds with a kind: "any time" is not offered then.
                                        prop:disabled=move || {
                                            range == Range::Any && ctx.filter.with(|f| f.kind().is_some())
                                        }
                                    >
                                        {range.label()}
                                    </option>
                                }
                            })
                            .collect_view()}
                    </select>
                </label>
                <label class="recent-switch">
                    <input
                        id="recent-show-filtered"
                        type="checkbox"
                        role="switch"
                        prop:checked=move || ctx.filter.with(|f| f.show() == Show::All)
                        on:change=on_filtered
                    />
                    <span>"Show filtered"</span>
                </label>
            </form>
            <p
                class="status recent-notice"
                id="recent-notice"
                role="status"
                hidden=move || notice.get() == Notice::None
                data-notice=move || notice.get().attribute()
            >
                {move || notice.get().text()}
            </p>
            {move || {
                (notice.get() == Notice::Failed)
                    .then(|| {
                        view! {
                            <button id="recent-retry" type="button" on:click=move |_| {
                                ctx.rereads.update(Rereads::user_acted);
                                read_again(ctx, held);
                            }>
                                "Try again"
                            </button>
                        }
                    })
            }}
            <ul class="recent-list" id="recent-list" aria-label="Events, newest first">
                <For
                    each=move || ctx.feed.with(|f| f.cards().to_vec())
                    // The event, not its state: a card that changes keeps its element, and so the keyboard focus.
                    key=|event| (event.id, event.started_at, event.camera.clone())
                    children=move |event| view! { <Card event ctx cameras /> }
                />
            </ul>
            <div class="recent-sentinel" id="recent-sentinel" node_ref=sentinel></div>
            <div class="recent-tail">
                <button
                    id="recent-more"
                    type="button"
                    hidden=move || !can_more.get()
                    on:click=move |_| {
                        ctx.rereads.update(Rereads::user_acted);
                        // The retry after a failed page; a click while a page is on its way does nothing.
                        if ctx.more.get_untracked() == More::Failed {
                            ctx.more.set(More::Idle);
                        }
                        load_more(ctx, held);
                    }
                >
                    "Load more"
                </button>
                <p
                    class="recent-error"
                    id="recent-more-error"
                    role="alert"
                    hidden=move || ctx.more.get() != More::Failed
                >
                    "Could not load more events."
                </p>
                <p class="recent-cut" id="recent-cut" role="status" hidden=move || !cut.get()>
                    "Showing the newest events only. Narrow the filters to see older ones."
                </p>
            </div>
        </section>
    }
}

/// The name shown for a camera id: its display name once the camera list has said it, else the id itself.
fn camera_name(cameras: &[CameraDto], id: &str) -> String {
    cameras
        .iter()
        .find(|c| c.id == id)
        .map_or_else(|| id.to_owned(), |c| c.display_name.clone())
}

/// The element id of the text of the card of event `id`.
fn text_id(id: u64) -> String {
    format!("event-text-{id}")
}

/// One event: a link to its clip when its camera and time allow one, otherwise the same card without a link.
#[component]
fn Card(event: EventDto, ctx: Ctx, cameras: RwSignal<Vec<CameraDto>>) -> impl IntoView {
    let navigate = use_navigate();
    let feed = ctx.feed;
    let link = NodeRef::<leptos::html::A>::new();
    let href = card_href(&event);
    let id = event.id;
    let started = event.started_at;
    let camera_id = event.camera.clone();
    let (kind, kind_text) = (event.kind.clone(), kind_label(&event.kind));
    // The event as it is now; as it was last while the card is being taken away.
    let now = Memo::new(move |last: Option<&EventDto>| {
        feed.with(|f| f.cards().iter().find(|c| c.id == id).cloned())
            .or_else(|| last.cloned())
            .unwrap_or_else(|| event.clone())
    });
    let name = {
        let camera_id = camera_id.clone();
        move || cameras.with(|c| camera_name(c, &camera_id))
    };
    let body = {
        let start = start_text(started);
        let duration = move || now.with(duration_text);
        let mark = move || {
            let (text, filtered) = now.with(|e| (mark_text(e), Verdict::of(e).is_filtered()));
            text.map(|text| {
                view! { <span class="event-mark" class:filtered=filtered>{text}</span> }
            })
        };
        view! {
            <span class="event-thumb" aria-hidden="true" data-kind=kind></span>
            <span class="event-text" id=text_id(id)>
                <span class="event-camera">{name}</span>
                <span class="event-kind">{kind_text}</span>
                <span class="event-start">{start}</span>
                <span class="event-duration">{duration}</span>
                {mark}
            </span>
        }
    };
    let inner = match href {
        Some(href) => {
            let target = href.clone();
            let on_click = move |ev: leptos::ev::MouseEvent| {
                // A modified click or another button is the browser's own (a new tab).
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
                navigate(
                    &target,
                    NavigateOptions {
                        scroll: false,
                        ..NavigateOptions::default()
                    },
                );
            };
            view! {
                <a class="event-link" href=href data-hook="event-link" node_ref=link on:click=on_click>
                    {body}
                </a>
            }
            .into_any()
        }
        None => view! { <div class="event-link">{body}</div> }.into_any(),
    };
    view! {
        <li
            class="event-card"
            data-event-id=id
            data-camera=camera_id
            data-state=move || if now.with(|e| e.ended_at.is_none()) { "open" } else { "closed" }
            data-started-at=started
        >
            {inner}
            <Review now ctx link />
        </li>
    }
}

/// What an admin can do about a false alarm, under its card: say that it is none, and see what the camera has learned.
#[component]
fn Review(now: Memo<EventDto>, ctx: Ctx, link: NodeRef<leptos::html::A>) -> impl IntoView {
    let correction = RwSignal::new(Correction::default());
    let offered = Memo::new(move |_| {
        ctx.session.with(|s| match s {
            SessionState::Active(user) => now.with(|e| is_offered(&user.role, e)),
            _ => false,
        })
    });
    // Stays when the event is no false alarm any more: the user has to know it then above all.
    let cause = Memo::new(move |was: Option<&Option<_>>| {
        now.with(cause_text).or_else(|| was.copied().flatten())
    });
    let button_ref = NodeRef::<leptos::html::Button>::new();
    let had_focus = StoredValue::new(false);
    // The button goes when the event is no false alarm any more, maybe before the answer: the socket can be faster. If it had the
    // focus, the keyboard goes on from the card then, not from the top of the page.
    Effect::new(move |_| {
        if !offered.get()
            && had_focus.get_value()
            && let Some(link) = link.get_untracked()
        {
            focus_in_place(&link);
        }
    });
    let on_click = move |_| {
        if correction.get_untracked() != Correction::Saving {
            correction.set(Correction::Saving);
            spawn_local(correct(ctx, now.with_untracked(|e| e.id), correction));
        }
    };
    let button = move || {
        let is_offered = offered.get();
        // The last moment before the button goes.
        let has = !is_offered && button_ref.get_untracked().is_some_and(|b| has_focus(&b));
        had_focus.set_value(has);
        is_offered.then(|| {
            let (id, camera) = now.with_untracked(|e| (e.id, e.camera.clone()));
            // An event with a cause has its link there.
            let usual = cause
                .with_untracked(Option::is_none)
                .then(|| mask_link(&camera));
            view! {
                <button
                    type="button"
                    node_ref=button_ref
                    data-hook="event-real"
                    // The button of which card: a screen reader reads the text of the card with it.
                    aria-describedby=text_id(id)
                    aria-disabled=move || (correction.get() == Correction::Saving).to_string()
                    on:click=on_click
                >
                    {review::LABEL}
                </button>
                {usual
                    .flatten()
                    .map(|href| {
                        view! {
                            <a class="event-mask" href=href aria-describedby=text_id(id)>
                                "What is usual motion here"
                            </a>
                        }
                    })}
            }
        })
    };
    let shown = Memo::new(move |_| {
        let is_real = now.with(|e| e.verdict.as_deref() == Some("real"));
        correction.get().shown(is_real)
    });
    // A card that was never offered the button has nothing of this. Once it was, the block stays: a screen reader says a text only
    // if its live region was there before.
    let was_offered = Memo::new(move |was: Option<&bool>| offered.get() || was == Some(&true));
    let is_used = move || offered.get() || shown.get() != Correction::Idle;
    move || {
        was_offered.get().then(|| {
            view! {
                <div
                    class="event-review"
                    data-correction=move || shown.get().name()
                    hidden=move || !is_used()
                >
                    {button}
                    <p
                        class="event-review-text"
                        class:recent-error=move || matches!(shown.get(), Correction::Failed(_))
                        role="status"
                    >
                        {move || shown.get().text()}
                    </p>
                    {move || {
                        cause
                            .get()
                            .map(|(text, link)| {
                                let (id, camera) = now
                                    .with_untracked(|e| (e.id, e.camera.clone()));
                                view! {
                                    <p class="event-review-cause" data-hook="event-cause">
                                        {text} " "
                                        {mask_link(&camera)
                                            .map(|href| {
                                                view! {
                                                    <a class="event-mask" href=href aria-describedby=text_id(id)>
                                                        {link}
                                                    </a>
                                                }
                                            })}
                                    </p>
                                }
                            })
                    }}
                </div>
            }
        })
    }
}

/// Tells the server that event `id` is no false alarm. The card changes when it is stored; when that fails it stays as it is.
async fn correct(ctx: Ctx, id: u64, correction: RwSignal<Correction>) {
    let body = VerdictRequest {
        verdict: UserVerdict::Real,
    };
    let result = authed_client(ctx.session)
        .call::<VerdictResponse, _>(
            &SET_EVENT_VERDICT,
            &[("id", &id.to_string())],
            &[],
            Some(&body),
        )
        .await;
    let _ = correction.try_set(Correction::after(&result));
    if let Ok(VerdictResponse { event }) = result {
        let _ = ctx.feed.try_update(|feed| feed.corrected(event));
    }
}
