//! The page with the false-alarm filter of one camera, `/cameras/<id>/filter` (wasm only, task #912): what the filter does now,
//! its switch for an admin, how far the learning is, and how many events it has hidden.
//!
//! Everything that is a decision lives in the pure [`crate::event_filter`] and is tested natively; this file fetches and draws.
//! The page reads the filter again by itself while something is under way ([`Page::next`]), when it is seen again, and now and
//! then under a live picture ([`Page::is_due`]). Of the camera it keeps the name and whether there is a sub stream: its address
//! is not stored. The picture is in [`crate::mask_overlay`].

use std::cell::Cell;
use std::rc::Rc;

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::components::A;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::api::client::{ApiError, CallFailure, TransportError};
use crate::api::ops::{GET_CAMERA, GET_MOTION_MASK, Op, PUT_MOTION_MASK};
use crate::api::types::{CameraDto, MotionMaskDto};
use crate::app::Leaving;
use crate::cameras_page::CamerasReady;
use crate::event_filter::{
    ANSWER_TIMEOUT_MS, CAMERA_RETRY_MS, LOOK_MS, NAME, Next, POLL_MS, Page, ReadFailure, StateText,
    also_off, count_facts, hooks, may_switch, not_watched_text, progress_lines, since_text,
    state_text,
};
use crate::leave_guard::{Kept, KeptEdit};
use crate::mask_editor::{keep_focus, leave};
use crate::mask_overlay::{self, mask_picture};
use crate::mask_picture::SubStream;
use crate::routes::{Section, filter_path};
use crate::session::{SessionState, authed_client_abortable};
use crate::settings::Fact;
use crate::tiles::{Load, flag};
use crate::web::{VisibilityWatch, now_ms, page_visible, sleep_ms};

/// The camera of the page and what is known of its filter. All signals, so the struct is `Copy`.
#[derive(Clone, Copy)]
struct Ctx {
    session: RwSignal<SessionState>,
    camera: StoredValue<String>,
    page: RwSignal<Page>,
    /// Which picture the filter watches.
    sub: RwSignal<SubStream>,
    /// Whether the live picture is there.
    has_picture: RwSignal<bool>,
}

impl Ctx {
    /// Calls `op` for the camera of the page; `done` gets the answer, or a failure after [`ANSWER_TIMEOUT_MS`], once. The page may
    /// be gone by then, so `done` uses `try_*` forms only.
    fn call<B: Serialize + 'static, R: DeserializeOwned + 'static>(
        self,
        op: &'static Op,
        body: Option<B>,
        done: impl FnOnce(Result<R, CallFailure>) + 'static,
    ) {
        let Some(camera) = self.camera.try_get_value() else {
            return;
        };
        let controller = web_sys::AbortController::new().ok();
        let signal = controller.as_ref().map(web_sys::AbortController::signal);
        let client = authed_client_abortable(self.session, signal);
        // The answer and the timer both end the call; the first one counts.
        let done = Rc::new(Cell::new(Some(done)));
        {
            let done = Rc::clone(&done);
            spawn_local(async move {
                // A `401` has ended the session when this returns (`authed_client_abortable`).
                let result = client
                    .call_detailed(op, &[("id", &camera)], &[], body.as_ref())
                    .await;
                if let Some(done) = done.take() {
                    done(result);
                }
            });
        }
        spawn_local(async move {
            sleep_ms(ANSWER_TIMEOUT_MS).await;
            if let Some(done) = done.take() {
                if let Some(controller) = &controller {
                    controller.abort();
                }
                done(Err(CallFailure {
                    error: ApiError::Transport(TransportError::Network),
                    code: None,
                    retry_after: None,
                }));
            }
        });
    }

    fn read(self) {
        let Some(Some(ticket)) = self.page.try_update(Page::read_started) else {
            return;
        };
        self.call(
            &GET_MOTION_MASK,
            None::<()>,
            move |result: Result<MotionMaskDto, _>| {
                let result = result.map_err(|failure| ReadFailure::from(&failure.error));
                let now = now_ms();
                let counts = keep_focus(|| {
                    self.page
                        .try_update(|page| page.read_ended(ticket, result, now))
                });
                if counts == Some(true) {
                    self.go_on();
                }
            },
        );
    }

