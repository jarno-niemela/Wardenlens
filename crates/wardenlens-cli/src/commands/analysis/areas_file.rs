//! The areas of `analysis replay`: a JSON object with one entry per camera, each with the lists of cells that a page sends
//! (ADR 0017 sections 4 and 8). They are used as if the user had drawn them before the first picture.

use std::collections::BTreeMap;

use wardenlens_core::motion::{AreaMark, AreasEdit, AreasEditError, FilterSwitch};

use super::input::{CameraFiles, InputError, is_name};

#[derive(Debug, thiserror::Error)]
pub(crate) enum AreasFileError {
    #[error(transparent)]
    Read(#[from] InputError),
    #[error("the areas are not a JSON object of cameras, each with lists of cells")]
    Format(#[source] serde_json::Error),
    #[error("the areas have a list that is none of `not_watched`, `added`, `removed` and `locked`")]
    UnknownList,
    /// Without it a wrong name would read as an area that hides nothing.
    #[error("the areas are for camera {0}, and the file list has none of that name")]
    UnknownCamera(String),
    #[error("the areas of camera {camera} cannot be used")]
    Areas {
        camera: String,
        #[source]
        source: AreasEditError,
    },
}

/// The lists of a camera by name, each with its cells as `[column, row]`.
type Lists = BTreeMap<String, Vec<[u32; 2]>>;

fn mark(list: &str) -> Result<AreaMark, AreasFileError> {
    match list {
        "not_watched" => Ok(AreaMark::NotWatched),
        "added" => Ok(AreaMark::Added),
        "removed" => Ok(AreaMark::Removed),
        "locked" => Ok(AreaMark::Locked),
        _ => Err(AreasFileError::UnknownList),
    }
}

/// The areas of each camera that has any, by its name in the file list.
pub(super) fn areas(
    bytes: &[u8],
    cameras: &[CameraFiles],
) -> Result<BTreeMap<String, AreasEdit>, AreasFileError> {
    let lists: BTreeMap<String, Lists> =
        serde_json::from_slice(bytes).map_err(AreasFileError::Format)?;
    let areas = lists.into_iter().map(|(camera, lists)| {
        if !cameras.iter().any(|known| known.name == camera) {
            // Whatever else stands there is not repeated.
            let name = if is_name(&camera) {
                camera
            } else {
                "?".to_owned()
            };
            return Err(AreasFileError::UnknownCamera(name));
        }
        let mut marks = Vec::new();
        for (list, cells) in lists {
            let mark = mark(&list)?;
            marks.extend(cells.into_iter().map(|[column, row]| (mark, column, row)));
        }
        match AreasEdit::new(marks, FilterSwitch::On) {
            Ok(areas) => Ok((camera, areas)),
            Err(source) => Err(AreasFileError::Areas { camera, source }),
        }
    });
    areas.collect()
}
