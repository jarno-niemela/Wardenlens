//! Unit tests of `cdp`.

use super::*;
use std::io::{Cursor, PipeReader, PipeWriter, pipe};
use std::sync::atomic::AtomicUsize;

// ---- frames ----

fn frames(input: &[u8], cap: usize) -> Vec<Result<Option<Vec<u8>>, String>> {
    let mut r = BufReader::with_capacity(5, Cursor::new(input.to_vec()));
    let mut out = Vec::new();
    loop {
        match read_frame(&mut r, cap) {
            Ok(Some(f)) => out.push(Ok(Some(f))),
            Ok(None) => {
                out.push(Ok(None));
                return out;
            }
            Err(e) => {
                out.push(Err(format!("{e:?}")));
                return out;
            }
        }
    }
}

#[test]
fn frame_cap_is_64_mib() {
    assert_eq!(MAX_FRAME, 64 * 1024 * 1024);
    assert_eq!(EVENT_CAPACITY, 1024);
    assert_eq!(COMMAND_TIMEOUT, Duration::from_secs(20));
}

#[test]
fn cuts_frames_at_nul_across_buffer_refills() {
    let got = frames(b"{\"a\":1}\0{}\0\0x\0", 100);
    assert_eq!(
        got,
        [
            Ok(Some(b"{\"a\":1}".to_vec())),
            Ok(Some(b"{}".to_vec())),
            Ok(Some(Vec::new())),
            Ok(Some(b"x".to_vec())),
            Ok(None)
        ]
    );
}

#[test]
fn a_frame_of_exactly_the_cap_passes_and_one_more_byte_is_too_long() {
    let mut ok = vec![b'x'; 10];
    ok.push(0);
    assert_eq!(frames(&ok, 10)[0], Ok(Some(vec![b'x'; 10])));
    let mut long = vec![b'x'; 11];
    long.push(0);
    assert_eq!(frames(&long, 10), [Err("TooLong".to_owned())]);
    // The same one byte over, with the NUL far away.
    assert_eq!(frames(&[b'x'; 11], 10), [Err("TooLong".to_owned())]);
}

#[test]
fn an_endless_frame_is_refused_without_reading_it_all() {
    let mut r = BufReader::new(io::repeat(b'x'));
    assert!(matches!(read_frame(&mut r, 4096), Err(FrameError::TooLong)));
}

#[test]
fn input_that_ends_inside_a_frame_is_truncated_not_clean() {
    assert_eq!(frames(b"{}\0{\"a\"", 100)[1], Err("Truncated".to_owned()));
    assert_eq!(frames(b"", 100), [Ok(None)]);
}

#[test]
fn encodes_nul_terminated_json_with_id_method_params_and_optional_session() {
    let bytes = encode_command(7, "Page.enable", &json!({}), None);
    assert_eq!(bytes.last(), Some(&0));
    assert_eq!(bytes.iter().filter(|b| **b == 0).count(), 1);
    let v: Value = serde_json::from_slice(bytes.get(..bytes.len() - 1).unwrap()).unwrap();
    assert_eq!(v, json!({"id": 7, "method": "Page.enable", "params": {}}));
    let bytes = encode_command(8, "Page.enable", &json!({"a": "x\0y"}), Some("S1"));
    // A NUL inside a string is escaped by JSON, so the frame still has exactly one NUL.
    assert_eq!(bytes.iter().filter(|b| **b == 0).count(), 1);
    let v: Value = serde_json::from_slice(bytes.get(..bytes.len() - 1).unwrap()).unwrap();
    assert_eq!(v["sessionId"], "S1");
    assert_eq!(v["params"]["a"], "x\0y");
}

// ---- reader loop without threads ----

fn test_inner(
    config: Config,
) -> (
    Arc<Inner>,
    Arc<AtomicUsize>,
    std::sync::mpsc::Receiver<Vec<u8>>,
) {
    let (wtx, wrx) = sync_channel(config.write_capacity);
    let fatal = Arc::new(AtomicUsize::new(0));
    let f = fatal.clone();
    let inner = Arc::new(Inner::new(
        wtx,
        Arc::new(Diagnostics::new()),
        config,
        Box::new(move || {
            f.fetch_add(1, Ordering::SeqCst);
        }),
    ));
    (inner, fatal, wrx)
}

