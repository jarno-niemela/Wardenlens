//! Connecting, the login and what ends the source (note 6, ADR 0012 5.1 and 5.4, ADR 0014).

use std::time::Duration;

use wardenlens_baichuan::{BodyError, CipherError, SessionError, Step};
use wardenlens_core::connection::{ConnectionState, FailureKind};
use wardenlens_core::events::{SignalSource as _, SourceError};
use wardenlens_core::mode::EgressError;
use wardenlens_core::time::MonoMs;

use crate::rig::{
    HOST, NONCE, PASSWORD, Policy, Rig, USER, Vault, advance, long, lost, paused, rig, xml,
};

/// Polls the ended source for a long time: always the same error, never another request.
async fn stays_ended(r: &mut Rig, error: SourceError) {
    let (requests, dials) = (r.requests(), r.dials());
    for _ in 0..200 {
        advance(60_000).await;
        assert_eq!(r.src.next().await, Err(error));
    }
    assert_eq!((r.requests(), r.dials()), (requests, dials));
}

fn ended_with(r: &Rig, kind: FailureKind) {
    assert!(
        matches!(
            r.src.state(),
            ConnectionState::Degraded { last_error_kind, next_retry, .. }
                if last_error_kind == kind && next_retry == MonoMs::from_millis(u64::MAX)
        ),
        "{:?}",
        r.src.state()
    );
}

#[test]
fn the_handshake_sends_the_notes_bytes_and_only_digests() {
    paused(async {
        for level in [0x00, 0x01, 0x02, 0x12] {
            let mut r = rig();
            r.level = level;
            let (_, (camera, login)) = r
                .with_camera(|mut c| async move {
                    let (login, body) = c.until_login().await;
                    c.reply(login, 200).await;
                    let subscribe = c.read(31).await;
                    c.reply(subscribe, 200).await;
                    // One number per request (note 3.3): the nonce request had 0.
                    assert_eq!((login.channel, login.tag.as_parts()), (0, (0, 1)));
                    assert_eq!((subscribe.channel, subscribe.tag.as_parts()), (0, (0, 2)));
                    (c, String::from_utf8(body).unwrap())
                })
                .await;
            // Note 9.1 with channel 0: nonce request asking for level 12, class 14 65.
            assert_eq!(
                camera.received[..20],
                [
                    0xf0, 0xde, 0xbc, 0x0a, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x12, 0xdc, 0x14,
                    0x65
                ]
            );
            // Note 9.3: the digests, computed outside the crate.
            assert!(login.contains("<userName>AE7F0D23E5E5FDEC992D3314E811878</userName>"));
            assert!(login.contains("<password>CE706F51978052652C54E9F3D00C92B</password>"));
            for plain in [USER, PASSWORD] {
                assert!(!login.contains(plain));
                assert!(
                    !camera
                        .received
                        .windows(plain.len())
                        .any(|w| w == plain.as_bytes())
                );
            }
        }
    });
}

/// Which statuses mean "wrong password" is open (note Q4), so every one but 200 is final.
#[test]
fn any_non_200_login_reply_ends_the_source_and_nothing_is_ever_sent_again() {
    paused(async {
        for status in [0, 199, 201, 300, 400, 401, 404, 406, 500, u16::MAX] {
            let mut r = rig();
            let (item, received) = r
                .with_camera(|mut c| async move {
                    let (login, _) = c.until_login().await;
                    let so_far = c.received.len();
                    c.reply(login, status).await;
                    // Closed without another byte: no second login on this connection.
                    c.closed().await;
                    c.received.len() - so_far
                })
                .await;
            assert_eq!(item, Err(SourceError::CredentialsRefused), "{status}");
            assert_eq!(received, 0, "{status}");
            assert_eq!(
                r.src.last_error(),
                Some(&SessionError::LoginRefused(status))
            );
            ended_with(&r, FailureKind::Auth);
            assert_eq!(r.dials(), 1);
            stays_ended(&mut r, SourceError::CredentialsRefused).await;
        }
    });
}

