//! The vendor drivers this build has, as [`VendorEvents`] runs them: how each is built and what it
//! counts.

use tokio::io::{AsyncRead, AsyncWrite};
use wardenlens_baichuan::BaichuanSource;
use wardenlens_core::camera::CredentialSource;
use wardenlens_core::connection::JitterSource;
use wardenlens_core::mode::Connector;
use wardenlens_core::time::{Clock, DurationMs, MonotonicClock};
use wardenlens_dahua::DahuaSource;

use super::gate::Gate;
use super::{Build, FailureJitter, Recipe, Seen, VendorDriver, VendorEvents};

/// The Baichuan source of one camera (ADR 0012 5.1).
pub(crate) type BaichuanEvents<C, K, W, M> =
    VendorEvents<Recipe<wardenlens_baichuan::Target, C, K, W, M>>;

/// The Dahua CGI source of one camera (ADR 0012 5.2).
pub(crate) type DahuaEvents<C, K, W, M> =
    VendorEvents<Recipe<wardenlens_dahua::Target, C, K, W, M>>;

impl<C, K, W, M> Build for Recipe<wardenlens_baichuan::Target, C, K, W, M>
where
    C: Connector + Clone + Send + Sync,
    C::Stream: AsyncRead + AsyncWrite + Unpin,
    K: CredentialSource + Send + Sync,
    W: Clock + Clone + Send + Sync,
    M: MonotonicClock + Clone + Send + Sync,
{
    type Driver = BaichuanSource<C, Gate<K>, W, M, FailureJitter>;

    fn build(&self, jitter: FailureJitter) -> Self::Driver {
        BaichuanSource::new(
            self.target.clone(),
            self.connector.clone(),
            self.gate.clone(),
            self.wall.clone(),
            self.mono.clone(),
            jitter,
        )
    }

    fn refuse(&self) {
        self.gate.refuse();
    }

    fn accept(&self) {
        self.gate.accept();
    }
}

impl<C, K, W, M, J> VendorDriver for BaichuanSource<C, K, W, M, J>
where
    C: Connector + Send + Sync,
    C::Stream: AsyncRead + AsyncWrite + Unpin,
    K: CredentialSource + Send + Sync,
    W: Clock + Send + Sync,
    M: MonotonicClock + Send + Sync,
    J: JitterSource + Send,
{
    const QUICK_LOGINS: u32 = wardenlens_baichuan::MAX_QUICK_UNCONFIRMED_LOGINS;
    const LOGIN_WAIT: DurationMs = wardenlens_baichuan::UNCONFIRMED_LOGIN_WAIT;

    fn seen(&self) -> Seen {
        let counters = self.counters();
        Seen {
            downgraded: counters.downgraded_logins,
            unconfirmed: self.unconfirmed_logins(),
            other_channels: None,
        }
    }

    /// Sends the logout.
    async fn hang_up(&mut self) {
        self.close().await;
    }
}

impl<C, K, W, M> Build for Recipe<wardenlens_dahua::Target, C, K, W, M>
where
    C: Connector + Clone + Send + Sync,
    C::Stream: AsyncRead + AsyncWrite + Unpin,
    K: CredentialSource + Send + Sync,
    W: Clock + Clone + Send + Sync,
    M: MonotonicClock + Clone + Send + Sync,
{
    type Driver = DahuaSource<C, Gate<K>, W, M, FailureJitter>;

    fn build(&self, jitter: FailureJitter) -> Self::Driver {
        DahuaSource::new(
            self.target.clone(),
            self.connector.clone(),
            self.gate.clone(),
            self.wall.clone(),
            self.mono.clone(),
            jitter,
        )
    }

    fn refuse(&self) {
        self.gate.refuse();
    }

    fn accept(&self) {
        self.gate.accept();
    }
}

impl<C, K, W, M, J> VendorDriver for DahuaSource<C, K, W, M, J>
where
    C: Connector + Send + Sync,
    C::Stream: AsyncRead + AsyncWrite + Unpin,
    K: CredentialSource + Send + Sync,
    W: Clock + Send + Sync,
    M: MonotonicClock + Send + Sync,
    J: JitterSource + Send,
{
    const QUICK_LOGINS: u32 = wardenlens_dahua::MAX_QUICK_UNCONFIRMED_LOGINS;
    const LOGIN_WAIT: DurationMs = wardenlens_dahua::UNCONFIRMED_LOGIN_WAIT;

    fn seen(&self) -> Seen {
        let counters = self.counters();
        Seen {
            // The protocol has no such choice.
            downgraded: 0,
            unconfirmed: self.unconfirmed_logins(),
            other_channels: Some(counters.other_channel_events),
        }
    }

    /// The protocol has no farewell: the connection is closed.
    async fn hang_up(&mut self) {
        self.close();
    }
}