    fn press(self) {
        let Some(Some(request)) = self.page.try_update(Page::press) else {
            return;
        };
        self.call(&PUT_MOTION_MASK, Some(request), move |result| {
            let now = now_ms();
            let _ = self.page.try_update(|page| page.press_ended(result, now));
            self.go_on();
        });
    }

    /// Saves the areas as they were edited.
    fn save_areas(self) {
        let Some(Some(request)) = self.page.try_update(Page::save_areas) else {
            return;
        };
        self.call(&PUT_MOTION_MASK, Some(request), move |result| {
            let now = now_ms();
            keep_focus(|| self.page.try_update(|page| page.areas_ended(result, now)));
            self.go_on();
        });
    }

    /// What the page does by itself after an answer.
    fn go_on(self) {
        match self.page.try_with_untracked(Page::next) {
            None | Some(Next::Nothing) => {}
            Some(Next::Read) => self.read(),
            Some(Next::ReadLater) => {
                // The wait of its own: one that a press or a retry has overtaken does nothing.
                let Some(Some(ticket)) = self.page.try_update_untracked(Page::read_started) else {
                    return;
                };
                spawn_local(async move {
                    sleep_ms(POLL_MS).await;
                    let is_visible = page_visible();
                    let reads = self
                        .page
                        .try_update_untracked(|page| page.wait_ended(ticket, is_visible));
                    if reads == Some(true) {
                        self.read();
                    }
                });
            }
        }
    }

    /// Reads the name of the camera into `name` and whether it has a sub stream, and nothing else of it. Without a name the page
    /// shows the id, and without the other no picture; so it asks until it knows.
    fn read_camera(self, name: RwSignal<Option<String>>, load: RwSignal<Load>) {
        self.call(
            &GET_CAMERA,
            None::<()>,
            move |result: Result<CameraDto, _>| {
                let camera = result.ok();
                let has_sub = camera.as_ref().map(|c| c.streams.sub.is_some());
                let is_read = camera.is_some();
                let _ = self.sub.try_set(SubStream::of(has_sub));
                let _ = load.try_set(if is_read { Load::Ready } else { Load::Failed });
                if let Some(camera) = camera {
                    let _ = name.try_set(Some(camera.display_name));
                    return;
                }
                spawn_local(async move {
                    loop {
                        sleep_ms(CAMERA_RETRY_MS).await;
                        // Without a mask there is no picture either: the camera may not exist.
                        match self.page.try_with_untracked(|page| page.mask().is_some()) {
                            None => return,
                            Some(has_mask) if has_mask && page_visible() => break,
                            Some(_) => {}
                        }
                    }
                    self.read_camera(name, load);
                });
            },
        );
    }

    /// Reads again now and then, so that the areas belong to the live picture over which they lie. Ends with the page.
    fn keep_up(self) {
        spawn_local(async move {
            loop {
                sleep_ms(LOOK_MS).await;
                let Some(has_picture) = self.has_picture.try_get_untracked() else {
                    return;
                };
                let (now, is_visible) = (now_ms(), page_visible());
                let is_due = |page: &Page| page.is_due(now, has_picture, is_visible);
                match self.page.try_with_untracked(is_due) {
                    None => return,
                    Some(true) => self.read(),
                    Some(false) => {}
                }
            }
        });
    }
}

/// Goes on with the changes that an earlier page of the same user and camera had to leave behind, and keeps those of this page
/// if it goes away without an answer of the user (`has_left`): the sign-in has ended, or was asked for anew.
fn keep_edit(ctx: Ctx, has_left: StoredValue<bool>) {
    let Some(KeptEdit(kept)) = use_context::<KeptEdit>() else {
        return;
    };
    let camera = ctx.camera.get_value();
    let (user, may_edit) = ctx.session.with_untracked(|session| match session {
        SessionState::Active(info) => (info.user.clone(), may_switch(&info.role)),
        _ => (String::new(), false),
    });
    // Of another camera or user it is of no use any more, nor for who may not save it.
    let earlier = kept.try_update_untracked(Option::take).flatten();
    if let Some(earlier) = earlier.filter(|e| may_edit && e.user == user && e.camera == camera) {
        ctx.page
            .update_untracked(|page| page.resume_editor(earlier.editor));
    }
    // The answer was to go by signing out, and that has failed: the page stays, and its changes count again. After one that has
    // worked there is no session any more.
    if let Some(Leaving(leaving)) = use_context::<Leaving>() {
        Effect::new(move |_| {
            let is_active = |session: &SessionState| matches!(session, SessionState::Active(_));
            if !leaving.get() && ctx.session.with_untracked(is_active) {
                has_left.set_value(false);
            }
        });
    }
    on_cleanup(move || {
        let editor = ctx.page.try_update_untracked(Page::keep_editor).flatten();
        if let Some(editor) = editor
            && has_left.try_get_value() == Some(false)
        {
            let _ = kept.try_update_untracked(|kept| {
                *kept = Some(Kept {
                    user,
                    camera,
                    editor,
                });
            });
        }
    });
}

