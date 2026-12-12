//! Recorded playback in the full-screen view (wasm only, task #309; ADR 0008 section 10): the timeline under the video,
//! the clip player behind it and the controls (previous and next segment, speed, download, go live).
//!
//! Everything that is a decision lives in the pure [`crate::timeline`] and [`crate::routes`] modules and is tested
//! natively; this file fetches and draws. A recorded stretch is one request to the clip route, answered with a complete
//! fragmented MP4 and its `Content-Length`. The route needs the session's CSRF header, so the page cannot hand its URL
//! to the `<video>` (a navigation carries no such header, and CSP allows `media-src blob:` only): it fetches the clip
//! into a `Blob` and plays that through an object URL. That is the simplest thing that meets the task (no `MediaSource`,
//! no append queue, no live-edge policy: those exist for a stream that never ends) and ADR 0008 section 10 states its
//! cost, the whole clip in memory, which the one-minute window and the 512 MiB cap bound. A scrub is a new request
//! (section 10, "range playback").
//!
//! The address says where the view is: `/live/<id>` is live, `/live/<id>?t=<UTC ms>` plays from `t`
//! ([`crate::routes::playback_time`]). Every change goes through the router with `replace`, so the browser's back
//! button and Esc still leave the full-screen view in one step. A reload plays the clip that was on again from its own
//! start (`?t` is where that clip began, not where the playhead was; #581 tracks resuming from the playhead).

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::NavigateOptions;
use leptos_router::hooks::use_navigate;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::Closure;
use wasm_bindgen_futures::JsFuture;
use web_sys::{AbortController, HtmlVideoElement};

use crate::api::client::ApiError;
use crate::api::ops::LIST_RECORDINGS;
use crate::api::resilience::{Recovery, media_csrf_stale};
use crate::api::types::SegmentList;
use crate::api::urls::{clip_url, recap_url};
use crate::archive::Listed;
use crate::layout::Viewport;
use crate::motion::Marker;
use crate::player::{read_refusal, request_init};
use crate::routes::{fullscreen_path, playback_path};
use crate::session::{SessionState, authed_client, end_session_from};
use crate::stream::plan::{Answer, answer};
use crate::tiles::hooks;
use crate::timeline;
use crate::timeline::{
    Axis, ClipInfo, DOWNLOAD_URL_LIFETIME_MS, DRAW_WIDTH, MAX_PAGES, MAX_SEGMENTS, MIN_SPAN_UNITS,
    Notice, PAGE_LIMIT, Paging, Recorded, WINDOW_MS, archive_refusal, clip_encoding_refusal,
    clip_length_refusal, clip_window, clock_text, continue_after, export_notice, merge_spans,
    next_speed, next_start, notice_for, paging, play_from, previous_start, reload_needed,
    retry_header_secs, retry_wait_secs, rfc3339, seek_offset_ms, speed_text, step_target,
};
use crate::web::{now_ms, sleep_ms};

/// The height of the timeline's drawing, in the same units.
const DRAW_HEIGHT: u32 = 24;
/// The width of the playhead mark, in drawing units.
const PLAYHEAD_UNITS: u32 = 4;
/// The height of an event marker (task #326), in drawing units: a strip along the bottom of the timeline.
const MARKER_HEIGHT: u32 = 6;
/// The events of the camera that overlap a window `(from_ms, to_ms)`, as markers (`motion::MotionStore::markers`).
pub(crate) type EventSpans = std::sync::Arc<dyn Fn(i64, i64) -> Vec<Marker> + Send + Sync>;
/// The most a clip's `Blob` may hold, as the float `Blob::size` returns.
const MAX_CLIP_BYTES_F64: f64 = 536_870_912.0;

const _: () = assert!(timeline::MAX_CLIP_BYTES == 536_870_912);

// ---- the clip player ----------------------------------------------------------------------------------------------

/// The signals the player writes and the bar reads. All `Copy`.
#[derive(Clone, Copy)]
struct Signals {
    notice: RwSignal<Notice>,
    info: RwSignal<Option<ClipInfo>>,
    /// The wall time of the playhead while a clip plays.
    head: RwSignal<Option<i64>>,
    downloading: RwSignal<bool>,
    /// How many downloads have been handed to the browser (`data-saved`: the browser tests wait on it).
    saved: RwSignal<u32>,
}

struct Inner {
    video: HtmlVideoElement,
    camera: String,
    csrf: Rc<dyn Fn() -> Option<String>>,
    session: RwSignal<SessionState>,
    signals: Signals,
    /// `false` once the player is dropped: work that outlives it ends itself.
    alive: Cell<bool>,
    /// Bumped by every `load` and `clear`: a response for an older one is dropped.
    generation: Cell<u32>,
    abort: RefCell<Option<AbortController>>,
    download_abort: RefCell<Option<AbortController>>,
    /// The object URL of the clip the `<video>` plays, if one is attached.
    url: RefCell<Option<String>>,
    /// The last download's object URL, kept until the next one or the drop (the browser reads it after `click`).
    download: Rc<DownloadSlot>,
    /// The `from` and `to` of the clip asked for last, which a download repeats.
    window: Cell<Option<(i64, i64)>>,
    speed: Cell<u32>,
}

