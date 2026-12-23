//! `BaichuanSource` against a scripted in-memory camera (task #317). No network, no real clock,
//! no sleep (TEST-5): see `rig`.

mod adversary_317;
mod adversary_317_r2;
mod events;
mod hostile;
mod liveness;
mod lockout;
mod login;
mod random_317;
mod rig;
