//! The running average as a method (ADR 0017 section 3, ADR 0019 section 2).

use super::background::Background;
use super::grid::CellSet;
use super::method::{Method, Order};
use super::smooth::Smooth;

/// Compares each frame with the running average of those before it.
///
/// It needs about 0.9 MB, all allocated when it is made.
#[derive(Debug)]
#[cfg_attr(test, derive(Clone))]
pub struct Average {
    background: Background,
}

impl Default for Average {
    fn default() -> Self {
        Self {
            background: Background::new(),
        }
    }
}

impl Method for Average {
    fn step(&mut self, picture: &Smooth, order: Order) -> CellSet {
        if let Some(levels) = order.new_background(picture) {
            self.background.replace(levels);
        }
        self.background.update(picture.levels(), order.rate())
    }
}