/// The page of `camera`, for the router.
pub(crate) fn filter_page(session: RwSignal<SessionState>, camera: String) -> impl IntoView {
    view! { <FilterPage session camera /> }
}

#[component]
fn FilterPage(session: RwSignal<SessionState>, camera: String) -> impl IntoView {
    let ctx = Ctx {
        session,
        camera: StoredValue::new(camera.clone()),
        page: RwSignal::new(Page::default()),
        sub: RwSignal::new(SubStream::default()),
        has_picture: RwSignal::new(false),
    };
    let page = ctx.page;
    let (name, name_load) = (RwSignal::new(None), RwSignal::new(Load::Loading));
    let has_left = StoredValue::new(false);
    keep_edit(ctx, has_left);
    ctx.read();
    ctx.read_camera(name, name_load);
    ctx.keep_up();
    if let Some(CamerasReady(shown)) = use_context::<CamerasReady>() {
        Effect::new(move |_| {
            let is_loading = page.with(Page::is_loading) || name_load.get() == Load::Loading;
            shown.set(if is_loading {
                Load::Loading
            } else {
                Load::Ready
            });
        });
        on_cleanup(move || {
            // The shell may be gone first.
            let _ = shown.try_set(Load::Loading);
        });
    }
    let title = {
        let id = camera.clone();
        move || name.get().unwrap_or_else(|| id.clone())
    };
    let notice = move || page.with(Page::notice);
    let can_retry =
        Memo::new(move |_| page.with(Page::failure).is_some_and(ReadFailure::can_retry));
    let watch = StoredValue::new_local(VisibilityWatch::new(move || {
        // Seen again after hours perhaps, and the picture begins anew as well.
        let reads = |page: &mut Page| page.shown() || page.may_refresh();
        if page_visible() && page.try_update_untracked(reads) == Some(true) {
            ctx.read();
        }
    }));
    on_cleanup(move || {
        let _ = watch.try_update_value(|watch| *watch = None);
    });
    let retry = move |_| {
        page.update(Page::retry);
        ctx.read();
    };
    let has_mask = Memo::new(move |_| page.with(|p| p.mask().is_some()));
    view! {
        <section class="filter" id=hooks::PAGE data-camera-id=camera>
            <p class="filter-back">
                <A href=Section::Cameras.path()>"All cameras"</A>
            </p>
            <h1 tabindex="-1">{NAME} ": " {title}</h1>
            // Always present, so that a screen reader hears it change.
            <p
                id=hooks::NOTICE
                role="status"
                class:error=move || page.with(Page::is_failure_told)
                hidden=move || notice().is_empty()
            >
                {notice}
            </p>
            {move || {
                can_retry
                    .get()
                    .then(|| {
                        view! {
                            <button
                                id=hooks::RETRY
                                type="button"
                                on:click=retry
                            >
                                "Try again"
                            </button>
                        }
                    })
            }}
            {move || has_mask.get().then(|| view! { <Known ctx /> })}
            {leave(page, filter_path(&camera).unwrap_or_default(), has_left)}
        </section>
    }
}