impl Inner {
    /// What a clip request needs of the player: the camera, the CSRF token and the session.
    fn source(&self) -> ClipSource<'_> {
        ClipSource {
            camera: &self.camera,
            csrf: &*self.csrf,
            session: self.session,
        }
    }

    fn current(&self, generation: u32) -> bool {
        self.alive.get() && self.generation.get() == generation
    }

    /// Ends the request in flight and detaches the clip from the `<video>`. Touches the element only when a clip is
    /// attached: a live stream's media source is not ours to detach.
    fn clear_media(&self) {
        // Taken into locals: no `RefCell` borrow is held while the browser is called.
        let controller = self.abort.borrow_mut().take();
        if let Some(controller) = controller {
            controller.abort();
        }
        let url = self.url.borrow_mut().take();
        if let Some(url) = url {
            let _ = web_sys::Url::revoke_object_url(&url);
            self.video.remove_attribute("src").ok();
            self.video.set_default_playback_rate(1.0);
            self.video.set_playback_rate(1.0);
            self.video.load();
        }
        let _ = self.signals.info.try_set(None);
        let _ = self.signals.head.try_set(None);
    }

    fn apply_speed(&self) {
        let rate = f64::from(self.speed.get()) / 1000.0;
        self.video.set_default_playback_rate(rate);
        self.video.set_playback_rate(rate);
    }

    fn attach(&self, blob: &web_sys::Blob, info: ClipInfo, from_ms: i64) {
        let Ok(url) = web_sys::Url::create_object_url_with_blob(blob) else {
            let _ = self.signals.notice.try_set(Notice::Failed);
            return;
        };
        *self.url.borrow_mut() = Some(url.clone());
        self.video.set_src(&url);
        self.apply_speed();
        // The clip starts at a fragment boundary at or before the time asked for: seek to the time asked for (before
        // the metadata is there the browser keeps it as the start position), so the playhead and the playback start
        // where the click was and a step of an arrow key advances however long the GOP is.
        let head = match seek_offset_ms(&info, from_ms) {
            Some(offset) => {
                #[expect(
                    clippy::as_conversions,
                    clippy::cast_precision_loss,
                    reason = "an offset into a clip of at most the one-minute window is far inside an f64's exact range"
                )]
                self.video.set_current_time(offset as f64 / 1000.0);
                from_ms
            }
            None => info.start_ms,
        };
        let _ = self.signals.head.try_set(Some(head));
        let _ = self.signals.info.try_set(Some(info));
        let _ = self.signals.notice.try_set(Notice::None);
        // A refused or interrupted `play()` is not an error of the page: the controls are the user's.
        if let Ok(promise) = self.video.play() {
            spawn_local(async move {
                let _ = JsFuture::from(promise).await;
            });
        }
    }
}

/// The recorded clip of one camera on one `<video>`.
pub(crate) struct ClipPlayer {
    inner: Rc<Inner>,
    on_time: Closure<dyn FnMut()>,
    on_ended: Closure<dyn FnMut()>,
    on_error: Closure<dyn FnMut()>,
}

impl ClipPlayer {
    /// `after` is told the wall time of the end of a clip that played to its end.
    fn new(
        video: HtmlVideoElement,
        camera: String,
        csrf: Rc<dyn Fn() -> Option<String>>,
        session: RwSignal<SessionState>,
        signals: Signals,
        after: Rc<dyn Fn(i64)>,
    ) -> Self {
        let inner = Rc::new(Inner {
            video,
            camera,
            csrf,
            session,
            signals,
            alive: Cell::new(true),
            generation: Cell::new(0),
            abort: RefCell::new(None),
            download_abort: RefCell::new(None),
            url: RefCell::new(None),
            download: DownloadSlot::new(),
            window: Cell::new(None),
            speed: Cell::new(1000),
        });
        // The handlers hold a `Weak`: the player owns them and they must not keep it alive.
        let weak: Weak<Inner> = Rc::downgrade(&inner);
        let on_time = {
            let weak = weak.clone();
            Closure::<dyn FnMut()>::new(move || {
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                if inner.url.borrow().is_none() {
                    return;
                }
                let Some(Some(info)) = inner.signals.info.try_get_untracked() else {
                    return;
                };
                let media_ms = media_ms(inner.video.current_time());
                let _ = inner.signals.head.try_set(Some(info.wall_at(media_ms)));
            })
        };
        let on_ended = {
            let weak = weak.clone();
            Closure::<dyn FnMut()>::new(move || {
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                if inner.url.borrow().is_none() {
                    return;
                }
                if let Some(Some(info)) = inner.signals.info.try_get_untracked() {
                    after(info.end_ms);
                }
            })
        };
        let on_error = Closure::<dyn FnMut()>::new(move || {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            // The media source of a live stream reports its own errors on the same element.
            if inner.url.borrow().is_some() {
                let _ = inner.signals.notice.try_set(Notice::Unplayable);
            }
        });
        for (name, handler) in [
            ("timeupdate", &on_time),
            ("ended", &on_ended),
            ("error", &on_error),
        ] {
            let _ = inner
                .video
                .add_event_listener_with_callback(name, handler.as_ref().unchecked_ref());
        }
        Self {
            inner,
            on_time,
            on_ended,
            on_error,
        }
    }

