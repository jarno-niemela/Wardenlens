//! TLS policy of Wardenlens (ADR 0016): the one crypto provider (`aws_lc_rs`), the key-exchange group list with the
//! post-quantum hybrid `X25519MLKEM768` first, the TLS 1.3 server rules of ADR 0009 section 8.5 and the health
//! probe's pinned-leaf connector.
//!
//! This is the only workspace crate that may depend on `rustls` or `tokio-rustls` (`deny.toml` `[bans]` and a source
//! scan enforce it). Its public API is **opaque**: no rustls or tokio-rustls type appears in a signature, and
//! neither crate is re-exported, so no other crate can build its own TLS config. It creates no sockets and does no
//! file I/O: callers pass PEM bytes and streams in.
//!
//! The `testing` feature adds helper clients, servers and an in-memory handshake pump for other crates' tests.

mod classify;
mod error;
mod group;
mod identity;
mod probe;
mod provider;
mod server;
mod stream;
#[cfg(any(test, feature = "testing"))]
pub mod testing;

pub use error::{TlsHandshakeError, TlsPolicyError};
pub use group::KxGroup;
pub use identity::{ExpectedLeaf, ServerIdentity, private_key_section_count};
pub use probe::{TlsConnector, pinned_probe_connector};
pub use server::{ServerTlsConfig, TlsAcceptor};
pub use stream::TlsStream;
