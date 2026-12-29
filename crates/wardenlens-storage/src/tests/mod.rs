mod adversary_108_r4;
mod adversary_160;
mod adversary_160_r2;
mod adversary_160_r3;
mod adversary_160_r4;
mod adversary_195_r2;
mod adversary_59_r3;
mod adversary_59_r4;
mod adversary_r5;
mod cells;
mod fault;
mod lookup_420;
#[rustfmt::skip]
#[expect(
    clippy::manual_assert,
    reason = "the adversary's regression test is kept byte for byte"
)]
mod lookup_420_adv_r2;
mod loop_tests;
mod matrix;
mod moves_900;
mod reconcile_cells;
mod reconcile_more;
mod status_63;
mod support;