    /// Plays the recording from `from_ms`: asks for the clip and plays it when it has arrived. A request in flight, and
    /// a clip that plays, are replaced.
    fn load(&self, from_ms: i64) {
        let inner = &self.inner;
        let generation = inner.generation.get().wrapping_add(1);
        inner.generation.set(generation);
        inner.clear_media();
        let Some((from, to)) = clip_window(from_ms, now_ms()) else {
            let _ = inner.signals.notice.try_set(Notice::NoRecording);
            return;
        };
        inner.window.set(Some((from, to)));
        let _ = inner.signals.notice.try_set(Notice::Loading);
        let inner = Rc::clone(inner);
        spawn_local(async move {
            let current = || inner.current(generation);
            let source = inner.source();
            match fetch_clip(&source, &inner.abort, &current, from, to, ClipUse::Play).await {
                Err(Notice::None) => {}
                Err(notice) => {
                    let _ = inner.signals.notice.try_set(notice);
                }
                Ok((blob, info)) => inner.attach(&blob, info, from),
            }
        });
    }

    /// Stops recorded playback: no request, no clip on the `<video>`, no notice.
    fn clear(&self) {
        let inner = &self.inner;
        inner.generation.set(inner.generation.get().wrapping_add(1));
        inner.clear_media();
        let _ = inner.signals.notice.try_set(Notice::None);
    }

    fn set_speed(&self, permille: u32) {
        self.inner.speed.set(permille);
        if self.inner.url.borrow().is_some() {
            self.inner.apply_speed();
        }
    }

    /// Saves the clip that was asked for last: the same range again with `download=1`, into a `Blob` and out through a
    /// link (ADR 0008 section 10: a cookie-authenticated browser cannot navigate to a media URL).
    fn download(&self) {
        let inner = &self.inner;
        let (Some((from, to)), Some(false)) = (
            inner.window.get(),
            inner.signals.downloading.try_get_untracked(),
        ) else {
            return;
        };
        let _ = inner.signals.downloading.try_set(true);
        let inner = Rc::clone(inner);
        spawn_local(async move {
            let current = || inner.alive.get();
            let source = inner.source();
            match fetch_clip(
                &source,
                &inner.download_abort,
                &current,
                from,
                to,
                ClipUse::Save,
            )
            .await
            {
                Err(Notice::None) => {}
                Err(notice) => {
                    let _ = inner.signals.notice.try_set(notice);
                }
                Ok((blob, _)) => {
                    let name = crate::archive::export_file_name(&inner.camera, from, to);
                    if name.is_some_and(|n| inner.download.save(&blob, &n)) {
                        let _ = inner.signals.saved.try_update(|n| *n = n.saturating_add(1));
                    } else {
                        let _ = inner.signals.notice.try_set(Notice::Failed);
                    }
                }
            }
            let _ = inner.signals.downloading.try_set(false);
        });
    }
}

impl Drop for ClipPlayer {
    fn drop(&mut self) {
        let inner = &self.inner;
        inner.alive.set(false);
        for (name, handler) in [
            ("timeupdate", &self.on_time),
            ("ended", &self.on_ended),
            ("error", &self.on_error),
        ] {
            let _ = inner
                .video
                .remove_event_listener_with_callback(name, handler.as_ref().unchecked_ref());
        }
        let controller = inner.download_abort.borrow_mut().take();
        if let Some(controller) = controller {
            controller.abort();
        }
        inner.clear_media();
        inner.download.release();
    }
}

#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "currentTime is a finite number of seconds the clip holds (at most the one-minute window); the product is rounded and far inside an i64"
)]
fn media_ms(seconds: f64) -> i64 {
    if seconds.is_finite() {
        (seconds * 1000.0).round() as i64
    } else {
        0
    }
}

/// The object URL of the last download, which is revoked a minute after the link was clicked, at the next download or when
/// the slot goes, whichever is first. The player of the full-screen view and the Archive page each hold one.
pub(crate) struct DownloadSlot {
    url: RefCell<Option<String>>,
}

impl DownloadSlot {
    pub(crate) fn new() -> Rc<Self> {
        Rc::new(Self {
            url: RefCell::new(None),
        })
    }

    /// Hands `blob` to the browser as a download named `name`. `false` when the browser would not make a link or an object
    /// URL (nothing was handed over).
    pub(crate) fn save(self: &Rc<Self>, blob: &web_sys::Blob, name: &str) -> bool {
        let Ok(url) = web_sys::Url::create_object_url_with_blob(blob) else {
            return false;
        };
        let link = web_sys::window()
            .and_then(|w| w.document())
            .and_then(|d| d.create_element("a").ok())
            .and_then(|e| e.dyn_into::<web_sys::HtmlAnchorElement>().ok());
        let Some(link) = link else {
            let _ = web_sys::Url::revoke_object_url(&url);
            return false;
        };
        link.set_href(&url);
        link.set_download(name);
        link.click();
        // The browser reads the URL right after the click: it is revoked a minute later, at the next download or when the
        // slot goes, whichever is first.
        let old = self.url.borrow_mut().replace(url.clone());
        if let Some(old) = old {
            let _ = web_sys::Url::revoke_object_url(&old);
        }
        let weak = Rc::downgrade(self);
        spawn_local(async move {
            sleep_ms(DOWNLOAD_URL_LIFETIME_MS).await;
            let Some(slot) = weak.upgrade() else {
                return;
            };
            let mut held = slot.url.borrow_mut();
            let ours = held.as_deref() == Some(url.as_str());
            if ours {
                held.take();
            }
            drop(held);
            if ours {
                let _ = web_sys::Url::revoke_object_url(&url);
            }
        });
        true
    }

