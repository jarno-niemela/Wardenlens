//! The egress choke point (ADR 0014 section 4): the only crate that may create an outbound
//! inet socket or resolve a name (older code moves here with #351 to #353, and a lint enforces it
//! with #354). It depends on core only, and only `cli` depends on it; every other
//! crate receives a [`Connector`](wardenlens_core::mode::Connector) from `cli`.
//!
//! [`TokioConnector`] handles each request in this order:
//!
//! 1. Read the mode and refuse a purpose it does not allow, before any lookup.
//! 2. Resolve the name once through the [`Resolver`]; an IP literal needs no lookup. More than
//!    [`MAX_ANSWERS`] answers are refused, not truncated.
//! 3. Refuse the whole request if any answer is a cloud metadata address, then if core's policy
//!    does not allow the class of every answer.
//! 4. Connect to those addresses only, in answer order. Nothing is resolved again.
//! 5. Log one `egress` event. It never carries a host, an address, a port or a URL.
//!
//! Steps 2 and 4 share one deadline, [`REQUEST_TIMEOUT`].
//!
//! Not here yet: closing connections when the mode is lowered (#350), and the datagram path of
//! ADR 0014 4.6, for which core has no port. Until then `discovery` and `doctor_upnp` are refused.

mod connector;
mod event;
mod resolver;

pub use connector::{REQUEST_TIMEOUT, TokioConnector};
pub use resolver::{MAX_ANSWERS, Resolver, SystemResolver};