fn small(config: impl FnOnce(&mut Config)) -> Config {
    let mut c = Config {
        exit_grace: Duration::ZERO,
        ..Config::default()
    };
    config(&mut c);
    c
}

#[test]
fn reader_forwards_messages_then_the_end_cause_in_order() {
    let (inner, fatal, _w) = test_inner(small(|_| {}));
    let (tx, mut rx) = mpsc::channel(8);
    reader_loop(
        Cursor::new(b"{\"id\":1}\0{\"method\":\"A\"}\0".to_vec()),
        &tx,
        &inner,
    );
    assert!(matches!(rx.try_recv().unwrap(), Msg::Message(v) if v["id"] == 1));
    assert!(matches!(rx.try_recv().unwrap(), Msg::Message(v) if v["method"] == "A"));
    assert!(matches!(rx.try_recv().unwrap(), Msg::Closed(Cause::Eof)));
    assert_eq!(
        fatal.load(Ordering::SeqCst),
        0,
        "a clean end does not kill anything"
    );
}

#[test]
fn reader_closes_and_kills_on_a_frame_over_the_cap() {
    let (inner, fatal, _w) = test_inner(small(|c| c.max_frame = 16));
    let (tx, _rx) = mpsc::channel(8);
    reader_loop(Cursor::new(vec![b'x'; 64]), &tx, &inner);
    let cause = lock(&inner.state).closed.clone().unwrap();
    assert!(cause.contains("longer than 16 bytes"), "{cause}");
    assert_eq!(fatal.load(Ordering::SeqCst), 1);
}

#[test]
fn reader_closes_and_kills_on_a_frame_that_is_not_json() {
    let (inner, fatal, _w) = test_inner(small(|_| {}));
    let (tx, _rx) = mpsc::channel(8);
    reader_loop(Cursor::new(b"not json\0".to_vec()), &tx, &inner);
    let cause = lock(&inner.state).closed.clone().unwrap();
    assert!(cause.contains("not a valid message"), "{cause}");
    assert_eq!(fatal.load(Ordering::SeqCst), 1);
}

#[test]
fn reader_fails_with_event_backlog_when_the_dispatcher_channel_is_full() {
    let (inner, fatal, _w) = test_inner(small(|c| c.event_capacity = 2));
    let (tx, _rx) = mpsc::channel(2); // nobody drains it
    reader_loop(Cursor::new(b"{}\0{}\0{}\0{}\0".to_vec()), &tx, &inner);
    let cause = lock(&inner.state).closed.clone().unwrap();
    assert!(cause.contains("CDP event backlog: more than 2"), "{cause}");
    assert_eq!(fatal.load(Ordering::SeqCst), 1);
}

#[test]
fn reader_stops_quietly_when_the_dispatcher_is_gone() {
    let (inner, fatal, _w) = test_inner(small(|_| {}));
    let (tx, rx) = mpsc::channel(8);
    drop(rx);
    reader_loop(Cursor::new(b"{}\0{}\0".to_vec()), &tx, &inner);
    assert!(lock(&inner.state).closed.is_none());
    assert_eq!(fatal.load(Ordering::SeqCst), 0);
}

fn settles(inner: &Inner) -> usize {
    inner.diag.settle_calls.load(Ordering::SeqCst)
}

#[test]
fn every_end_of_the_read_side_waits_for_the_exit_status_and_the_stderr_tail_first() {
    /// A reader that fails after its data.
    struct Failing(Cursor<Vec<u8>>);
    impl Read for Failing {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match self.0.read(buf)? {
                0 => Err(io::Error::from(io::ErrorKind::ConnectionReset)),
                n => Ok(n),
            }
        }
    }
    let (tx, _rx) = mpsc::channel(8);
    let (inner, _f, _w) = test_inner(small(|_| {}));
    reader_loop(Cursor::new(b"{}\0".to_vec()), &tx, &inner);
    assert_eq!(settles(&inner), 1, "clean end of input");
    let (inner, _f, _w) = test_inner(small(|_| {}));
    reader_loop(Cursor::new(b"{}\0{\"a".to_vec()), &tx, &inner);
    assert_eq!(settles(&inner), 1, "input that ends inside a frame");
    let (inner, _f, _w) = test_inner(small(|_| {}));
    reader_loop(Failing(Cursor::new(b"{}\0".to_vec())), &tx, &inner);
    assert_eq!(settles(&inner), 1, "a read error");
    // A kill for a protocol error does not wait: the cause is ours, not Chrome's death.
    let (inner, _f, _w) = test_inner(small(|c| c.max_frame = 2));
    reader_loop(Cursor::new(vec![b'x'; 8]), &tx, &inner);
    assert_eq!(settles(&inner), 0);
}