    /// Revokes the URL that is held, if any.
    pub(crate) fn release(&self) {
        let url = self.url.borrow_mut().take();
        if let Some(url) = url {
            let _ = web_sys::Url::revoke_object_url(&url);
        }
    }
}

impl Drop for DownloadSlot {
    fn drop(&mut self) {
        self.release();
    }
}

/// What a clip request needs to know of whoever asks: the camera, the session's CSRF token and the session (a `401` ends it).
pub(crate) struct ClipSource<'a> {
    pub(crate) camera: &'a str,
    pub(crate) csrf: &'a dyn Fn() -> Option<String>,
    pub(crate) session: RwSignal<SessionState>,
}

/// Why a clip is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClipUse {
    /// To play it in the full-screen view.
    Play,
    /// To save what plays (`download=1`).
    Save,
    /// To export a range chosen on the Archive page (`download=1`); `touches_archive` is whether it reaches into an archive-tier
    /// span, so that a `503` with no `Retry-After` is "the archive is unavailable" (and is not asked again).
    Export { touches_archive: bool },
}

/// Fetches the clip `from..to` (a save or an export adds `download=1`) into a `Blob`. A `429` or `503` is asked again after its
/// `Retry-After`, at most [`MAX_CLIP_RETRIES`] times (ADR 0008 section 4). `Err(Notice::None)` is a request that was
/// superseded (`current` says so): nothing to show.
pub(crate) async fn fetch_clip(
    source: &ClipSource<'_>,
    slot: &RefCell<Option<AbortController>>,
    current: &dyn Fn() -> bool,
    from: i64,
    to: i64,
    how: ClipUse,
) -> Result<(web_sys::Blob, ClipInfo), Notice> {
    let (Some(from_text), Some(to_text)) = (rfc3339(from), rfc3339(to)) else {
        return Err(Notice::NoRecording);
    };
    let url = clip_url(source.camera, &from_text, &to_text, how != ClipUse::Play)
        .map_err(|_| Notice::Failed)?;
    fetch_media(&url, source, slot, current, how).await
}

/// Fetches the recap of `source.camera` (ADR 0008 section 10: its latest eligible closed event) into a `Blob`, with the
/// retries of [`fetch_clip`]. The motion tiles of the live grid loop it (task #326).
pub(crate) async fn fetch_recap(
    source: &ClipSource<'_>,
    slot: &RefCell<Option<AbortController>>,
    current: &dyn Fn() -> bool,
) -> Result<(web_sys::Blob, ClipInfo), Notice> {
    let url = recap_url(source.camera).map_err(|_| Notice::Failed)?;
    fetch_media(&url, source, slot, current, ClipUse::Play).await
}

/// The request loop of [`fetch_clip`] and [`fetch_recap`] for the media URL `url`.
async fn fetch_media(
    url: &str,
    source: &ClipSource<'_>,
    slot: &RefCell<Option<AbortController>>,
    current: &dyn Fn() -> bool,
    how: ClipUse,
) -> Result<(web_sys::Blob, ClipInfo), Notice> {
    let window = web_sys::window().ok_or(Notice::Failed)?;
    let mut retries = 0;
    // After a `403 csrf_failed` (#666): the token this request first carried, and the one it is repeated with. One
    // bootstrap re-fetch and one repeat per request; a second `csrf_failed` is the answer, never recovered again.
    let mut recovered: Option<(Option<String>, String)> = None;
    loop {
        // A request that was superseded before it was sent is not sent.
        if !current() {
            return Err(Notice::None);
        }
        let controller = AbortController::new().map_err(|_| Notice::Failed)?;
        // The token this request carries is its session identity: a `401` ends only that session. The repeat of a
        // recovery carries the re-fetched token (the cookie's), whatever the page holds meanwhile.
        let sent_token = match &recovered {
            Some((_, fresh)) => Some(fresh.clone()),
            None => (source.csrf)(),
        };
        // A `401` ends the session the request was made under: the token it sent, and the one the first request sent.
        let end_session = || {
            end_session_from(source.session, sent_token.as_deref());
            if let Some((first, _)) = &recovered {
                end_session_from(source.session, first.as_deref());
            }
        };
        let init = request_init(&controller, sent_token.clone());
        *slot.borrow_mut() = Some(controller.clone());
        let fetched = JsFuture::from(window.fetch_with_str_and_init(url, &init)).await;
        let response = fetched
            .ok()
            .and_then(|v| v.dyn_into::<web_sys::Response>().ok());
        if !current() {
            return Err(abandon(response.as_ref(), &controller, end_session));
        }
        let response = response.ok_or(Notice::Failed)?;
        let status = response.status();
        if status == 200 {
            let read = read_clip(&response, current).await;
            // A clip refused before or while it was read (or superseded meanwhile) must not keep one of the server's
            // few clip slots busy until its idle timeout: this pass's request is ended.
            if read.is_err() {
                controller.abort();
            }
            return read;
        }
        let (code, retry_header) = read_refusal(&response).await;
        // A `401` ends the session even when this request was superseded meanwhile: the session is gone either way.
        if answer(status, code.as_deref(), None) == Answer::SessionEnded {
            end_session();
            if current() {
                return Err(Notice::Failed);
            }
            controller.abort();
            return Err(Notice::None);
        }
        if !current() {
            controller.abort();
            return Err(Notice::None);
        }
        // `403 csrf_failed` (the CSRF key was rotated): the bootstrap is re-fetched once and the request repeated once with
        // its token, like a `GET` of `SessionClient` (#666). Anything the re-fetch cannot give leaves this refusal as it is.
        if recovered.is_none() && media_csrf_stale(status, code.as_deref()) {
            match recover_media_token(source, sent_token.as_deref(), current, &controller).await {
                MediaStep::Repeat(fresh) => {
                    recovered = Some((sent_token.clone(), fresh));
                    continue;
                }
                MediaStep::End(notice) => return Err(notice),
                MediaStep::Refused => {}
            }
        }
        // The archive volume's `503` carries no `Retry-After`; asking again at once cannot help.
        if let ClipUse::Export { touches_archive } = how
            && let Some(notice) = archive_refusal(touches_archive, status, retry_header.as_deref())
        {
            return Err(notice);
        }
        let retry_after = retry_header_secs(retry_header.as_deref());
        let reply = answer(status, code.as_deref(), retry_after);
        if let Some(after_secs) = retry_wait_secs(status, reply, retries, retry_after) {
            retries = retries.saturating_add(1);
            sleep_ms(i32::try_from(after_secs.saturating_mul(1000)).unwrap_or(i32::MAX)).await;
            continue;
        }
        return Err(match how {
            ClipUse::Export { .. } => export_notice(status, code.as_deref(), reply),
            ClipUse::Play | ClipUse::Save => notice_for(status, code.as_deref(), reply),
        });
    }
}

