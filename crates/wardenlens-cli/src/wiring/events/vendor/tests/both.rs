//! The camera of either vendor, for the tests of what the supervision does the same for both.

use super::*;
use crate::test_support::{baichuan_peer, cgi_peer};

#[derive(Debug, Clone, Copy)]
pub(super) enum Vendor {
    Baichuan,
    Dahua,
}

pub(super) const VENDORS: [Vendor; 2] = [Vendor::Baichuan, Vendor::Dahua];

/// A camera that has read a login and not answered it.
pub(super) enum Asked<S> {
    Baichuan(Peer<S>, baichuan_peer::Request),
    Dahua(cgi_peer::Peer<S>),
}

impl<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin> Asked<S> {
    pub(super) async fn accept(&mut self) {
        match self {
            Self::Baichuan(peer, login) => peer.accept(*login).await,
            Self::Dahua(peer) => peer.accept().await,
        }
    }

    pub(super) async fn refuse(mut self) {
        match &mut self {
            Self::Baichuan(peer, login) => {
                peer.refuse(*login).await;
                assert!(peer.read().await.is_none(), "the source hangs up");
            }
            Self::Dahua(peer) => {
                peer.refuse().await;
                assert!(peer.read().await.is_none(), "the source hangs up");
            }
        }
    }
}

impl Vendor {
    pub(super) fn rig(self, denies: bool) -> Rig {
        match self {
            Self::Baichuan => rig(denies),
            Self::Dahua => dahua::rig(denies),
        }
    }

    /// Unconfirmed logins in a row after which the next one waits (the drivers' own limits, written
    /// out).
    pub(super) fn quick(self) -> usize {
        match self {
            Self::Baichuan => 3,
            Self::Dahua => 2,
        }
    }

    pub(super) async fn first_login<S>(self, wire: S, password: &str) -> Option<Asked<S>>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        match self {
            Self::Baichuan => {
                let mut peer = Peer::new(wire, AES, password);
                let login = peer.login_of(USER, password).await;
                Some(Asked::Baichuan(peer, login))
            }
            Self::Dahua => {
                let mut peer = cgi_peer::Peer::new(wire);
                peer.ask_for_digest().await;
                let logs_in = peer.login_or_close(USER, password).await;
                logs_in.then_some(Asked::Dahua(peer))
            }
        }
    }

    /// The next login of the source. The Dahua driver sends it on a second connection once one
    /// got no answer.
    pub(super) async fn login(self, rig: &mut Rig, password: &str) -> Asked<DuplexStream> {
        let wire = rig.cameras.recv().await.unwrap();
        if let Some(asked) = self.first_login(wire, password).await {
            return asked;
        }
        let mut peer = cgi_peer::Peer::new(rig.cameras.recv().await.unwrap());
        peer.read_login_of(USER, password).await;
        Asked::Dahua(peer)
    }
}
