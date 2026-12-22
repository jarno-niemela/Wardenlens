//! `BaichuanSource` against a scripted in-memory camera (task #317). No network, no real clock,
//! no sleep (TEST-5): see `rig`.

mod adversary_317;
mod events;
mod hostile;
mod liveness;
mod lockout;
mod login;
mod rig;