/// A request that was superseded while it was in flight: a `401` still ends the session (it is gone either way, `end_session`
/// does it), and this pass's own request is ended, not the slot's, which then holds the newer request.
fn abandon(
    response: Option<&web_sys::Response>,
    controller: &AbortController,
    end_session: impl FnOnce(),
) -> Notice {
    if let Some(response) = response
        && answer(response.status(), None, None) == Answer::SessionEnded
    {
        end_session();
    }
    controller.abort();
    Notice::None
}

/// What a `403 csrf_failed` of a media request leads to ([`recover_media_token`]).
enum MediaStep {
    /// Repeat the request once with this token.
    Repeat(String),
    /// The request is over with this notice (the session ended, or the request was superseded meanwhile).
    End(Notice),
    /// The re-fetch gave nothing: the refusal is the answer.
    Refused,
}

/// The one bootstrap re-fetch for a media request that carried `sent` and was refused `403 csrf_failed` (#666). A `401` of
/// it has ended the session `sent` belonged to.
async fn recover_media_token(
    source: &ClipSource<'_>,
    sent: Option<&str>,
    current: &dyn Fn() -> bool,
    controller: &AbortController,
) -> MediaStep {
    match authed_client(source.session).recover_csrf(sent).await {
        Recovery::Fresh(fresh) => MediaStep::Repeat(fresh.expose().to_owned()),
        // Superseded during the re-fetch: the newer request owns the notice, so this one ends quietly (#672).
        Recovery::SessionEnded | Recovery::Failed if !current() => {
            controller.abort();
            MediaStep::End(Notice::None)
        }
        Recovery::SessionEnded => MediaStep::End(Notice::Failed),
        Recovery::Failed => MediaStep::Refused,
    }
}

/// The body and the headers of a `200` answer. A clip with no plain `Content-Length`, or one over [`MAX_CLIP_BYTES`], is
/// refused from the headers before a byte is read, and again from the bytes read.
async fn read_clip(
    response: &web_sys::Response,
    current: &dyn Fn() -> bool,
) -> Result<(web_sys::Blob, ClipInfo), Notice> {
    let header = |name: &str| response.headers().get(name).ok().flatten();
    // No plain length would leave `blob()` to buffer without a bound: refused before a byte is read.
    if let Some(notice) = clip_encoding_refusal(header("content-encoding").as_deref())
        .or_else(|| clip_length_refusal(header("content-length").as_deref()))
    {
        return Err(notice);
    }
    let info = ClipInfo::parse(
        header("wardenlens-clip-start-ms").as_deref(),
        header("wardenlens-clip-end-ms").as_deref(),
        header("wardenlens-clip-segment-map").as_deref(),
    )
    .ok_or(Notice::Failed)?;
    let promise = response.blob().map_err(|_| Notice::Failed)?;
    let blob = JsFuture::from(promise)
        .await
        .ok()
        .and_then(|v| v.dyn_into::<web_sys::Blob>().ok());
    if !current() {
        return Err(Notice::None);
    }
    let blob = blob.ok_or(Notice::Failed)?;
    if blob.size() > MAX_CLIP_BYTES_F64 {
        return Err(Notice::TooLarge);
    }
    Ok((blob, info))
}

// ---- the recordings listing ---------------------------------------------------------------------------------------

/// Where the listing of recordings is, for the page and the browser tests (`data-recordings`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Listing {
    Loading,
    Ready,
    Failed,
}

impl Listing {
    const fn attribute(self) -> &'static str {
        match self {
            Listing::Loading => "loading",
            Listing::Ready => "ready",
            Listing::Failed => "failed",
        }
    }
}

