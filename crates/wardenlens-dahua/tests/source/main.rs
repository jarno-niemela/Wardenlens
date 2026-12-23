//! `DahuaSource` against a scripted in-memory CGI server (task #318). No network, no real clock,
//! no sleep (TEST-5): see `rig`.

mod adversary;
mod adversary_nc;
mod events;
mod hostile;
mod liveness;
mod lockout;
mod login;
mod lookup;
mod rig;
