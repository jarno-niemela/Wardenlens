//! What the analyser asks of a method, and what a method answers.

use super::grid::CellSet;
use super::smooth::Smooth;

/// What a [`Method`] does with its background before and after it looks at a
/// frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Order {
    /// Forget everything: this frame is the first of a new stream of pictures.
    Start,
    /// First take the frame before this one ([`Smooth::before`]) as the
    /// background: it was a light step. Then go on as with
    /// [`Settle`](Self::Settle).
    Reseed,
    /// The background is not well known yet: learn quickly.
    Settle,
    /// The background is known: learn slowly.
    Steady,
}

/// Finds the active cells of a frame: a model of the background, and the rule
/// that makes a cell active (ADR 0019 section 1).
///
/// All else is shared and belongs to the [`Analyser`](super::Analyser), which
/// also knows when nothing can be said about a frame. So a method answers
/// always and has no error. It allocates nothing after it was made. The same
/// frames and orders always give the same cells.
///
/// The first order is [`Order::Start`]. A method must be safe with any other
/// one too, but its answer means nothing then.
pub trait Method {
    /// The active cells of the next frame.
    fn step(&mut self, picture: &Smooth, order: Order) -> CellSet;
}
