//! The one crypto provider (ADR 0016 sections 1 and 2): `aws_lc_rs` with an explicit key-exchange group list.

use std::sync::Arc;

use rustls::crypto::CryptoProvider;
use rustls::crypto::aws_lc_rs::{self, kx_group};

/// The shared provider: the `aws_lc_rs` default with `kx_groups` replaced by the policy list of ADR 0016 section 2
/// (the hybrid first, then `X25519`, `secp256r1`, `secp384r1`). The order is set explicitly because the provider's own
/// default order differs between rustls 0.23.46 and 0.23.48 (ADR 0016 measurement M3). For a rustls server the list
/// decides membership only (the client's order wins); for a client it is the offer.
pub(crate) fn provider() -> Arc<CryptoProvider> {
    let mut provider = aws_lc_rs::default_provider();
    provider.kx_groups = vec![
        kx_group::X25519MLKEM768,
        kx_group::X25519,
        kx_group::SECP256R1,
        kx_group::SECP384R1,
    ];
    Arc::new(provider)
}

#[cfg(test)]
mod tests {
    use rustls::NamedGroup;

    use super::provider;
    use crate::KxGroup;

    /// ADR 0016 section 2 table, written out independently of the implementation: a reordering, a dropped group or an
    /// added group (the pure MLKEM768, the P-256 hybrid) fails. The provider default is not this order at rustls 0.23.48.
    const EXPECTED: [NamedGroup; 4] = [
        NamedGroup::X25519MLKEM768,
        NamedGroup::X25519,
        NamedGroup::secp256r1,
        NamedGroup::secp384r1,
    ];

    #[test]
    fn kx_groups_are_exactly_the_adr_list_in_order() {
        let names: Vec<NamedGroup> = provider().kx_groups.iter().map(|g| g.name()).collect();
        assert_eq!(names, EXPECTED);
    }

    #[test]
    fn policy_enum_matches_the_provider_list() {
        let from_provider: Vec<KxGroup> = provider()
            .kx_groups
            .iter()
            .map(|g| KxGroup::from_named(g.name()))
            .collect();
        assert_eq!(from_provider, KxGroup::POLICY);
    }

    #[test]
    fn the_hybrid_is_the_only_post_quantum_group_and_comes_first() {
        let pq: Vec<KxGroup> = KxGroup::POLICY
            .into_iter()
            .filter(|g| g.is_post_quantum())
            .collect();
        assert_eq!(pq, [KxGroup::X25519Mlkem768]);
        assert_eq!(KxGroup::POLICY.first(), Some(&KxGroup::X25519Mlkem768));
    }

    #[test]
    fn unknown_group_codes_are_reported_not_collapsed() {
        assert_eq!(
            KxGroup::from_named(NamedGroup::MLKEM768),
            KxGroup::Other(0x0201)
        );
    }
}