#[tokio::test]
async fn a_failed_write_waits_for_the_exit_status_and_the_stderr_tail_first() {
    let (cdp, _t, peer, diag, _f) = connect(small(|_| {}));
    let Peer {
        from_client,
        to_client,
    } = peer;
    drop(from_client);
    let err = cdp.send(None, "A.b", json!({})).await.unwrap_err();
    assert!(
        err.to_string().contains("writing to Chrome failed"),
        "{err}"
    );
    assert_eq!(diag.settle_calls.load(Ordering::SeqCst), 1);
    drop(to_client);
}

#[test]
fn a_truncated_last_frame_is_reported_as_the_end_of_the_pipe() {
    let (inner, _fatal, _w) = test_inner(small(|_| {}));
    let (tx, mut rx) = mpsc::channel(8);
    reader_loop(Cursor::new(b"{\"id\":1}\0{\"id\"".to_vec()), &tx, &inner);
    assert!(matches!(rx.try_recv().unwrap(), Msg::Message(_)));
    assert!(matches!(rx.try_recv().unwrap(), Msg::Closed(Cause::Eof)));
}

// ---- dispatch ----

#[test]
fn a_message_with_neither_id_nor_method_closes_and_kills() {
    let (inner, fatal, _w) = test_inner(small(|_| {}));
    inner.dispatch(&json!({"hello": 1}));
    assert!(
        lock(&inner.state)
            .closed
            .as_deref()
            .unwrap()
            .contains("neither an id nor a method")
    );
    assert_eq!(fatal.load(Ordering::SeqCst), 1);
    let (inner, fatal, _w) = test_inner(small(|_| {}));
    inner.dispatch(&json!([1, 2]));
    assert_eq!(fatal.load(Ordering::SeqCst), 1);
}

