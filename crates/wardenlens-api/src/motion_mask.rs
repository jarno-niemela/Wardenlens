//! `GET` and `PUT /api/v1/cameras/{id}/motion-mask` (ADR 0017 section 8, ticket #831): what a camera has learned of its usual
//! motion, and the areas and the switch of the user.
//!
//! A cell is a pair `[column, row]`, both from 0. The body of a `PUT` is at most [`MAX_BODY`] bytes. The port comes with
//! [`with_motion_masks`]; without it both routes answer `503`.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::body::to_bytes;
use axum::extract::{Extension, Path, Request};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use wardenlens_core::camera::CameraId;
use wardenlens_core::events::VerdictCounts;
use wardenlens_core::motion::{
    AreaMark, AreasEdit, Cell, CellSet, FilterSwitch, LearnedArea, LearningProgress, MaskEdit,
    MaskEffect, MaskError, MaskState, MaskView, Mode, ModeProgress, MotionMasks, NotAnalysed,
};
use wardenlens_core::time::Timestamp;

use crate::auth::{Caller, Principal};
use crate::error::{ErrorBody, coded_response, error_response};
use crate::sessions::{is_json, read_failure, unavailable};

/// The longest body that is read, in bytes. All 768 cells need less than half of it.
const MAX_BODY: usize = 16 * 1024;

/// What the mask does with the events of the camera now. Only `active` filters events. Where several hold, the first in this
/// order is told: `loading`, `areas_unreadable`, `not_analysed`, `off`, `too_large`, `learning`, `active`. `filter` is told
/// beside it, so a filter that is off is known while nothing is analysed too.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum MaskStateDto {
    /// What is stored is not known yet.
    Loading,
    /// The areas are stored and cannot be read.
    AreasUnreadable,
    /// The video is not analysed; `cause` says why.
    NotAnalysed,
    /// `filter` is off.
    Off,
    /// The mask covers over a quarter of the picture.
    TooLarge,
    /// The mask is empty: nothing is learned or added, or all of it is removed or locked. And every cell is watched.
    Learning,
    /// Usual motion inside the mask is filtered, and all motion in cells that are not watched.
    Active,
}

/// Why the video of the camera is not analysed.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum NotAnalysedDto {
    Disabled,
    NoSubStream,
    CodecUnsupported,
    SourceDown,
    DecoderMissing,
    SandboxUnavailable,
    DecoderFailed,
    WarmingUp,
}

/// By day, or in infrared at night.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum ModeDto {
    Day,
    Infrared,
}

/// Two numbers: the column (0 to 31) and the row (0 to 23) of a cell.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[schema(value_type = Vec<u32>, min_items = 2, max_items = 2)]
struct CellDto([u32; 2]);

/// Connected learned cells.
#[derive(Debug, Serialize, ToSchema)]
struct LearnedAreaDto {
    cells: Vec<CellDto>,
    /// It has a cell that no admin has seen.
    new: bool,
}

/// What is learned in each mode.
#[derive(Debug, Serialize, ToSchema)]
struct LearnedDto {
    day: Vec<LearnedAreaDto>,
    infrared: Vec<LearnedAreaDto>,
}

/// The filtered events by reason.
#[derive(Debug, Serialize, ToSchema)]
struct FilteredDto {
    usual_motion: u64,
    streak: u64,
    light_change: u64,
    /// Something moved only where the user does not watch.
    not_watched: u64,
}

/// The closed `motion` events of the camera since the service started, each once, by the verdict of the analysis.
#[derive(Debug, Serialize, ToSchema)]
struct CountsDto {
    /// When the counting began, in UTC Unix milliseconds; null if it is not known.
    #[schema(required = true)]
    since: Option<i64>,
    real: u64,
    /// Shown without a judgement.
    none: u64,
    filtered: FilteredDto,
}

/// What is learned in one mode, and what may follow.
#[derive(Debug, Serialize, ToSchema)]
struct ModeProgressDto {
    learned_cells: u32,
    /// Cells that are neither learned nor removed, locked or not watched and had an hour with motion in the last 14 days of video.
    moved_cells: u32,
    /// The most such hours of one of them. A cell needs 6, the first about a day of video before the last.
    most_hours: u16,
}

/// How far the learning is, in analysed video: whole blocks of 8 hours, hours and slots of 5 minutes.
#[derive(Debug, Serialize, ToSchema)]
struct ProgressDto {
    blocks: u32,
    hours: u8,
    slots: u8,
    day: ModeProgressDto,
    infrared: ModeProgressDto,
}