#[test]
fn a_refusal_on_a_reconnect_ends_the_source_too() {
    paused(async {
        let mut r = rig();
        drop(r.connect().await);
        assert_eq!(r.item().await, lost(r.now()));
        let (item, ()) = r
            .with_camera(|mut c| async move {
                let (login, _) = c.until_login().await;
                c.reply(login, 401).await;
            })
            .await;
        assert_eq!(item, Err(SourceError::CredentialsRefused));
        assert_eq!(r.dials(), 2);
        stays_ended(&mut r, SourceError::CredentialsRefused).await;
    });
}

#[test]
fn an_egress_denial_ends_the_source_without_a_dial() {
    paused(async {
        for policy in [Policy::DenyMode, Policy::DenyAddress] {
            let mut r = rig();
            r.set_policy(policy);
            assert_eq!(r.src.next().await, Err(SourceError::EgressDenied));
            ended_with(&r, FailureKind::Denied);
            assert!(matches!(
                r.src.last_error(),
                Some(SessionError::Egress(
                    EgressError::Denied { .. } | EgressError::DeniedAddress { .. }
                ))
            ));
            assert_eq!((r.requests(), r.dials()), (1, 0));
            // Not even when the policy changes: the owner restarts the source.
            r.set_policy(Policy::Dial);
            stays_ended(&mut r, SourceError::EgressDenied).await;
        }
    });
}

#[test]
fn a_reconnect_asks_the_connector_again_and_a_lowered_mode_ends_the_source() {
    paused(async {
        let mut r = rig();
        let camera = r.connect().await;
        r.set_policy(Policy::DenyMode);
        drop(camera);
        assert_eq!(r.item().await, lost(r.now()));
        assert_eq!(r.src.next().await, Err(SourceError::EgressDenied));
        assert_eq!((r.requests(), r.dials()), (2, 1));
    });
}

#[test]
fn an_unreachable_camera_is_retried_with_growing_backoff_up_to_thirty_seconds() {
    paused(async {
        let mut r = rig();
        r.set_policy(Policy::Unreachable);
        let mut seen = Vec::new();
        // Jitter 0 gives the base first, then three quarters of 4, 8, 16, 30, 30 s.
        for _ in 0..6 {
            let before = r.time.ms();
            let _ = tokio::time::timeout(Duration::from_millis(1), r.src.next()).await;
            let ConnectionState::Backoff { until, .. } = r.src.state() else {
                panic!("{:?}", r.src.state())
            };
            seen.push(until.as_millis() - before);
            assert!(matches!(
                r.src.last_error(),
                Some(SessionError::Egress(EgressError::Unreachable { .. }))
            ));
            advance(until.as_millis() - r.time.ms()).await;
        }
        assert_eq!(seen, [2_000, 3_000, 6_000, 12_000, 22_500, 22_500]);
        assert_eq!(r.dials(), 0);
    });
}

#[test]
fn a_connect_that_hangs_times_out_after_three_seconds() {
    paused(async {
        let mut r = rig();
        r.set_policy(Policy::Hang);
        let _ = tokio::time::timeout(Duration::from_millis(3_001), r.src.next()).await;
        assert_eq!(
            r.src.last_error(),
            Some(&SessionError::Timeout(Step::Connect))
        );
        let ConnectionState::Backoff { until, .. } = r.src.state() else {
            panic!("{:?}", r.src.state())
        };
        assert_eq!(until.as_millis(), 3_000 + 2_000);
    });
}

#[test]
fn without_a_credential_nothing_is_dialled_until_there_is_one() {
    paused(async {
        for (vault, error) in [
            (Vault::Empty, SessionError::NoCredential),
            (Vault::Broken, SessionError::CredentialUnavailable),
        ] {
            let mut r = rig();
            *r.vault.lock().unwrap() = vault;
            let _ = tokio::time::timeout(Duration::from_secs(100), r.src.next()).await;
            assert_eq!(r.src.last_error(), Some(&error));
            assert_eq!(r.requests(), 0);
            *r.vault.lock().unwrap() = Vault::Has;
            r.connect().await;
        }
    });
}

#[test]
fn a_level_below_aes_is_accepted_counted_and_exposed() {
    paused(async {
        for (level, downgrade) in [(0x00, 1), (0x01, 1), (0x02, 0), (0x12, 0)] {
            let mut r = rig();
            r.level = level;
            r.connect().await;
            let e = r.src.encryption().unwrap();
            assert_eq!((e.requested, e.received), (0x12, level));
            assert_eq!(e.is_downgrade(), downgrade == 1, "{level:#x}");
            assert_eq!(r.src.counters().downgraded_logins, downgrade, "{level:#x}");
        }
    });
}