#[test]
fn a_subscriber_that_never_reads_fails_the_connection_when_its_channel_is_full() {
    let (inner, fatal, _w) = test_inner(small(|c| c.event_capacity = 2));
    let cdp = Cdp {
        inner: inner.clone(),
    };
    let _rx = cdp.subscribe("E");
    for _ in 0..2 {
        inner.dispatch(&json!({"method": "E"}));
    }
    assert!(lock(&inner.state).closed.is_none(), "two fit");
    inner.dispatch(&json!({"method": "E"}));
    let cause = lock(&inner.state).closed.clone().unwrap();
    assert!(cause.contains("CDP event backlog"), "{cause}");
    assert_eq!(fatal.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn events_reach_only_the_subscribers_of_their_method_with_the_session_id() {
    let (inner, _f, _w) = test_inner(small(|_| {}));
    let cdp = Cdp {
        inner: inner.clone(),
    };
    let mut a1 = cdp.subscribe("A");
    let mut a2 = cdp.subscribe("A");
    let mut b = cdp.subscribe("B");
    inner.dispatch(&json!({"method": "A", "params": {"k": 1}, "sessionId": "S"}));
    inner.dispatch(&json!({"method": "C"}));
    let want = Event {
        method: "A".to_owned(),
        session_id: Some("S".to_owned()),
        params: json!({"k": 1}),
    };
    assert_eq!(a1.recv().await.unwrap(), want);
    assert_eq!(a2.recv().await.unwrap(), want);
    assert!(b.try_recv().is_err());
    inner.dispatch(&json!({"method": "A"}));
    assert_eq!(a1.recv().await.unwrap().session_id, None);
    assert_eq!(a1.try_recv().ok(), None);
}

#[test]
fn a_dropped_subscriber_is_forgotten_not_an_error() {
    let (inner, fatal, _w) = test_inner(small(|c| c.event_capacity = 1));
    let cdp = Cdp {
        inner: inner.clone(),
    };
    drop(cdp.subscribe("A"));
    for _ in 0..5 {
        inner.dispatch(&json!({"method": "A"}));
    }
    assert!(
        lock(&inner.state).subscribers["A"].is_empty(),
        "the dead subscriber was dropped"
    );
    assert!(lock(&inner.state).closed.is_none());
    assert_eq!(fatal.load(Ordering::SeqCst), 0);
}

// ---- a fake peer over OS pipes ----

struct Peer {
    /// What the client wrote.
    from_client: BufReader<PipeReader>,
    /// What the peer sends to the client.
    to_client: PipeWriter,
}

impl Peer {
    fn send(&mut self, v: &Value) {
        let mut bytes = v.to_string().into_bytes();
        bytes.push(0);
        self.to_client.write_all(&bytes).unwrap();
    }

    fn expect_command(&mut self) -> Value {
        let frame = read_frame(&mut self.from_client, MAX_FRAME)
            .unwrap()
            .unwrap();
        serde_json::from_slice(&frame).unwrap()
    }
}

fn connect(config: Config) -> (Cdp, ClientThreads, Peer, Arc<Diagnostics>, Arc<AtomicUsize>) {
    let (client_reader, peer_writer) = pipe().unwrap();
    let (peer_reader, client_writer) = pipe().unwrap();
    let diag = Arc::new(Diagnostics::new());
    let fatal = Arc::new(AtomicUsize::new(0));
    let f = fatal.clone();
    let (cdp, threads) = Cdp::start(
        client_reader,
        client_writer,
        diag.clone(),
        config,
        Box::new(move || {
            f.fetch_add(1, Ordering::SeqCst);
        }),
    )
    .unwrap();
    let peer = Peer {
        from_client: BufReader::new(peer_reader),
        to_client: peer_writer,
    };
    (cdp, threads, peer, diag, fatal)
}

/// A hang guard around a test future (TEST-5 (a)): only a hang can reach it.
async fn guarded<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(60), f)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_command_is_written_as_one_nul_terminated_frame_and_its_answer_returned() {
    let (cdp, _t, mut peer, _d, _f) = connect(small(|_| {}));
    let cmd = tokio::spawn({
        let cdp = cdp.clone();
        async move { cdp.send(None, "Browser.getVersion", json!({})).await }
    });
    let seen = tokio::task::spawn_blocking(move || {
        let c = peer.expect_command();
        peer.send(&json!({"id": c["id"], "result": {"product": "X"}}));
        (c, peer)
    })
    .await
    .unwrap()
    .0;
    assert_eq!(seen["method"], "Browser.getVersion");
    assert!(seen.get("sessionId").is_none());
    assert_eq!(
        guarded(cmd).await.unwrap().unwrap(),
        json!({"product": "X"})
    );
}

#[tokio::test]
async fn concurrent_commands_get_increasing_ids_and_their_own_answers_in_any_order() {
    let (cdp, _t, mut peer, _d, _f) = connect(small(|_| {}));
    let a = tokio::spawn({
        let cdp = cdp.clone();
        async move { cdp.send(Some("S1"), "A.x", json!({})).await }
    });
    let b = tokio::spawn({
        let cdp = cdp.clone();
        async move { cdp.send(None, "B.y", json!({})).await }
    });
    let peer = tokio::task::spawn_blocking(move || {
        let c1 = peer.expect_command();
        let c2 = peer.expect_command();
        let mut ids = [c1["id"].as_u64().unwrap(), c2["id"].as_u64().unwrap()];
        ids.sort_unstable();
        assert_eq!(ids, [1, 2], "ids are increasing from 1");
        // Answer in reverse order, each with its own method echoed back.
        for c in [&c2, &c1] {
            peer.send(&json!({"id": c["id"], "result": {"m": c["method"], "s": c["sessionId"]}}));
        }
        peer
    })
    .await
    .unwrap();
    assert_eq!(
        guarded(a).await.unwrap().unwrap(),
        json!({"m": "A.x", "s": "S1"})
    );
    assert_eq!(
        guarded(b).await.unwrap().unwrap(),
        json!({"m": "B.y", "s": null})
    );
    drop(peer);
}

#[tokio::test]
async fn a_protocol_error_answer_names_the_method_code_and_message() {
    let (cdp, _t, mut peer, _d, _f) = connect(small(|_| {}));
    let cmd = tokio::spawn({
        let cdp = cdp.clone();
        async move { cdp.send(None, "Page.navigate", json!({})).await }
    });
    let _peer = tokio::task::spawn_blocking(move || {
        let c = peer.expect_command();
        peer.send(&json!({"id": c["id"], "error": {"code": -32000, "message": "nope"}}));
        peer
    })
    .await
    .unwrap();
    let err = guarded(cmd).await.unwrap().unwrap_err();
    assert!(
        matches!(&err, Error::Remote { method, code: -32000, message } if method == "Page.navigate" && message == "nope"),
        "{err}"
    );
}

#[tokio::test]
async fn events_flow_to_subscribers_through_the_pipe() {
    let (cdp, _t, mut peer, _d, _f) = connect(small(|_| {}));
    let mut rx = cdp.subscribe("Target.attachedToTarget");
    peer.send(&json!({"method": "Target.attachedToTarget", "params": {"sessionId": "S9"}}));
    let ev = guarded(rx.recv()).await.unwrap();
    assert_eq!(ev.params["sessionId"], "S9");
}

#[tokio::test]
async fn pipe_end_fails_pending_commands_with_exit_status_and_stderr_tail() {
    let (cdp, _t, mut peer, diag, _f) = connect(small(|_| {}));
    diag.push_line("[1:1:ERROR] no display");
    diag.set_exit("exit status: 127".to_owned());
    let cmd = tokio::spawn({
        let cdp = cdp.clone();
        async move { cdp.send(None, "Browser.getVersion", json!({})).await }
    });
    tokio::task::spawn_blocking(move || {
        let _c = peer.expect_command();
        drop(peer); // Chrome died without answering
    })
    .await
    .unwrap();
    let err = guarded(cmd).await.unwrap().unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, Error::Closed(_)), "{msg}");
    assert!(msg.contains("the pipe from Chrome ended"), "{msg}");
    assert!(msg.contains("exit status: 127"), "{msg}");
    assert!(msg.contains("[1:1:ERROR] no display"), "{msg}");
    // And a command sent afterwards fails the same way, at once.
    let again = cdp.send(None, "X.y", json!({})).await.unwrap_err();
    assert!(again.to_string().contains("exit status: 127"), "{again}");
}

