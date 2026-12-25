use std::num::NonZeroU16;
use std::time::Duration;

use secrecy::SecretString;
use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};
use wardenlens_core::camera::{CameraId, Credential, Host};

use super::super::gate::FingerprintKey;
use super::super::hosts::{Hosts, Limits};
use super::*;
use crate::test_support::guarded;

/// A request that is written in pieces, with reads between them that bring nothing, is one request;
/// the first write after an answer begins the next one, here one too many.
#[test]
fn a_request_in_pieces_counts_once() {
    guarded(true, || async {
        let hosts = Hosts::new(FingerprintKey::random().unwrap());
        let guard = hosts.guard(&Host::new("192.0.2.77").unwrap(), NonZeroU16::MIN);
        let limits = Limits {
            quick: 1,
            wait: Duration::from_mins(15),
            metered: true,
        };
        let camera = CameraId::new("cam-a").unwrap();
        let seat = Arc::new(Seat::new(camera, guard, limits));
        seat.take_turn().await;
        let login = Credential::new("u", SecretString::from("p".to_owned()));
        seat.offer(&login).unwrap();
        // One without a credential and one with it may be asked.
        let (inner, mut theirs) = duplex(64);
        let mut ours = MeteredStream {
            inner,
            seat,
            asking: false,
        };
        for request in 0..2 {
            for piece in 0..5 {
                let mut byte = [0];
                let read = tokio::time::timeout(Duration::from_millis(1), ours.read(&mut byte));
                assert!(read.await.is_err(), "nothing has arrived");
                let written = ours.write_all(b"x").await;
                assert!(written.is_ok(), "request {request}, piece {piece}");
            }
            theirs.write_all(b"y").await.unwrap();
            assert_eq!(ours.read_u8().await.unwrap(), b'y');
        }
        assert!(ours.write_all(b"x").await.is_err());
        drop(ours);
        let mut arrived = String::new();
        theirs.read_to_string(&mut arrived).await.unwrap();
        assert_eq!(arrived, "x".repeat(10), "nothing of the third was sent");
    });
}