/// The recorded segments of `camera` that overlap `start..end` with the tier each was on, page by page (at most
/// [`MAX_PAGES`] pages and [`MAX_SEGMENTS`] segments). The flag says the listing was cut short: it had more to give than
/// the bounds let the page read.
pub(crate) async fn fetch_listing(
    session: RwSignal<SessionState>,
    camera: &str,
    start: i64,
    end: i64,
) -> Result<(Vec<Listed>, bool), ApiError> {
    let (Some(from), Some(to)) = (rfc3339(start), rfc3339(end)) else {
        return Ok((Vec::new(), false));
    };
    let limit = PAGE_LIMIT.to_string();
    let client = authed_client(session);
    let mut out: Vec<Listed> = Vec::new();
    let mut cursor: Option<String> = None;
    let mut cut = false;
    for pages_read in 1..=MAX_PAGES {
        let mut query = vec![
            ("camera", camera),
            ("from", from.as_str()),
            ("to", to.as_str()),
            ("limit", limit.as_str()),
        ];
        if let Some(c) = cursor.as_deref() {
            query.push(("cursor", c));
        }
        let page = client
            .get::<SegmentList>(&LIST_RECORDINGS, &[], &query)
            .await?;
        out.extend(page.segments.iter().map(|s| Listed {
            recorded: Recorded {
                start_ms: s.started_at,
                end_ms: s.ended_at,
            },
            tier: s.tier,
        }));
        let overflowed = out.len() > MAX_SEGMENTS;
        out.truncate(MAX_SEGMENTS);
        match paging(
            page.next_cursor.is_some(),
            out.len(),
            overflowed,
            pages_read,
        ) {
            Paging::Next => cursor = page.next_cursor,
            Paging::Done { cut: c } => {
                cut = c;
                break;
            }
        }
    }
    Ok((out, cut))
}

/// [`fetch_listing`] without the tiers, for the timeline of the full-screen view.
async fn fetch_recordings(
    session: RwSignal<SessionState>,
    camera: &str,
    start: i64,
    end: i64,
) -> Result<Vec<Recorded>, ApiError> {
    let (list, _) = fetch_listing(session, camera, start, end).await?;
    Ok(list.into_iter().map(|l| l.recorded).collect())
}

/// What the listing request writes.
#[derive(Clone, Copy)]
struct Feed {
    listing: RwSignal<Listing>,
    segments: RwSignal<Vec<Recorded>>,
    /// The window the segments were asked for.
    window: RwSignal<(i64, i64)>,
    /// The number of the newest request; an answer to an older one is dropped.
    seq: RwSignal<u32>,
    session: RwSignal<SessionState>,
}

/// Reads the last hour of recordings of `camera` and replaces the timeline's content with it. Every reactive access after
/// the `.await` is a `try_*` form (the view may be gone by then; `tests/source_scan.rs`).
fn reload(feed: Feed, camera: &str) {
    let end = now_ms();
    let start = end.saturating_sub(WINDOW_MS);
    let Some(id) = feed.seq.try_update_untracked(|n| {
        *n = n.wrapping_add(1);
        *n
    }) else {
        return;
    };
    feed.listing.set(Listing::Loading);
    let camera = camera.to_owned();
    spawn_local(async move {
        let result = fetch_recordings(feed.session, &camera, start, end).await;
        if feed.seq.try_get_untracked() != Some(id) {
            return;
        }
        match result {
            Ok(list) => {
                let _ = feed.window.try_set((start, end));
                let _ = feed.segments.try_set(list);
                let _ = feed.listing.try_set(Listing::Ready);
            }
            Err(_) => {
                // A `401` already ended the session (`authed_client`).
                let _ = feed.listing.try_set(Listing::Failed);
            }
        }
    });
}

// ---- the bar ------------------------------------------------------------------------------------------------------

/// The width of the timeline element as the whole pixels the pure mapping works in, or `None` for no width.
pub(crate) fn whole_width(css_px: f64) -> Option<u32> {
    Viewport::from_css(css_px, 0.0)
        .map(|v| v.width)
        .filter(|w| *w > 0)
}

/// The timeline, the clip player and the controls under the video of the full-screen view. `at` is the playback time of
/// the address (`None`: live); `visible` is the page's visibility, since a hidden page holds no request.
pub(crate) fn playback_bar(
    camera: String,
    video_ref: NodeRef<leptos::html::Video>,
    at: Memo<Option<i64>>,
    visible: RwSignal<bool>,
    session: RwSignal<SessionState>,
    csrf: Rc<dyn Fn() -> Option<String>>,
    events: EventSpans,
) -> impl IntoView {
    view! { <PlaybackBar camera video_ref at visible session csrf events /> }
}