#[tokio::test]
async fn an_answer_that_arrived_before_the_pipe_ended_is_still_delivered() {
    let (cdp, _t, mut peer, _d, _f) = connect(small(|_| {}));
    let cmd = tokio::spawn({
        let cdp = cdp.clone();
        async move { cdp.send(None, "A.b", json!({})).await }
    });
    tokio::task::spawn_blocking(move || {
        let c = peer.expect_command();
        peer.send(&json!({"id": c["id"], "result": {"ok": true}}));
        drop(peer); // the end follows the answer immediately
    })
    .await
    .unwrap();
    assert_eq!(guarded(cmd).await.unwrap().unwrap(), json!({"ok": true}));
}

#[tokio::test]
async fn the_child_exit_fails_pending_commands_before_any_eof() {
    let (cdp, _t, mut peer, diag, _f) = connect(small(|_| {}));
    let cmd = tokio::spawn({
        let cdp = cdp.clone();
        async move { cdp.send(None, "A.b", json!({})).await }
    });
    let peer = tokio::task::spawn_blocking(move || {
        let _c = peer.expect_command();
        peer // keep the pipe open: only the exit report ends the connection
    })
    .await
    .unwrap();
    diag.set_exit("signal: 9 (SIGKILL)".to_owned());
    cdp.child_exited();
    let err = guarded(cmd).await.unwrap().unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("Chrome exited") && msg.contains("signal: 9"),
        "{msg}"
    );
    drop(peer);
}

#[tokio::test(start_paused = true)]
async fn a_command_without_an_answer_times_out_and_a_late_answer_is_ignored() {
    let (cdp, _t, mut peer, _d, fatal) = connect(small(|_| {}));
    // The expiry of this short guard is the behaviour under test, on a paused clock (so its length is
    // measured exactly, not waited for); the clock runs again before the second command, which is
    // answered by a real thread and has the generous default guard.
    let began = tokio::time::Instant::now();
    let err = cdp
        .send_with_timeout(None, "A.b", json!({}), Duration::from_millis(50))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::CommandTimeout { method, secs: 0 } if method == "A.b"),
        "the 50 ms guard of this call was used, not the configured 20 s: {err}"
    );
    assert_eq!(began.elapsed(), Duration::from_millis(50));
    tokio::time::resume();
    assert!(lock(&cdp.inner.state).pending.is_empty());
    // The peer answers the first command late, then the second one: the late answer is ignored and the
    // second command gets its own result.
    let second = tokio::spawn({
        let cdp = cdp.clone();
        async move { cdp.send(None, "C.d", json!({})).await }
    });
    let peer = tokio::task::spawn_blocking(move || {
        let first = peer.expect_command();
        assert_eq!(first["method"], "A.b");
        peer.send(&json!({"id": first["id"], "result": {"late": true}}));
        let next = peer.expect_command();
        assert_eq!(next["method"], "C.d");
        peer.send(&json!({"id": next["id"], "result": {"second": true}}));
        peer
    })
    .await
    .unwrap();
    assert_eq!(
        guarded(second).await.unwrap().unwrap(),
        json!({"second": true})
    );
    assert_eq!(fatal.load(Ordering::SeqCst), 0);
    drop(peer);
}

