//! Tiered storage policy: a pure planner that keeps both volumes above their
//! free-space floor (ADR 0005 section 6).
//!
//! The planner performs no I/O. The storage adapter probes the volumes, calls
//! [`plan`], and executes the returned actions.

mod archive_side;
mod files;
mod index;
mod lister;
mod plan;
mod status;
mod types;

#[cfg(test)]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "test arithmetic on small bounded values"
)]
mod order_tests;
#[cfg(test)]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "test arithmetic on small bounded values"
)]
mod proptests;
#[cfg(test)]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "test arithmetic on small bounded values"
)]
mod tests;

pub use archive_side::{ArchiveAccount, Carried};
#[cfg(any(test, feature = "test-support"))]
pub use files::{MemoryHandle, MemorySegmentFiles};
pub use files::{OpenedSegment, SegmentFiles, SegmentOpenError};
pub use index::{
    IndexedSegment, MAX_DURATION_MS, MAX_LIST_LIMIT, MAX_OLDEST, MAX_SEGMENT_BYTES, SegmentCursor,
    SegmentIndex, SegmentPage, TierTotals, TierUsage, TransientFault,
};
pub use lister::{SegmentListError, SegmentLister};
pub use plan::{
    Action, ArchiveStatus, HotState, OverflowQuantity, Plan, PlanError, PlanInput, plan,
    plan_carried,
};
pub use status::{
    ArchiveCondition, ArchiveUnavailableCause, StorageSnapshot, StorageStatus, StorageStatusError,
    TickErrorKind, TierStatus, VolumeStatus, free_percent,
};
pub use types::{
    ArchiveState, DEFAULT_EMERGENCY_RESERVE_BYTES, HotFloor, MinFreePercent, MinFreePercentError,
    Policy, SegmentId, StoredSegment, Tier, VolumeSpace, effective_reserve_bytes, hot_floor,
};