/// The parts of the page once the filter was read.
#[component]
fn Known(ctx: Ctx) -> impl IntoView {
    let page = ctx.page;
    let state = Memo::new(move |_| page.with(|p| p.mask().map(state_text)));
    let of_state = move |of: fn(StateText) -> &'static str| move || state.get().map(of);
    let also_off = Memo::new(move |_| page.with(|p| p.mask().and_then(also_off)));
    let not_watched = Memo::new(move |_| page.with(|p| p.mask().and_then(not_watched_text)));
    let long_loading = Memo::new(move |_| page.with(Page::long_loading));
    let progress =
        Memo::new(move |_| page.with(|p| p.mask().map(|m| progress_lines(m.progress.as_ref()))));
    let counts = Memo::new(move |_| {
        page.with(|p| {
            p.mask()
                .map(|m| (since_text(&m.counts), count_facts(&m.counts)))
        })
    });
    let is_admin = Memo::new(move |_| {
        ctx.session
            .with(|s| matches!(s, SessionState::Active(user) if may_switch(&user.role)))
    });
    let picture = mask_overlay::Known {
        sub: ctx.sub,
        page,
        is_admin,
        save: Callback::new(move |()| ctx.save_areas()),
        has_picture: ctx.has_picture,
    };
    view! {
        <div class="filter-part" id=hooks::STATE data-state=of_state(|s| s.name)>
            <h2>"What it does now"</h2>
            <div role="status">
                <p class="filter-title">{of_state(|s| s.title)}</p>
                <p>{of_state(|s| s.text)}</p>
                {move || also_off.get().map(|text| view! { <p>{text}</p> })}
                {move || {
                    not_watched
                        .get()
                        .map(|text| view! { <p data-hook="not-watched">{text}</p> })
                }}
                {move || long_loading.get().map(|text| view! { <p>{text}</p> })}
            </div>
            {move || if is_admin.get() {
                view! { <Switch ctx /> }.into_any()
            } else {
                view! { <p class="filter-hint">"Only an administrator can switch the filter."</p> }
                    .into_any()
            }}
            <p class="filter-hint">"Recording goes on whether the filter is on or off."</p>
        </div>
        {mask_picture(ctx.session, ctx.camera.get_value(), picture)}
        <div class="filter-part" id=hooks::PROGRESS>
            <h2>"What it has learned"</h2>
            <p class="filter-hint">
                "The picture is divided into small squares. The filter learns in which of them movement is usual."
            </p>
            <ul>
                {move || {
                    progress
                        .get()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|line| view! { <li>{line}</li> })
                        .collect_view()
                }}
            </ul>
        </div>
        <div class="filter-part" id=hooks::COUNTS>
            <h2>"Motion events of this camera"</h2>
            {move || {
                counts
                    .get()
                    .map(|(since, facts)| {
                        view! {
                            <p class="filter-hint">{since}</p>
                            <dl>{facts.into_iter().map(line).collect_view()}</dl>
                        }
                    })
            }}
        </div>
        <p class="filter-hint">{move || {
            let has_picture = ctx.has_picture.get();
            page.with(|page| page.as_of(has_picture))
        }}</p>
    }
}

/// The switch, and how the latest change went. It is not there before the server has told its position once.
#[component]
fn Switch(ctx: Ctx) -> impl IntoView {
    let page = ctx.page;
    let is_on = Memo::new(move |_| page.with(Page::is_on));
    let is_known = Memo::new(move |_| is_on.get().is_some());
    let checked = move || is_on.get() == Some(true);
    let change = Memo::new(move |_| page.with(Page::change_text));
    let is_editing = Memo::new(move |_| page.with(|page| page.editor().is_some()));
    view! {
        {move || {
            is_known
                .get()
                .then(|| {
                    view! {
                        <button
                            id=hooks::SWITCH
                            class="filter-switch"
                            type="button"
                            role="switch"
                            aria-checked=move || flag(checked())
                            // Not `disabled`, which would take the keyboard's focus away in the middle of a change; the text
                            // under it says why.
                            aria-disabled=move || flag(!page.with(Page::can_press))
                            aria-describedby=hooks::CHANGE
                            on:click=move |_| ctx.press()
                        >
                            <span>"Hide false alarms"</span>
                            <span class="filter-position" aria-hidden="true">
                                {move || if checked() { "On" } else { "Off" }}
                            </span>
                        </button>
                    }
                })
        }}
        {move || {
            is_editing
                .get()
                .then(|| {
                    view! {
                        <p class="filter-hint">
                            "The switch works again when you have saved or closed the areas that you edit below."
                        </p>
                    }
                })
        }}
        <p
            id=hooks::CHANGE
            role="status"
            data-change=move || page.with(Page::change_name)
            class:error=move || page.with(Page::has_failed)
            hidden=move || change.get().is_empty()
        >
            {move || change.get()}
        </p>
    }
}

fn line(fact: Fact) -> impl IntoView {
    view! {
        <dt>{fact.label}</dt>
        <dd>{fact.value}</dd>
    }
}