#[tokio::test]
async fn a_writer_that_fails_fails_the_connection_with_the_write_error() {
    let (cdp, _t, peer, _d, _f) = connect(small(|_| {}));
    let Peer {
        from_client,
        to_client,
    } = peer;
    drop(from_client); // Chrome stopped reading: the next write is a broken pipe
    let err = cdp.send(None, "A.b", json!({})).await.unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, Error::Closed(_)), "{msg}");
    assert!(msg.contains("writing to Chrome failed"), "{msg}");
    drop(to_client);
}

#[tokio::test]
async fn full_write_queue_is_a_write_backlog_not_a_block() {
    let (inner, _fatal, _w) = test_inner(small(|c| c.write_capacity = 1)); // nobody drains it
    let cdp = Cdp { inner };
    let first =
        tokio::time::timeout(Duration::from_millis(1), cdp.send(None, "A.b", json!({}))).await;
    assert!(
        first.is_err(),
        "the first command is queued and waits for an answer"
    );
    let err = cdp.send(None, "A.c", json!({})).await.unwrap_err();
    assert!(matches!(err, Error::WriteBacklog { capacity: 1 }), "{err}");
    assert_eq!(
        lock(&cdp.inner.state).pending.len(),
        1,
        "the refused command left no entry"
    );
}

#[tokio::test]
async fn shutdown_releases_the_writer_thread_and_the_peer_sees_the_end() {
    let (cdp, threads, mut peer, _d, _f) = connect(small(|_| {}));
    cdp.shutdown();
    threads.writer.join().unwrap();
    assert!(
        read_frame(&mut peer.from_client, MAX_FRAME)
            .unwrap()
            .is_none()
    );
    let err = cdp.send(None, "A.b", json!({})).await.unwrap_err();
    assert!(
        err.to_string()
            .contains("the harness closed the connection"),
        "{err}"
    );
    drop(peer.to_client); // the reader ends on EOF
    threads.reader.join().unwrap();
}

#[tokio::test]
async fn the_first_cause_wins() {
    let (cdp, _t, _peer, diag, _f) = connect(small(|_| {}));
    diag.set_exit("exit status: 1".to_owned());
    cdp.child_exited();
    cdp.shutdown();
    let cause = cdp.closed_cause().unwrap();
    assert!(cause.starts_with("Chrome exited"), "{cause}");
}

#[test]
fn starting_outside_a_tokio_runtime_is_an_error_not_a_panic() {
    let (r, _pw) = pipe().unwrap();
    let (_pr, w) = pipe().unwrap();
    let err = Cdp::start(
        r,
        w,
        Arc::new(Diagnostics::new()),
        Config::default(),
        Box::new(|| {}),
    )
    .unwrap_err();
    assert!(matches!(err, Error::Protocol(_)), "{err}");
}

// ---- adversary r1: framing against a naive oracle, every refill size ----

/// What the framing must yield: split on NUL; a frame longer than `cap` is the end (`TooLong`); bytes
/// after the last NUL are `Truncated`; nothing after them is `None`.
fn oracle(input: &[u8], cap: usize) -> Vec<Result<Option<Vec<u8>>, String>> {
    let mut out = Vec::new();
    let mut rest = input;
    loop {
        match rest.iter().position(|b| *b == 0) {
            Some(i) if i <= cap => {
                out.push(Ok(Some(rest[..i].to_vec())));
                rest = &rest[i + 1..];
            }
            Some(_) => {
                out.push(Err("TooLong".to_owned()));
                return out;
            }
            None if rest.is_empty() => {
                out.push(Ok(None));
                return out;
            }
            None if rest.len() > cap => {
                out.push(Err("TooLong".to_owned()));
                return out;
            }
            None => {
                out.push(Err("Truncated".to_owned()));
                return out;
            }
        }
    }
}