#[test]
fn an_unknown_level_is_refused_before_any_digest_leaves() {
    paused(async {
        for level in [0x03, 0x04, 0x11, 0x13, 0xff] {
            let mut r = rig();
            r.level = level;
            let dialled = r.with_refused_nonce(NONCE).await;
            assert_eq!(dialled, Some(20), "only the nonce request was sent");
            assert_eq!(
                r.src.last_error(),
                Some(&SessionError::Cipher(CipherError::UnsupportedLevel(level)))
            );
            assert_eq!(r.src.encryption().unwrap().received, level);
            assert_eq!(r.src.counters().downgraded_logins, 0);
            assert!(matches!(r.src.state(), ConnectionState::Backoff { .. }));
        }
    });
}

#[test]
fn a_bad_nonce_is_refused_before_any_digest_leaves() {
    paused(async {
        let mut r = rig();
        let sent = r.with_refused_nonce(&"N".repeat(65)).await;
        assert_eq!(sent, Some(20));
        assert_eq!(
            r.src.last_error(),
            Some(&SessionError::Body(BodyError::InvalidNonce))
        );
    });
}

impl Rig {
    /// Answers the nonce request with `nonce`, expects a close, and returns the bytes received.
    async fn with_refused_nonce(&mut self, nonce: &str) -> Option<usize> {
        let nonce = nonce.to_owned();
        self.refused(|mut c| async move {
            let request = c.read(1).await;
            let reply = c.nonce_frame(request, &nonce);
            c.send(&reply).await;
            c.closed().await;
            c.received.len()
        })
        .await
    }

    /// Runs a script that ends in a failed attempt; the source then waits in its backoff.
    async fn refused<T, F: std::future::Future<Output = T>>(
        &mut self,
        script: impl FnOnce(crate::rig::Camera) -> F,
    ) -> Option<T> {
        let mut out = None;
        let both = self.with_camera(|c| async {
            out = Some(script(c).await);
        });
        // The backoff is at least 2 s; the source has yielded nothing by then.
        assert!(
            tokio::time::timeout(Duration::from_millis(1_999), both)
                .await
                .is_err()
        );
        assert!(out.is_some(), "the script did not finish");
        out
    }
}

#[test]
fn a_legacy_reply_to_the_nonce_request_is_a_protocol_failure_not_a_refusal() {
    paused(async {
        // Nothing secret was sent yet, so no status here can be about the credential.
        for status in [200, 400, 401] {
            let mut r = rig();
            r.refused(|mut c| async move {
                let request = c.read(1).await;
                let body = xml("<DeviceInfo/>");
                let reply = c.frame(
                    long(1, status, request.channel, request.tag, body.len()),
                    &body,
                );
                c.send(&reply).await;
                c.closed().await;
            })
            .await;
            assert_eq!(
                r.src.last_error(),
                Some(&SessionError::UnexpectedReply(1)),
                "{status}"
            );
        }
    });
}

#[test]
fn a_nonce_reply_of_the_request_class_is_refused() {
    paused(async {
        let mut r = rig();
        r.refused(|mut c| async move {
            let request = c.read(1).await;
            let mut reply = c.nonce_frame(request, NONCE);
            // Class 14 65, the client's own (note 3.2).
            reply[19] = 0x65;
            c.send(&reply).await;
            c.closed().await;
        })
        .await;
        assert_eq!(r.src.last_error(), Some(&SessionError::UnexpectedReply(1)));
    });
}

#[test]
fn a_login_answered_with_a_short_header_is_not_accepted() {
    paused(async {
        let mut r = rig();
        let (item, ()) = r
            .with_camera(|mut c| async move {
                let (login, _) = c.until_login().await;
                let reply = c.nonce_frame(login, NONCE);
                c.send(&reply).await;
                c.closed().await;
            })
            .await;
        // It is an answer and no 200, so it is final: the error names no invented status.
        assert_eq!(item, Err(SourceError::CredentialsRefused));
        assert_eq!(r.src.last_error(), Some(&SessionError::LoginNotAccepted));
        ended_with(&r, FailureKind::Auth);
        assert_eq!(r.dials(), 1);
        stays_ended(&mut r, SourceError::CredentialsRefused).await;
    });
}

