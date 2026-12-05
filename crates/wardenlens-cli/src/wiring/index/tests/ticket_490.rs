//! The event socket's re-validation against the **real** `IndexCell` (#490, ADR 0007 section 9 and
//! W1): the same router, accept loop and index adapter the service runs, a hand-written WebSocket
//! client over loopback TCP, tokio's paused clock for every tick and timeout, and a stall made by
//! holding the index lock (the closure's lock wait spins on tiny real sleeps that do not move the
//! injected clock, so a wedged lookup stays wedged until the test releases the lock).
//!
//! Re-validation reads through the **authenticated** share of the 16 lookup permits: an
//! unauthenticated flood (12 at most) cannot fail a period, and every blocking lookup of the
//! service, a re-validation's included, holds one of the 16 until its closure returns.

use std::sync::atomic::AtomicBool;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::Instant;
use wardenlens_api::{EventSocketSettings, ShutdownSignal, with_event_socket};

use super::*;

/// The injected lock clock on tokio's paused clock: a lock wait on a blocking thread then ends at
/// its 2 s deadline when the test moves the virtual time, as it does on the real clock.
struct VirtualClock(Instant);

impl MonotonicClock for VirtualClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

/// A fixture whose lock deadline follows the paused clock (the lock wait itself spins on tiny real
/// sleeps).
fn virtual_fixture() -> Fixture {
    let fx = Fixture::new(spin);
    let dir = tempfile::tempdir().unwrap();
    let mut raw = open_index(dir.path());
    raw.insert_token(&NewToken {
        id: *fx.token.id(),
        digest: fx.token.secret().digest(),
        name: TokenName::new("test").unwrap(),
        created_at: UnixMs::new(1_700_000_000_000).unwrap(),
        role: wardenlens_core::user::Role::Viewer,
    })
    .unwrap();
    let clock: Arc<dyn MonotonicClock> = Arc::new(VirtualClock(Instant::now()));
    let (index, background) = with_timing(raw, clock, Arc::new(SpinSleeper));
    Fixture {
        _dir: dir,
        index,
        background,
        ..fx
    }
}

const KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";

fn router(fx: &Fixture) -> axum::Router {
    let router = wardenlens_api::router(
        Arc::new(fx.index.clone()),
        Directory::new(Vec::new()),
        Links::default(),
        NoStorage,
        fx.index.clone(),
        NoFiles,
    );
    let settings = EventSocketSettings::new(
        16,
        16,
        ShutdownSignal::never(),
        Arc::new(crate::wiring::SystemClock),
    );
    with_event_socket(router, settings)
}

/// Limits that never fire on the paused clock (a stall of minutes must not read as an idle peer).
fn quiet_limits() -> HttpLimits {
    let hours = Duration::from_secs(36_000);
    HttpLimits {
        max_connections: 256,
        header_read_timeout: hours,
        write_stall: hours,
        h2_idle: hours,
        asset_deadline: hours,
        grace: Duration::from_secs(5),
        http2: false,
    }
}

async fn serve_quiet(router: axum::Router) -> Served {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = CancelToken::new();
    let task = tokio::spawn(crate::wiring::http::serve(
        listener,
        router,
        quiet_limits(),
        ConnectionStats::default(),
        stop.clone(),
    ));
    Served { addr, stop, task }
}

/// One masked client frame (a pong).
fn masked(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mask = [0x12, 0x34, 0x56, 0x78];
    let mut f = vec![0x80 | opcode, 0x80 | u8::try_from(payload.len()).unwrap()];
    f.extend_from_slice(&mask);
    f.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    f
}

/// The status of a request, its head read to the blank line, and the bytes after it.
async fn read_head(io: &mut TcpStream) -> (u16, Vec<u8>) {
    let mut buf = Vec::new();
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..end]).into_owned();
            let status = head.split(' ').nth(1).unwrap().parse().unwrap();
            return (status, buf[end + 4..].to_vec());
        }
        let mut chunk = [0_u8; 1024];
        let n = io.read(&mut chunk).await.unwrap();
        assert!(n > 0, "closed before a reply head");
        buf.extend_from_slice(&chunk[..n]);
    }
}

/// An upgrade attempt: the status, and the connection with what followed the head.
async fn upgrade(addr: std::net::SocketAddr, secret: &str) -> (u16, TcpStream, Vec<u8>) {
    let mut io = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "GET /api/v1/events/ws HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {secret}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {KEY}\r\n\r\n"
    );
    io.write_all(req.as_bytes()).await.unwrap();
    let (status, rest) = read_head(&mut io).await;
    (status, io, rest)
}