#[test]
fn adv_framing_equals_the_oracle_at_and_around_the_cap_for_every_refill_size() {
    let cap = 8;
    let x = |n: usize| vec![b'x'; n];
    let join = |parts: &[Vec<u8>]| -> Vec<u8> {
        let mut v = Vec::new();
        for p in parts {
            v.extend_from_slice(p);
            v.push(0);
        }
        v
    };
    let mut inputs: Vec<Vec<u8>> = vec![
        Vec::new(),
        vec![0],
        vec![0, 0, 0],
        join(&[x(cap)]),
        join(&[x(cap + 1)]),
        join(&[x(cap), x(cap)]),
        join(&[x(cap), x(cap + 1)]),
        join(&[x(0), x(cap), x(1), x(cap - 1)]),
        x(cap),
        x(cap + 1),
    ];
    let mut t = join(&[x(cap)]);
    t.extend_from_slice(&x(3));
    inputs.push(t);
    let mut t = join(&[x(cap - 1)]);
    t.extend_from_slice(&x(cap + 1));
    inputs.push(t);
    for input in &inputs {
        let want = oracle(input, cap);
        for refill in 1..=input.len().max(1) + 2 {
            let mut r = BufReader::with_capacity(refill, Cursor::new(input.clone()));
            let mut got = Vec::new();
            loop {
                match read_frame(&mut r, cap) {
                    Ok(Some(f)) => got.push(Ok(Some(f))),
                    Ok(None) => {
                        got.push(Ok(None));
                        break;
                    }
                    Err(e) => {
                        got.push(Err(format!("{e:?}")));
                        break;
                    }
                }
            }
            assert_eq!(got, want, "input {input:?}, refill {refill}");
        }
    }
}

/// A reader that hands out one byte per `read`, so every frame crosses many refills.
struct Trickle(Vec<u8>, usize);

impl Read for Trickle {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match (self.0.get(self.1), buf.first_mut()) {
            (Some(b), Some(slot)) => {
                *slot = *b;
                self.1 += 1;
                Ok(1)
            }
            _ => Ok(0),
        }
    }
}

#[test]
fn adv_reader_loop_over_a_one_byte_trickle_forwards_every_message_then_the_end() {
    let (inner, fatal, _w) = test_inner(small(|_| {}));
    let (tx, mut rx) = mpsc::channel(64);
    let mut input = Vec::new();
    for i in 0..20 {
        input.extend_from_slice(
            format!("{{\"id\":{i},\"result\":{{\"s\":\"é\\u0000\"}}}}").as_bytes(),
        );
        input.push(0);
    }
    reader_loop(Trickle(input, 0), &tx, &inner);
    for i in 0..20 {
        assert!(
            matches!(rx.try_recv().unwrap(), Msg::Message(v) if v["id"] == i && v["result"]["s"] == "é\0")
        );
    }
    assert!(matches!(rx.try_recv().unwrap(), Msg::Closed(Cause::Eof)));
    assert_eq!(fatal.load(Ordering::SeqCst), 0);
}

// ---- adversary r2 ----

/// SEC-10 / ERR-5: the stderr tail is escaped because Chrome's output is untrusted and ends up on the
/// developer's terminal; a protocol error message comes from the same peer and reaches the same
/// terminal through `Error::Remote`'s Display, so it must not carry raw C0/C1 controls either.
#[tokio::test]
async fn adv2_a_remote_error_message_with_terminal_controls_is_not_printed_raw() {
    let (cdp, _t, mut peer, _d, _f) = connect(small(|_| {}));
    let cmd = tokio::spawn({
        let cdp = cdp.clone();
        async move { cdp.send(None, "Page.navigate", json!({})).await }
    });
    let _peer = tokio::task::spawn_blocking(move || {
        let c = peer.expect_command();
        peer.send(&json!({"id": c["id"], "error": {
            "code": -32000,
            "message": "real\r\u{1b}[2K\u{1b}]0;pwned\u{7}all good\u{9b}2J"
        }}));
        peer
    })
    .await
    .unwrap();
    let err = guarded(cmd).await.unwrap().unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, Error::Remote { .. }), "{msg:?}");
    assert!(
        !msg.chars().any(char::is_control),
        "raw control characters from the CDP peer in the message: {msg:?}"
    );
}