#[component]
fn PlaybackBar(
    camera: String,
    video_ref: NodeRef<leptos::html::Video>,
    at: Memo<Option<i64>>,
    visible: RwSignal<bool>,
    session: RwSignal<SessionState>,
    csrf: Rc<dyn Fn() -> Option<String>>,
    events: EventSpans,
) -> impl IntoView {
    let navigate = use_navigate();
    let signals = Signals {
        notice: RwSignal::new(Notice::None),
        info: RwSignal::new(None),
        head: RwSignal::new(None),
        downloading: RwSignal::new(false),
        saved: RwSignal::new(0),
    };
    let speed = RwSignal::new(1000_u32);
    let feed = Feed {
        listing: RwSignal::new(Listing::Loading),
        segments: RwSignal::new(Vec::new()),
        window: RwSignal::new({
            let end = now_ms();
            (end.saturating_sub(WINDOW_MS), end)
        }),
        seq: RwSignal::new(0),
        session,
    };
    reload(feed, &camera);
    let spans = Memo::new(move |_| feed.segments.with(|s| merge_spans(s)));
    // The events of the camera inside the window (task #326), where the store knows them.
    let marks = Memo::new(move |_| {
        let (start, end) = feed.window.get();
        events(start, end)
    });
    let starts = Memo::new(move |_| {
        feed.segments
            .with(|s| s.iter().map(|r| r.start_ms).collect::<Vec<_>>())
    });
    // Where the playhead is: the clip's while one plays, else where the address says.
    let playhead = Memo::new(move |_| signals.head.get().or_else(|| at.get()));

    // Bumped when a control asks for the time the address already holds (a retry after a refused clip, a step that lands
    // where the playhead began): the router has nothing to change then, so the load is asked for here.
    let reloads = RwSignal::new(0_u32);
    let go: Rc<dyn Fn(Option<i64>)> = {
        let camera = camera.clone();
        Rc::new(move |target: Option<i64>| {
            if reload_needed(target, at.get_untracked()) {
                reloads.update(|n| *n = n.wrapping_add(1));
            }
            let path = match target {
                Some(ms) => playback_path(&camera, ms),
                None => fullscreen_path(&camera),
            };
            if let Some(path) = path {
                navigate(
                    &path,
                    NavigateOptions {
                        replace: true,
                        scroll: false,
                        ..NavigateOptions::default()
                    },
                );
            }
        })
    };

    // The player, made once the `<video>` is mounted.
    let player = StoredValue::new_local(None::<ClipPlayer>);
    let ready = RwSignal::new(false);
    {
        let camera = camera.clone();
        let go = Rc::clone(&go);
        Effect::new(move |_| {
            let Some(video) = video_ref.get() else {
                return;
            };
            if player.with_value(Option::is_some) {
                return;
            }
            let after = {
                let go = Rc::clone(&go);
                Rc::new(move |end_ms: i64| {
                    // The recordings in the window say what follows the clip; none means the clip reached the end.
                    let next = spans
                        .try_with_untracked(|s| continue_after(s, end_ms))
                        .flatten();
                    go(next);
                })
            };
            player.set_value(Some(ClipPlayer::new(
                video,
                camera.clone(),
                Rc::clone(&csrf),
                session,
                signals,
                after,
            )));
            ready.set(true);
        });
    }
    Effect::new(move |_| {
        if !ready.get() {
            return;
        }
        let (target, shown) = (at.get(), visible.get());
        reloads.track();
        player.with_value(|p| {
            let Some(p) = p else {
                return;
            };
            match (target, shown) {
                (Some(ms), true) => p.load(ms),
                _ => p.clear(),
            }
        });
    });
    Effect::new(move |_| {
        let rate = speed.get();
        if ready.get() {
            player.with_value(|p| {
                if let Some(p) = p {
                    p.set_speed(rate);
                }
            });
        }
    });
    on_cleanup(move || {
        // Dropping the player ends its request and detaches its clip.
        let _ = player.try_update_value(|p| *p = None);
    });

    let svg_ref = NodeRef::<leptos::svg::Svg>::new();
    let draw = move || {
        let (start, end) = feed.window.get();
        Axis::new(start, end, DRAW_WIDTH)
    };
    let on_click = {
        let go = Rc::clone(&go);
        move |ev: leptos::ev::MouseEvent| {
            // The drawing's own box, not the bordered `.timeline` around it: the drawing is what the click is on.
            let Some(svg) = svg_ref.get_untracked() else {
                return;
            };
            let rect = svg.get_bounding_client_rect();
            let (start, end) = feed.window.get_untracked();
            let Some(axis) = whole_width(rect.width()).and_then(|w| Axis::new(start, end, w))
            else {
                return;
            };
            let ms = axis.px_to_ms(f64::from(ev.client_x()) - rect.left());
            if let Some(from) = spans.with_untracked(|s| play_from(s, ms)) {
                go(Some(from));
            }
        }
    };
    let on_key = {
        let go = Rc::clone(&go);
        move |ev: leptos::ev::KeyboardEvent| {
            let direction: i64 = match ev.key().as_str() {
                "ArrowLeft" => -1,
                "ArrowRight" => 1,
                _ => return,
            };
            ev.prevent_default();
            let (_, end) = feed.window.get_untracked();
            let here = playhead.get_untracked().unwrap_or(end);
            if let Some(from) = spans.with_untracked(|s| step_target(s, here, direction)) {
                go(Some(from));
            }
        }
    };
    let reference = move || playhead.get().unwrap_or_else(|| feed.window.get().1);
    let previous = Memo::new(move |_| starts.with(|s| previous_start(s, reference())));
    let next = Memo::new(move |_| starts.with(|s| next_start(s, reference())));
    let live_now = Memo::new(move |_| at.get().is_none());
    let go_previous = {
        let go = Rc::clone(&go);
        move |_| {
            if let Some(ms) = previous.get_untracked() {
                go(Some(ms));
            }
        }
    };
    let go_next = {
        let go = Rc::clone(&go);
        move |_| {
            if let Some(ms) = next.get_untracked() {
                go(Some(ms));
            }
        }
    };
    let go_live = {
        let go = Rc::clone(&go);
        let camera = camera.clone();
        move |_| {
            // The listing is read again, so what was recorded while the user watched is on the timeline.
            reload(feed, &camera);
            go(None);
        }
    };
    let cycle_speed = move |_| speed.update(|s| *s = next_speed(*s));
    let download = move |_| {
        player.with_value(|p| {
            if let Some(p) = p {
                p.download();
            }
        });
    };

    view! {
        <div
            class="live-full-bar"
            id=hooks::PLAYBACK
            data-camera-id=camera
            data-clip-state=move || signals.notice.get().attribute()
            data-clip-start=move || signals.info.get().map(|i| i.start_ms)
            data-clip-end=move || signals.info.get().map(|i| i.end_ms)
            data-playhead=move || playhead.get()
            data-speed=move || speed.get()
            data-saved=move || signals.saved.get()
            on:pointerdown=|ev| ev.stop_propagation()
        >
            <p
                class="live-full-notice"
                id=hooks::PLAYBACK_NOTICE
                role="status"
                hidden=move || signals.notice.get() == Notice::None
            >
                {move || signals.notice.get().text()}
            </p>
            <div
                class="timeline"
                id=hooks::TIMELINE
                role="slider"
                tabindex="0"
                aria-label="Recording timeline"
                aria-valuemin=move || feed.window.get().0
                aria-valuemax=move || feed.window.get().1
                aria-valuenow=move || playhead.get().unwrap_or_else(|| feed.window.get().1)
                aria-valuetext=move || {
                    playhead
                        .get()
                        .and_then(clock_text)
                        .map_or_else(|| "Live".to_owned(), |t| format!("{t} UTC"))
                }
                data-recordings=move || feed.listing.get().attribute()
                data-spans=move || spans.with(Vec::len)
                data-events=move || marks.with(Vec::len)
                data-window-start=move || feed.window.get().0
                data-window-end=move || feed.window.get().1
                on:click=on_click
                on:keydown=on_key
            >
                <svg
                    node_ref=svg_ref
                    class="timeline-svg"
                    viewBox=format!("0 0 {DRAW_WIDTH} {DRAW_HEIGHT}")
                    preserveAspectRatio="none"
                    aria-hidden="true"
                >
                    <For
                        each=move || {
                            let window = feed.window.get();
                            spans.get().into_iter().map(|s| (s, window)).collect::<Vec<_>>()
                        }
                        key=|(s, w)| (s.start_ms, s.end_ms, w.0, w.1)
                        children=move |(s, (start, end))| {
                            let (x, width) = Axis::new(start, end, DRAW_WIDTH)
                                .map_or((0, 0), |a| a.span_rect(s.start_ms, s.end_ms, MIN_SPAN_UNITS));
                            view! {
                                <rect
                                    class="timeline-span"
                                    x=x.to_string()
                                    y="0"
                                    width=width.to_string()
                                    height=DRAW_HEIGHT.to_string()
                                ></rect>
                            }
                        }
                    />
                    <For
                        each=move || {
                            let window = feed.window.get();
                            marks.get().into_iter().map(|m| (m, window)).collect::<Vec<_>>()
                        }
                        key=|(m, w)| (m.id, m.start, m.end, w.0, w.1)
                        children=move |(m, (start, end))| {
                            let (x, width) = Axis::new(start, end, DRAW_WIDTH)
                                .map_or((0, 0), |a| a.span_rect(m.start, m.end, MIN_SPAN_UNITS));
                            view! {
                                <rect
                                    class=hooks::TIMELINE_EVENT_CLASS
                                    x=x.to_string()
                                    y=(DRAW_HEIGHT - MARKER_HEIGHT).to_string()
                                    width=width.to_string()
                                    height=MARKER_HEIGHT.to_string()
                                ></rect>
                            }
                        }
                    />
                    {move || {
                        let axis = draw();
                        playhead
                            .get()
                            .zip(axis)
                            .map(|(ms, axis)| {
                                // Centred on its time, and kept inside the drawing.
                                let x = axis.mark_x(ms, PLAYHEAD_UNITS);
                                view! {
                                    <rect
                                        class="timeline-playhead"
                                        x=x.to_string()
                                        y="0"
                                        width=PLAYHEAD_UNITS.to_string()
                                        height=DRAW_HEIGHT.to_string()
                                    ></rect>
                                }
                            })
                    }}
                </svg>
            </div>
            <div class="live-full-controls">
                <span class="live-full-clock" id=hooks::PLAYBACK_CLOCK>
                    {move || {
                        playhead
                            .get()
                            .and_then(clock_text)
                            .map_or_else(|| "Live".to_owned(), |t| format!("{t} UTC"))
                    }}
                </span>
                <button
                    type="button"
                    id=hooks::PREVIOUS
                    aria-label="Previous recording"
                    disabled=move || previous.get().is_none()
                    on:click=go_previous
                >
                    "Prev"
                </button>
                <button
                    type="button"
                    id=hooks::NEXT
                    aria-label="Next recording"
                    disabled=move || next.get().is_none()
                    on:click=go_next
                >
                    "Next"
                </button>
                <button
                    type="button"
                    id=hooks::SPEED
                    aria-label=move || format!("Playback speed {}", speed_text(speed.get()))
                    disabled=move || live_now.get()
                    on:click=cycle_speed
                >
                    {move || speed_text(speed.get())}
                </button>
                <button
                    type="button"
                    id=hooks::DOWNLOAD
                    disabled=move || signals.info.with(Option::is_none) || signals.downloading.get()
                    on:click=download
                >
                    "Download"
                </button>
                <button
                    type="button"
                    id=hooks::GO_LIVE
                    disabled=move || live_now.get()
                    on:click=go_live
                >
                    "Go live"
                </button>
            </div>
        </div>
    }
}
