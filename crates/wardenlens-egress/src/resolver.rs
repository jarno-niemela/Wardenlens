//! Name resolution: the injected port and its production implementation.

use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};

/// The most addresses one name may resolve to (ADR 0014 4.2 step 2).
pub const MAX_ANSWERS: usize = 16;

/// Resolves a name to its addresses. The answers are untrusted: the connector vets every one.
pub trait Resolver: Send + Sync {
    /// Every address of `name`. An implementation that caps the list must return more than
    /// [`MAX_ANSWERS`] addresses when there are more, so that the connector refuses the name
    /// instead of judging a part of its answers.
    ///
    /// # Errors
    /// The lookup failed, an unknown name included.
    fn resolve(&self, name: &str) -> impl Future<Output = io::Result<Vec<IpAddr>>> + Send;
}

/// The host's own resolver, `tokio::net::lookup_host`.
///
/// tokio runs the lookup on its blocking pool, where it cannot be cancelled: after a timeout or a
/// dropped request the answer is ignored, but that thread is busy until the system gives up.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemResolver;

impl Resolver for SystemResolver {
    async fn resolve(&self, name: &str) -> io::Result<Vec<IpAddr>> {
        // The connector adds the port of the request; a lookup needs none.
        Ok(capped(tokio::net::lookup_host((name, 0)).await?))
    }
}

/// One answer over the cap is kept, so that the connector sees that there were too many.
fn capped(answers: impl Iterator<Item = SocketAddr>) -> Vec<IpAddr> {
    answers
        .map(|a| a.ip())
        .take(MAX_ANSWERS.saturating_add(1))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    #[test]
    fn a_list_over_the_cap_stays_over_the_cap() {
        let answer = SocketAddr::from((Ipv4Addr::new(192, 0, 2, 1), 0));
        for (given, kept) in [(0, 0), (1, 1), (15, 15), (16, 16), (17, 17), (100_000, 17)] {
            assert_eq!(capped(std::iter::repeat_n(answer, given)).len(), kept);
        }
    }

    /// The text of an address is parsed by the standard library, so no query is made.
    #[tokio::test]
    async fn the_system_resolver_returns_the_addresses_it_was_given() {
        for text in ["192.0.2.7", "2001:db8::7"] {
            let answers = SystemResolver.resolve(text).await.expect("a literal");
            assert_eq!(answers, [text.parse::<IpAddr>().expect("an address")]);
        }
    }
}
