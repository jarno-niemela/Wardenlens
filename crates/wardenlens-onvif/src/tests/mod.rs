//! Tests. Each module enumerates one input space (TEST-9) and says which.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code: small bounded counters and readable string building"
)]

mod client;
mod discovery;
mod discovery_adv;
mod discovery_adv_r2;
mod discovery_adversary;
mod fixtures;
mod leaks;
mod lifetime;
mod lifetime_adv_r2;
mod limits;
mod namespaces;
mod parse;
mod props;
mod pull_timeout;
mod pullpoint;
mod server;
mod source;
mod source_adv_r3;
mod source_fail;
mod source_renew;
mod source_rig;
mod source_storm;
mod source_topics;
mod stream_uri;