/// The motion mask of a camera. With the states `loading` and `areas_unreadable` all fields that a `PUT` sends are null.
#[derive(Debug, Serialize, ToSchema)]
struct MotionMaskDto {
    /// The width of the grid in cells.
    columns: u8,
    /// Its height.
    rows: u8,
    state: MaskStateDto,
    /// Only with the state `not_analysed`.
    #[schema(required = true)]
    cause: Option<NotAnalysedDto>,
    /// The mode in use; null before the first frame.
    #[schema(required = true)]
    mode: Option<ModeDto>,
    learned: LearnedDto,
    /// What the next `PUT` must send. Only a `PUT` changes it, or another view of the camera.
    #[schema(required = true)]
    revision: Option<String>,
    /// Names the view of the camera for which the areas are. If it is another one than before, the camera was changed or told to
    /// learn again, and areas that were drawn for the earlier view do not fit any more.
    #[schema(required = true)]
    view: Option<String>,
    /// To be sent back by a `PUT`, so that a page that was left open does not begin a removal anew that has ended.
    #[schema(required = true)]
    read_in_block: Option<u32>,
    /// Whether events may be filtered at all.
    #[schema(required = true)]
    filter: Option<bool>,
    #[schema(required = true)]
    added: Option<Vec<CellDto>>,
    /// Forgotten, and not learned for 14 days of video.
    #[schema(required = true)]
    removed: Option<Vec<CellDto>>,
    /// Never ignored.
    #[schema(required = true)]
    locked: Option<Vec<CellDto>>,
    /// Whatever moves only here filters its event, a person too. It is not learned from, and recording goes on.
    #[schema(required = true)]
    not_watched: Option<Vec<CellDto>>,
    counts: CountsDto,
    /// Null if it is not known.
    #[schema(required = true)]
    progress: Option<ProgressDto>,
}

/// The areas and the switch that replace those of the camera. A cell can be listed once in all four lists.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct MotionMaskRequest {
    /// `revision` as it was read.
    revision: String,
    /// `read_in_block` as it was read.
    read_in_block: u32,
    /// Off: no event of the camera is filtered; the learning goes on.
    filter: bool,
    added: Vec<CellDto>,
    removed: Vec<CellDto>,
    locked: Vec<CellDto>,
    /// At least 77 of the 768 cells have to stay watched.
    not_watched: Vec<CellDto>,
}

fn cells(set: &CellSet) -> Vec<CellDto> {
    let pair = |cell: Cell| CellDto([cell.column().into(), cell.row().into()]);
    set.iter().map(pair).collect()
}

fn learned(areas: &[LearnedArea]) -> Vec<LearnedAreaDto> {
    let area = |area: &LearnedArea| LearnedAreaDto {
        cells: cells(&area.cells),
        new: area.is_new,
    };
    areas.iter().map(area).collect()
}

impl From<NotAnalysed> for NotAnalysedDto {
    fn from(cause: NotAnalysed) -> Self {
        match cause {
            NotAnalysed::Disabled => Self::Disabled,
            NotAnalysed::NoSubStream => Self::NoSubStream,
            NotAnalysed::CodecUnsupported => Self::CodecUnsupported,
            NotAnalysed::SourceDown => Self::SourceDown,
            NotAnalysed::DecoderMissing => Self::DecoderMissing,
            NotAnalysed::SandboxUnavailable => Self::SandboxUnavailable,
            NotAnalysed::DecoderFailed => Self::DecoderFailed,
            NotAnalysed::WarmingUp => Self::WarmingUp,
        }
    }
}

impl CountsDto {
    fn new(counts: VerdictCounts, since: Option<Timestamp>) -> Self {
        let [usual_motion, streak, light_change, not_watched] = counts.filtered;
        Self {
            since: since.map(Timestamp::as_unix_millis),
            real: counts.real,
            none: counts.none,
            filtered: FilteredDto {
                usual_motion,
                streak,
                light_change,
                not_watched,
            },
        }
    }
}

impl From<ModeProgress> for ModeProgressDto {
    fn from(progress: ModeProgress) -> Self {
        Self {
            learned_cells: progress.learned_cells,
            moved_cells: progress.moved_cells,
            most_hours: progress.most_hours,
        }
    }
}

impl From<LearningProgress> for ProgressDto {
    fn from(progress: LearningProgress) -> Self {
        Self {
            blocks: progress.blocks,
            hours: progress.hours,
            slots: progress.slots,
            day: progress.day.into(),
            infrared: progress.infrared.into(),
        }
    }
}

