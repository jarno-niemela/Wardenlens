//! The socket caps are the API's one slot counter ([`crate::slots`], ticket #500, SEC-10): the
//! event sockets keep their own instance and their own caps (ADR 0007 section 9), and the code
//! that counts them is shared with the live streams.

pub(super) use crate::slots::{Refusal, Slot, Slots};
