//! The running average as a method (ADR 0017 section 3, ADR 0019 section 2).

use super::background::Background;
use super::constants::{SETTLING_RATE, STEADY_RATE};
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
        let rate = match order {
            Order::Start => {
                self.background.replace(picture.levels());
                SETTLING_RATE
            }
            Order::Reseed => {
                self.background.replace(picture.before());
                SETTLING_RATE
            }
            Order::Settle => SETTLING_RATE,
            Order::Steady => STEADY_RATE,
        };
        self.background.update(picture.levels(), rate)
    }
}