impl From<MaskView> for MotionMaskDto {
    fn from(view: MaskView) -> Self {
        let (state, cause, user) = match &view.state {
            MaskState::Loading => (MaskStateDto::Loading, None, None),
            MaskState::AreasUnreadable => (MaskStateDto::AreasUnreadable, None, None),
            MaskState::Known(effect, user) => {
                let (state, cause) = match *effect {
                    MaskEffect::NotAnalysed(cause) => (MaskStateDto::NotAnalysed, Some(cause)),
                    MaskEffect::Off => (MaskStateDto::Off, None),
                    MaskEffect::TooLarge => (MaskStateDto::TooLarge, None),
                    MaskEffect::Learning => (MaskStateDto::Learning, None),
                    MaskEffect::Active => (MaskStateDto::Active, None),
                };
                (state, cause.map(Into::into), Some(user))
            }
        };
        let marked = |mark| user.map(|user| cells(user.areas.cells(mark)));
        Self {
            columns: 32,
            rows: 24,
            state,
            cause,
            mode: view.mode.map(|mode| match mode {
                Mode::Day => ModeDto::Day,
                Mode::Infrared => ModeDto::Infrared,
            }),
            learned: LearnedDto {
                day: learned(&view.learned_by_day),
                infrared: learned(&view.learned_in_infrared),
            },
            revision: user.map(|user| user.revision.clone()),
            view: user.map(|user| user.view.clone()),
            read_in_block: user.map(|user| user.read_in_block),
            filter: user.map(|user| user.areas.filter() == FilterSwitch::On),
            added: marked(AreaMark::Added),
            removed: marked(AreaMark::Removed),
            locked: marked(AreaMark::Locked),
            not_watched: marked(AreaMark::NotWatched),
            counts: CountsDto::new(view.counts, view.counts_since),
            progress: view.progress.map(Into::into),
        }
    }
}

type Answer<'a> = Pin<Box<dyn Future<Output = Result<MaskView, MaskError>> + Send + 'a>>;

/// The object-safe view of [`MotionMasks`].
trait MaskPort: Send + Sync {
    fn view<'a>(&'a self, camera: &'a CameraId) -> Answer<'a>;
    fn edit<'a>(&'a self, camera: &'a CameraId, edit: MaskEdit) -> Answer<'a>;
}

impl<M: MotionMasks + Send + Sync> MaskPort for M {
    fn view<'a>(&'a self, camera: &'a CameraId) -> Answer<'a> {
        Box::pin(MotionMasks::view(self, camera))
    }

    fn edit<'a>(&'a self, camera: &'a CameraId, edit: MaskEdit) -> Answer<'a> {
        Box::pin(MotionMasks::edit(self, camera, edit))
    }
}

/// The port as the handlers get it.
#[derive(Clone)]
struct Masks(Arc<dyn MaskPort>);

/// Gives `router` the motion masks. Call it once, on the finished router.
pub fn with_motion_masks<M: MotionMasks + Send + Sync + 'static>(
    router: Router,
    masks: M,
) -> Router {
    router.layer(Extension(Masks(Arc::new(masks))))
}

/// Both routes, for the router of the API.
pub(crate) fn routes<S: Clone + Send + Sync + 'static>() -> OpenApiRouter<S> {
    OpenApiRouter::new().routes(routes!(get_motion_mask, put_motion_mask))
}

fn answer(result: Result<MaskView, MaskError>) -> Response {
    let conflict = |code| coded_response(StatusCode::CONFLICT, code);
    match result {
        Ok(view) => Json(MotionMaskDto::from(view)).into_response(),
        Err(MaskError::UnknownCamera) => error_response(StatusCode::NOT_FOUND),
        Err(MaskError::Loading) => conflict("loading"),
        Err(MaskError::AreasUnreadable) => conflict("areas_unreadable"),
        Err(MaskError::OtherView) => conflict("other_view"),
        Err(MaskError::Outdated) => conflict("outdated"),
        Err(MaskError::Unavailable) => unavailable(),
        // An error that is not known here may have come after the change.
        Err(MaskError::NotKnownYet | _) => {
            coded_response(StatusCode::SERVICE_UNAVAILABLE, "not_known_yet")
        }
    }
}