#[test]
fn a_refused_subscription_is_retried_because_the_login_was_accepted() {
    paused(async {
        let mut r = rig();
        r.refused(|mut c| async move {
            let subscribe = c.until_subscribe().await;
            c.reply(subscribe, 400).await;
            c.closed().await;
        })
        .await;
        assert_eq!(
            r.src.last_error(),
            Some(&SessionError::Rejected {
                message: 31,
                status: 400
            })
        );
        r.connect().await;
    });
}

/// They are skipped as long as a 200 follows; without one the refusals among them are final.
#[test]
fn replies_that_do_not_echo_the_request_are_skipped_and_counted() {
    paused(async {
        let mut r = rig();
        let (item, ()) = r
            .with_camera(|mut c| async move {
                let (login, _) = c.until_login().await;
                c.send(&long(37, 402, login.channel, login.tag, 0).to_bytes())
                    .await;
                c.send(&long(1, 401, 7, login.tag, 0).to_bytes()).await;
            })
            .await;
        assert_eq!(item, Err(SourceError::CredentialsRefused));
        assert_eq!(r.src.last_error(), Some(&SessionError::LoginRefused(401)));
        assert_eq!(r.src.counters().unexpected_messages, 2);
        stays_ended(&mut r, SourceError::CredentialsRefused).await;

        let mut r = rig();
        let (item, _camera) = r
            .with_camera(|mut c| async move {
                let (login, _) = c.until_login().await;
                // A refusal for another number, another channel and another message.
                for stray in [
                    long(
                        1,
                        401,
                        login.channel,
                        wardenlens_baichuan::Tag([9, 9, 9]),
                        0,
                    ),
                    long(1, 401, 7, login.tag, 0),
                    long(37, 401, login.channel, login.tag, 0),
                    long(33, 200, 0, login.tag, 0),
                ] {
                    c.send(&stray.to_bytes()).await;
                }
                c.reply(login, 200).await;
                let subscribe = c.read(31).await;
                c.reply(login, 401).await;
                c.reply(subscribe, 200).await;
                c
            })
            .await;
        assert!(item.is_ok(), "{item:?}");
        assert_eq!(r.src.counters().unexpected_messages, 5);
    });
}

#[test]
fn each_reply_has_ten_seconds() {
    paused(async {
        for (step, want) in [Step::NonceReply, Step::LoginReply, Step::SubscribeReply]
            .into_iter()
            .enumerate()
        {
            let mut r = rig();
            let both = r.with_camera(|mut c| async move {
                match want {
                    Step::NonceReply => drop(c.read(1).await),
                    Step::LoginReply => drop(c.until_login().await),
                    _ => drop(c.until_subscribe().await),
                }
                c.closed().await;
            });
            // 10 s, then the backoff of 2 s: still nothing yielded at 11 s.
            assert!(
                tokio::time::timeout(Duration::from_secs(11), both)
                    .await
                    .is_err()
            );
            assert_eq!(
                r.src.last_error(),
                Some(&SessionError::Timeout(want)),
                "{step}"
            );
            let ConnectionState::Backoff { until, .. } = r.src.state() else {
                panic!("{:?}", r.src.state())
            };
            assert_eq!(until.as_millis(), 12_000);
        }
    });
}

#[test]
fn debug_and_errors_show_no_address_port_or_secret() {
    paused(async {
        let mut r = rig();
        r.connect().await;
        let live = format!("{:?} {:?}", r.src, crate::rig::target());
        assert!(live.contains("cam-a"));
        r.set_policy(Policy::DenyAddress);
        assert_eq!(r.item().await, lost(r.now()));
        let _ = r.src.next().await;
        let error = r.src.last_error().unwrap();
        let text = format!("{live} {error} {error:?} {:?}", r.src);
        for secret in [HOST, "9000", USER, PASSWORD, NONCE, "4E60D5E7675CE35E"] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
        assert!(!format!("{error}").contains("cam-a"));
        let broken = SessionError::CredentialUnavailable;
        assert!(!format!("{broken} {broken:?}").contains("vault text"));
    });
}