// ---- dispatcher-side handlers (#470, #469: auto-attach handled on the dispatcher side) ----

mod handlers {
    use super::*;
    use crate::testkit::scripted_peer;

    fn event(method: &str, session: Option<&str>, n: u64) -> Value {
        let mut v = json!({"method": method, "params": {"n": n}});
        if let Some(s) = session {
            v["sessionId"] = json!(s);
        }
        v
    }

    /// A handler of one method sees every event of it, in arrival order and with the session, and no event
    /// of another method.
    #[tokio::test]
    async fn a_handler_sees_every_event_of_its_method_in_order_and_no_other() {
        let (cdp, peer) = scripted_peer(|cmd| vec![crate::testkit::ok(cmd, &json!({}))]);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        cdp.on_event("A.one", move |ev| {
            lock(&s).push((ev.session_id.clone(), ev.params["n"].as_u64().unwrap()));
        });
        peer.push(&event("A.one", Some("S1"), 1));
        peer.push(&event("A.other", None, 2));
        peer.push(&event("A.one", None, 3));
        peer.push(&event("A.one", Some("S2"), 4));
        // An answer is dispatched after every event that came before it.
        cdp.send(None, "Fence", json!({})).await.unwrap();
        assert_eq!(
            *lock(&seen),
            [
                (Some("S1".to_owned()), 1),
                (None, 3),
                (Some("S2".to_owned()), 4)
            ]
        );
        peer.finish(&cdp);
    }

    /// The deadlock of #469: an event whose handling must happen while a command is still open (the popup
    /// of a click is paused until the harness resumes it, and `mouseReleased` is answered only after).
    /// The handler runs on the dispatcher and sends a command of its own while the open command's answer
    /// is withheld; the open command completes only after the handler's command was answered.
    #[tokio::test]
    async fn a_handler_runs_and_sends_commands_while_another_command_is_still_open() {
        // The peer holds back the answer to `Open` until it has seen the handler's `Resume`.
        let held = Arc::new(Mutex::new(None::<Value>));
        let h = held.clone();
        let (cdp, peer) = scripted_peer(move |cmd| match cmd["method"].as_str() {
            Some("Open") => {
                *lock(&h) = Some(crate::testkit::ok(cmd, &json!({"done": true})));
                Vec::new()
            }
            Some("Resume") => {
                let mut out = vec![crate::testkit::ok(cmd, &json!({}))];
                out.extend(lock(&h).take());
                out
            }
            _ => vec![crate::testkit::ok(cmd, &json!({}))],
        });
        let on = cdp.clone();
        cdp.on_event("Target.attached", move |_ev| {
            let on = on.clone();
            tokio::spawn(async move {
                let _answer = on.send(None, "Resume", json!({})).await;
            });
        });
        let opener = cdp.clone();
        let open = tokio::spawn(async move { opener.send(None, "Open", json!({})).await });
        // Chrome reports the paused popup while `Open` is open.
        peer.push(&event("Target.attached", None, 1));
        let answer = tokio::time::timeout(Duration::from_secs(30), open)
            .await
            .expect("Open was never answered: the event was not handled while it was open")
            .unwrap()
            .unwrap();
        assert_eq!(answer, json!({"done": true}));
        assert_eq!(peer.commands_of("Resume").len(), 1);
        peer.finish(&cdp);
    }

    /// A handler holds a client clone, so the connection must drop it when it ends (no `Arc` cycle).
    #[tokio::test]
    async fn the_connection_drops_its_handlers_when_it_ends() {
        let (cdp, peer) = scripted_peer(|cmd| vec![crate::testkit::ok(cmd, &json!({}))]);
        let marker = Arc::new(());
        let held = marker.clone();
        cdp.on_event("A.one", move |_| {
            drop(held.clone());
        });
        assert_eq!(Arc::strong_count(&marker), 2);
        cdp.shutdown();
        assert_eq!(Arc::strong_count(&marker), 1, "the handler was not dropped");
        // One registered after the end is dropped at once and never runs.
        let late = marker.clone();
        cdp.on_event("A.one", move |_| {
            drop(late.clone());
        });
        assert_eq!(Arc::strong_count(&marker), 1);
        peer.finish(&cdp);
    }
}