/// A plain request that is read to its status line.
async fn status_of(addr: std::net::SocketAddr, path: &str, secret: &str) -> u16 {
    let mut io = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {secret}\r\nConnection: close\r\n\r\n"
    );
    io.write_all(req.as_bytes()).await.unwrap();
    read_head(&mut io).await.0
}

/// Reads server frames, answers pings, and returns the close code with the instant it arrived.
fn pump(mut io: TcpStream, mut buf: Vec<u8>) -> JoinHandle<Option<(u16, Instant)>> {
    tokio::spawn(async move {
        loop {
            while buf.len() >= 2 {
                let (op, len, head) = match buf[1] & 0x7f {
                    126 if buf.len() >= 4 => (
                        buf[0] & 0x0f,
                        usize::from(u16::from_be_bytes([buf[2], buf[3]])),
                        4,
                    ),
                    126 | 127 => break,
                    n => (buf[0] & 0x0f, usize::from(n), 2),
                };
                if buf.len() < head + len {
                    break;
                }
                let payload = buf[head..head + len].to_vec();
                buf.drain(..head + len);
                match op {
                    9 => io.write_all(&masked(10, &payload)).await.ok()?,
                    8 => {
                        let at = Instant::now();
                        let code = u16::from_be_bytes([payload[0], payload[1]]);
                        io.write_all(&masked(8, &payload[..2])).await.ok();
                        return Some((code, at));
                    }
                    _ => {}
                }
            }
            let mut chunk = [0_u8; 4096];
            let n = io.read(&mut chunk).await.ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
    })
}

/// Moves the paused clock half a second and gives the tasks turns, the I/O driver included.
async fn half_second() {
    tokio::time::advance(Duration::from_millis(500)).await;
    for _ in 0..30 {
        tokio::task::yield_now().await;
    }
}

/// Waits for a condition that a blocking closure makes true: tokio's paused clock does not move
/// while a blocking closure runs, and nothing wakes the runtime when an unawaited one returns, so
/// the wait moves the clock itself. A hang guard of 10,000 steps.
async fn settle_until(what: &str, mut cond: impl FnMut() -> bool) {
    for _ in 0..10_000 {
        if cond() {
            return;
        }
        half_second().await;
    }
    panic!("hang guard: {what}");
}

impl Gauge {
    fn started(&self) -> usize {
        self.total.load(Ordering::SeqCst)
    }
}

/// A pre-auth flood alone (the 12 unauthenticated permits held for as long as it likes) does not
/// fail one re-validation period: the socket's lookups use the authenticated share, so it is
/// still open after many more than three periods, and every period looked the token up.
#[tokio::test(start_paused = true)]
async fn a_preauth_flood_alone_does_not_fail_an_open_sockets_periods() {
    let fx = Fixture::new(spin);
    let served = serve_quiet(router(&fx)).await;
    let secret = fx.token.expose();
    let (status, io, rest) = upgrade(served.addr, &secret).await;
    assert_eq!(status, 101);
    let socket = pump(io, rest);
    let pre = fx.index.cell.preauth_permits();
    let flood: Vec<_> = (0..ADR_PREAUTH_PERMITS)
        .map(|_| Arc::clone(&pre).try_acquire_owned().unwrap())
        .collect();
    let before = fx.index.cell.outstanding().started();
    tokio::time::sleep(Duration::from_secs(400)).await;
    assert!(!socket.is_finished(), "a period failed behind the flood");
    // 13 periods in 400 s, each a lookup that ran (none was refused for want of a permit).
    until("every period's lookup ran", || {
        fx.index.cell.outstanding().started() - before >= 13
    })
    .await;
    drop(flood);
    socket.abort();
    served.stop().await;
}

/// W1 through the real adapter: sixteen sockets, a stall right after each socket's successful
/// check, and a flood of upgrade and REST attempts for as long as it lasts. Per socket,
/// relative to its own last successful check `L`, the `1011` lands in `[L + 90, L + 95]` s; the
/// service's outstanding blocking lookups never exceed the 16 permits; a socket is never held for
/// its lookup; and, once the stall is released, the count falls to 0 and every permit is back.
#[tokio::test(start_paused = true)]
async fn a_stall_closes_every_socket_1011_in_its_window_and_the_lookups_stay_within_16() {
    let fx = virtual_fixture();
    let served = serve_quiet(router(&fx)).await;
    let secret = fx.token.expose();
    let mut starts = Vec::new();
    let mut sockets = Vec::new();
    for _ in 0..16 {
        starts.push(Instant::now());
        let (status, io, rest) = upgrade(served.addr, &secret).await;
        assert_eq!(status, 101);
        sockets.push(pump(io, rest));
    }
    // Every socket's first check (at its L + 30 s) has run and returned: 16 upgrades + 16 checks.
    tokio::time::sleep(Duration::from_secs(31)).await;
    until("the first check of every socket", || {
        fx.index.cell.outstanding().started() >= 32 && fx.outstanding() == 0
    })
    .await;
    assert!(sockets.iter().all(|s| !s.is_finished()));
    // The stall begins right after the successful checks.
    let held = fx.index.lock_background();
    let stop = Arc::new(AtomicBool::new(false));
    let flood: Vec<_> = (0..24)
        .map(|i| {
            let (addr, secret, stop) = (served.addr, secret.clone(), Arc::clone(&stop));
            tokio::spawn(async move {
                while !stop.load(Ordering::SeqCst) {
                    let status = if i % 2 == 0 {
                        upgrade(addr, &secret).await.0
                    } else {
                        status_of(addr, "/api/v1/recordings?camera=cam-a", &secret).await
                    };
                    // Never answered from the index while it is wedged: a refusal, not a hang.
                    assert!(matches!(status, 503 | 429), "status {status}");
                    // Paced on the virtual clock, so the runtime is idle between attempts and time moves.
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            })
        })
        .collect();
    // While a blocking closure is outstanding tokio does not auto-advance its paused clock, so
    // the test moves it: half a second at a time, with the tasks given turns in between, until
    // every socket has closed (a hang guard of 400 virtual seconds).
    let mut waited = Duration::ZERO;
    while !sockets.iter().all(JoinHandle::is_finished) {
        assert!(
            waited < Duration::from_secs(400),
            "a socket was held open for its stalled lookup"
        );
        half_second().await;
        waited += Duration::from_millis(500);
    }
    stop.store(true, Ordering::SeqCst);
    while !flood.iter().all(JoinHandle::is_finished) {
        half_second().await;
    }
    for f in flood {
        f.await.unwrap();
    }
    let mut closes = Vec::new();
    for socket in sockets {
        closes.push(
            socket
                .await
                .unwrap()
                .expect("dropped without a close frame"),
        );
    }
    for (i, ((code, at), start)) in closes.iter().zip(&starts).enumerate() {
        // L is the first check's tick (the upgrade began at `start`; its lookup is instant on the
        // paused clock). The close is observed at the 500 ms steps the test moves the clock in, so
        // the upper bound has one step of slack; the lower bound is exact.
        let l = *start + Duration::from_secs(30);
        let after = at.duration_since(l);
        assert_eq!(*code, 1011, "socket {i}");
        assert!(
            after >= Duration::from_secs(90)
                && after <= Duration::from_secs(95) + Duration::from_millis(500),
            "socket {i} closed at L + {after:?}"
        );
    }
    let peak = fx.peak();
    assert!(
        (1..=ADR_PERMITS).contains(&peak),
        "outstanding lookups peaked at {peak}"
    );
    // Release the stall: the count falls to 0 and every permit comes back.
    drop(held);
    settle_until("the count falls to 0", || fx.outstanding() == 0).await;
    settle_until("every permit is back", || fx.free_permits() == ADR_PERMITS).await;
    served.stop().await;
}

/// The two lookups of a re-validation, with the 12 unauthenticated permits held: the token and the
/// session row are both served from the authenticated share, while the ordinary pre-auth lookups
/// of the same rows are refused as `Unavailable` at their 2 s deadline (the contrast that shows
/// the share is what decides).
#[tokio::test(start_paused = true)]
async fn a_revalidation_lookup_uses_the_authenticated_share_for_the_token_and_the_session() {
    use wardenlens_core::auth_store::{AuthStoreError, SessionStore};
    use wardenlens_core::session::SessionDigest;
    use wardenlens_core::token_store::{TokenStore, TokenStoreError};
    let fx = Fixture::new(spin);
    let pre = fx.index.cell.preauth_permits();
    let flood: Vec<_> = (0..ADR_PREAUTH_PERMITS)
        .map(|_| Arc::clone(&pre).try_acquire_owned().unwrap())
        .collect();
    let digest = SessionDigest::from_bytes([9; 32]);
    let id = fx.token.id();
    assert!(matches!(
        TokenStore::find_authenticated(&fx.index, id).await,
        Ok(Some(_))
    ));
    assert!(matches!(
        SessionStore::find_authenticated(&fx.index, &digest).await,
        Ok(None)
    ));
    assert_eq!(
        TokenStore::find(&fx.index, id).await,
        Err(TokenStoreError::Unavailable)
    );
    assert!(matches!(
        SessionStore::find(&fx.index, &digest).await,
        Err(AuthStoreError::Busy)
    ));
    drop(flood);
}

/// ADR 0007 section 9: the permit is released inside the blocking closure, when the lookup returns,
/// and not when the request that awaited it is given up. A lookup behind a held lock is given up
/// (its future dropped); its closure is still outstanding and still holds its permit until the
/// lock comes free and the closure returns.
#[tokio::test(start_paused = true)]
async fn a_lookup_given_up_on_keeps_its_permit_until_its_closure_returns() {
    let fx = Fixture::new(spin);
    let held = fx.index.lock_background();
    let index = fx.index.clone();
    let waiting = tokio::spawn(async move { index.read(|_| 7).await });
    settle_until("the closure started", || fx.outstanding() == 1).await;
    assert_eq!(fx.free_permits(), ADR_PERMITS - 1);
    waiting.abort();
    let _ = waiting.await;
    for _ in 0..30 {
        tokio::task::yield_now().await;
    }
    assert_eq!(fx.outstanding(), 1, "giving up cancelled the closure");
    assert_eq!(
        fx.free_permits(),
        ADR_PERMITS - 1,
        "the permit was released when the wait was given up, not when the closure returned"
    );
    drop(held);
    settle_until("the closure returned", || fx.outstanding() == 0).await;
    settle_until("the permit came back", || fx.free_permits() == ADR_PERMITS).await;
}

/// The SEC-10 scan pins each method of the `TokenStore` impl on its own share (#490): `find` is the
/// pre-auth lookup, `find_authenticated` the re-validation's. Each half of the rule has its own
/// variant: both methods on the authenticated share (the #420 regression), and both on the pre-auth
/// share (the re-validation starved by a flood).
#[test]
fn the_scan_pins_each_token_method_on_its_own_share() {
    let src = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/wiring/index.rs"))
        .unwrap();
    let pre = "self.read_preauth(move |index| index.find_token(&id))";
    let auth = "self.read(move |index| index.find_token(&id))";
    assert_eq!(
        (src.matches(pre).count(), src.matches(auth).count()),
        (1, 1)
    );
    // The scan must refuse for its own reason: the panic carries the expected message.
    let rejected = |text: String| {
        let payload =
            std::panic::catch_unwind(move || check_index_source("wiring/index.rs", &text))
                .err()
                .map(|p| {
                    p.downcast_ref::<String>()
                        .cloned()
                        .or_else(|| p.downcast_ref::<&str>().map(|s| (*s).to_owned()))
                        .unwrap_or_default()
                });
        payload.is_some_and(|m| m.contains("wiring/index.rs: `find"))
    };
    assert!(!rejected(src.clone()));
    assert!(
        rejected(src.replacen(pre, auth, 1)),
        "find on the authenticated share"
    );
    assert!(
        rejected(src.replacen(auth, pre, 1)),
        "find_authenticated on the pre-auth share"
    );
    // One of the two methods mixing the shares, or using neither helper.
    let mixed = format!("{{ let _ = self.read(|_| 0); {pre} }}");
    assert!(
        rejected(src.replacen(auth, &mixed, 1)),
        "find_authenticated using both shares"
    );
    // `find` mixing both shares (a fallback to the reserved permits).
    let find_mixed = format!("{{ let _ = self.read(|_| 0); {pre} }}");
    assert!(
        rejected(src.replacen(pre, &find_mixed, 1)),
        "find using both shares"
    );
    // `find_authenticated` through the cell as pre-auth.
    assert!(
        rejected(src.replacen(
            auth,
            "self.cell.read(Caller::PreAuth, move |index| index.find_token(&id))",
            1
        )),
        "find_authenticated through cell.read(Caller::PreAuth"
    );
    let neither = "std::future::ready(Ok(None::<TokenRecord>))";
    assert!(
        rejected(src.replacen(auth, neither, 1)),
        "find_authenticated using no helper"
    );
}