/// What `body` says; `None` if it is no edit. serde would also read a struct from an array.
fn parse_body(body: &[u8], by: String) -> Option<MaskEdit> {
    if body.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return None;
    }
    let request: MotionMaskRequest = serde_json::from_slice(body).ok()?;
    let lists = [
        (AreaMark::Added, &request.added),
        (AreaMark::Removed, &request.removed),
        (AreaMark::Locked, &request.locked),
        (AreaMark::NotWatched, &request.not_watched),
    ];
    let marks = lists.into_iter().flat_map(|(mark, cells)| {
        cells
            .iter()
            .map(move |CellDto([column, row])| (mark, *column, *row))
    });
    let filter = if request.filter {
        FilterSwitch::On
    } else {
        FilterSwitch::Off
    };
    let areas = AreasEdit::new(marks, filter).ok()?;
    Some(MaskEdit {
        revision: request.revision,
        areas: areas.read_in(request.read_in_block),
        by,
    })
}

/// The motion mask of a camera: what it has learned, the areas of the user, and what the mask does now.
#[utoipa::path(
    get,
    path = "/api/v1/cameras/{id}/motion-mask",
    params(("id" = String, Path, description = "Camera id: a lowercase slug of at most 32 characters")),
    responses(
        (status = 200, description = "The mask", body = MotionMaskDto),
        (status = 400, description = "The id is not a valid camera id", body = ErrorBody),
        (status = 401, description = "Missing or invalid credential", body = ErrorBody),
        (status = 403, description = "With a session: `password_change_required` (the session's user must change a generated password first), `origin_not_allowed` or `csrf_failed`", body = ErrorBody),
        (status = 404, description = "No such camera", body = ErrorBody),
        (status = 409, description = "`other_view`: the camera was changed since the service started, which must be started again", body = ErrorBody),
        (status = 503, description = "The mask cannot be read for now; `Retry-After: 5`", body = ErrorBody)
    )
)]
async fn get_motion_mask(masks: Option<Extension<Masks>>, Path(id): Path<String>) -> Response {
    let Ok(camera) = CameraId::new(&id) else {
        return error_response(StatusCode::BAD_REQUEST);
    };
    let Some(Extension(Masks(masks))) = masks else {
        return unavailable();
    };
    answer(masks.view(&camera).await)
}

/// Replaces the areas and the switch of a camera, from the next frame on.
///
/// The answer is the mask as it is then, once the change is stored.
#[utoipa::path(
    put,
    path = "/api/v1/cameras/{id}/motion-mask",
    params(("id" = String, Path, description = "Camera id: a lowercase slug of at most 32 characters")),
    request_body(content = MotionMaskRequest, content_type = "application/json"),
    responses(
        (status = 200, description = "Stored; the mask as it is now", body = MotionMaskDto),
        (status = 400, description = "A malformed id or body, a cell that is outside the grid, listed twice or in two lists, or fewer than 77 cells that are watched", body = ErrorBody),
        (status = 401, description = "Missing or invalid credential", body = ErrorBody),
        (status = 403, description = "`forbidden` (not an admin), `csrf_failed` or `origin_not_allowed`; or `password_change_required` (the session's user must change a generated password first)", body = ErrorBody),
        (status = 404, description = "No such camera", body = ErrorBody),
        (status = 409, description = "Nothing has changed. `outdated`: the areas were changed since they were read; `loading`: what is stored is not known yet; `areas_unreadable`: the stored areas cannot be read; `other_view`: the camera was changed since the service started, which must be started again", body = ErrorBody),
        (status = 413, description = "The body is over 16 KiB", body = ErrorBody),
        (status = 415, description = "Not `application/json`", body = ErrorBody),
        (status = 503, description = "`unavailable`: nothing has changed, try again later (`Retry-After: 5`); `not_known_yet`: no result after 5 s, the change may still come", body = ErrorBody)
    )
)]
async fn put_motion_mask(
    masks: Option<Extension<Masks>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
    req: Request,
) -> Response {
    if !is_json(req.headers()) {
        return error_response(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    let Ok(camera) = CameraId::new(&id) else {
        return error_response(StatusCode::BAD_REQUEST);
    };
    let body = match to_bytes(req.into_body(), MAX_BODY).await {
        Ok(body) => body,
        Err(error) => return error_response(read_failure(&error)),
    };
    let by = match caller.principal() {
        Principal::User(user) => format!("user {}", user.get()),
        Principal::Token(token) => format!("token {token}"),
    };
    let Some(edit) = parse_body(&body, by) else {
        return error_response(StatusCode::BAD_REQUEST);
    };
    let Some(Extension(Masks(masks))) = masks else {
        return unavailable();
    };
    answer(masks.edit(&camera, edit).await)
}

#[cfg(test)]
pub(crate) mod tests;
