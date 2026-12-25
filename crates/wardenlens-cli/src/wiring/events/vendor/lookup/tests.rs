use std::future::Future;
use std::pin::pin;
use std::sync::atomic::Ordering;
use std::time::Duration;

use secrecy::SecretString;

use super::*;
use crate::test_support::guarded;
use crate::test_support::held_lookup::held;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("synthetic cause")]
struct Broken;

/// Answers by camera id.
struct ById;

impl BlockingLookup for ById {
    type Error = Broken;

    fn lookup(&self, camera: &CameraId) -> Result<Option<Credential>, Broken> {
        match camera.as_str() {
            "cam-none" => Ok(None),
            "cam-broken" => Err(Broken),
            "cam-panics" => panic!("a lookup that panics (synthetic)"),
            id => Ok(Some(Credential::new(
                id,
                SecretString::from("p".to_owned()),
            ))),
        }
    }
}

async fn ask<L: BlockingLookup>(
    source: &OneAtATime<L>,
    camera: &str,
) -> Result<Option<String>, LookupError<L::Error>> {
    let camera = CameraId::new(camera).unwrap();
    Ok(source.credential(&camera).await?.map(|c| c.user))
}

/// Each way a lookup can end has its own answer, and none keeps the next one out.
#[test]
fn each_end_of_a_lookup_is_named() {
    guarded(true, || async {
        let source = OneAtATime::new(ById);
        for (camera, want) in [
            ("cam-a", Ok(Some("cam-a".to_owned()))),
            ("cam-none", Ok(None)),
            ("cam-broken", Err(LookupError::Failed(Broken))),
            ("cam-panics", Err(LookupError::Ended)),
            ("cam-b", Ok(Some("cam-b".to_owned()))),
        ] {
            assert_eq!(ask(&source, camera).await, want, "{camera}");
        }
        for (error, text) in [
            (LookupError::Failed(Broken), "synthetic cause"),
            (LookupError::Ended, "ended without an answer"),
            (LookupError::Busy, "busy"),
        ] {
            assert!(error.to_string().contains(text), "{error}");
        }
    });
}

/// Neither the lookup that runs nor the ones that wait for their turn wait longer than the bound,
/// all of them at the same time; and the abandoned one still keeps the next out until it ends.
#[test]
fn every_wait_is_bounded_and_an_abandoned_lookup_keeps_its_turn() {
    guarded(true, || async {
        let (lookup, mut holder) = held(ById);
        let source = OneAtATime::new(lookup);
        let mut waits: Vec<_> = (0..8)
            .map(|_| {
                let source = source.clone();
                tokio::spawn(async move { ask(&source, "cam-a").await })
            })
            .collect();
        holder.begun.recv().await.unwrap();
        let last = Duration::from_millis(1);
        tokio::time::advance(LOOKUP_WAIT.checked_sub(last).unwrap()).await;
        for _ in 0..64 {
            tokio::task::yield_now().await;
        }
        assert!(waits.iter().all(|w| !w.is_finished()));
        tokio::time::advance(last).await;
        for wait in waits.drain(..) {
            assert_eq!(wait.await.unwrap(), Err(LookupError::Busy));
        }

        let mut next = pin!(ask(&source, "cam-b"));
        let pending =
            std::future::poll_fn(|cx| std::task::Poll::Ready(next.as_mut().poll(cx).is_pending()));
        assert!(pending.await);
        assert!(holder.begun.try_recv().is_err(), "the first has not ended");
        holder.release.send(()).unwrap();
        holder.release.send(()).unwrap();
        assert_eq!(next.await, Ok(Some("cam-b".to_owned())));
        assert_eq!(holder.most.load(Ordering::SeqCst), 1);
    });
}

/// A vault that another process holds must be reported by the bound, not by the vault.
#[test]
fn the_bound_is_under_the_busy_timeout_of_the_vault() {
    assert!(LOOKUP_WAIT < wardenlens_vault::BUSY_TIMEOUT);
}
