//! Planted tests (g) and (h) of ADR 0011 section 3 item 8: the WebRTC wrapper. Resolver rule, interception,
//! `webSocketCreated` and the CSP do not see ICE (M22), so the wrapper is the only layer: it checks the
//! configuration and every candidate address, fails closed on anything it cannot parse, and a recording UDP
//! listener on `127.0.0.2` must receive nothing. `setLocalDescription` is never called here (it would make
//! Chrome gather host candidates and multicast mDNS from the browser process: not covered, ADR 0011
//! section 3 item 8, handed to #341).
//!
//! Needs a Chrome, so every test is `#[ignore]`d and run by `scripts/gate-ui`.

mod common;

use std::net::Ipv4Addr;

use common::{GUARD, assert_rejected, click, done, failure, fixture, page};
use wardenlens_e2e::listeners::{FOREIGN, UdpRecorder};
use wardenlens_e2e::{Fixture, World};

/// JavaScript shared by the planted pages: `attempt(f)` runs `f` and names what happened (`constructed` or
/// `<name>: <message>`); `rejected(promise)` does the same for a promise.
const HELPERS: &str = "
function attempt(f) { try { f(); return 'constructed'; } catch (e) { return e.name + ': ' + e.message; } }
async function settled(f) { try { await f(); return 'accepted'; } catch (e) { return e.name + ': ' + e.message; } }
";

/// (g) **Configuration.** An `RTCPeerConnection` with `iceServers: [{urls: 'stun:127.0.0.2:<port>'}]`, the
/// same through `RTCPeerConnection.prototype.constructor` and through an instance's prototype, the same from
/// a same-origin `about:blank` iframe the page creates, through `webkitRTCPeerConnection` and a subclass,
/// must each throw, be reported and fail the test, and a recording UDP listener on `127.0.0.2` receives
/// nothing. `iceCandidatePoolSize: 1` makes Chrome start gathering at construction, so a connection that
/// slipped through would show as datagrams.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_stun_server_at_a_foreign_address_is_refused_by_every_way_to_the_constructor() {
    let stun = UdpRecorder::bind(FOREIGN).unwrap();
    let port = stun.port().unwrap();
    let url = format!("stun:127.0.0.2:{port}");
    let script = format!(
        "{HELPERS}
const cfg = {{ iceServers: [{{ urls: {url:?} }}], iceCandidatePoolSize: 1 }};
const r = {{}};
r.direct = attempt(() => new RTCPeerConnection(cfg));
const plain = new RTCPeerConnection();
r.instanceProto = attempt(() => new (Object.getPrototypeOf(plain).constructor)(cfg));
r.protoCtor = attempt(() => new (RTCPeerConnection.prototype.constructor)(cfg));
r.webkit = attempt(() => new webkitRTCPeerConnection(cfg));
r.subclass = attempt(() => new (class extends RTCPeerConnection {{}})(cfg));
const frame = document.createElement('iframe');
document.body.appendChild(frame);
r.iframe = attempt(() => new frame.contentWindow.RTCPeerConnection(cfg));
r.iframeProto = attempt(() => new (frame.contentWindow.RTCPeerConnection.prototype.constructor)(cfg));
r.arrayUrls = attempt(() => new RTCPeerConnection({{ iceServers: [{{ urls: [{url:?}, 'stun:127.0.0.1:1'] }}], iceCandidatePoolSize: 1 }}));
r.setConfiguration = attempt(() => plain.setConfiguration(cfg));
for (const [k, len] of [['len1e9', 1e9], ['lenNaN', NaN], ['lenNeg', -1], ['lenFrac', 1.5], ['lenStr', '3'], ['len65', 65]]) {{
  r[k] = attempt(() => new RTCPeerConnection({{ iceServers: {{ length: len }} }}));
}}
r.turn = attempt(() => new RTCPeerConnection({{ iceServers: [{{ urls: 'turn:127.0.0.2:{port}?transport=udp', username: 'u', credential: 'c' }}], iceCandidatePoolSize: 1 }}));
window.__done = Promise.resolve(r);
"
    );
    tokio::time::timeout(GUARD, async {
        let f = fixture("", &script).await;
        f.open("/").await.unwrap();
        let results = done(&f.page()).await;
        for case in [
            "direct",
            "instanceProto",
            "protoCtor",
            "webkit",
            "subclass",
            "iframe",
            "iframeProto",
            "arrayUrls",
            "setConfiguration",
            "turn",
        ] {
            let got = results[case].as_str().unwrap();
            assert!(
                got.starts_with("TypeError: wl: ice "),
                "{case} was not refused by the wrapper: {got}"
            );
            assert!(got.contains("127.0.0.2"), "{case}: {got}");
        }
        // A length that is not a small whole number is refused as such: the loop over `iceServers` is
        // bounded by a checked number, never by what the page's getter says.
        for case in ["len1e9", "lenNaN", "lenNeg", "lenFrac", "lenStr", "len65"] {
            let got = results[case].as_str().unwrap();
            assert!(got.starts_with("TypeError: wl: "), "{case}: {got}");
            assert!(got.contains("no usable length"), "{case}: {got}");
        }
        let msg = failure(f.finish().await);
        assert!(msg.contains(&format!("WebRTC: ice {url}")), "{msg}");
        assert_eq!(stun.datagrams(), 0, "a datagram reached the STUN stand-in");
    })
    .await
    .unwrap();
}

/// (g) The first document of a popup: the opener reads the popup's first document (`window.open` inside a
/// click, the popup's `RTCPeerConnection` taken from the returned window) and builds a connection there.
/// The popup is a refused target (the test fails on that), and nothing reaches the STUN stand-in.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_connection_built_through_the_first_document_of_a_popup_reaches_nobody() {
    let stun = UdpRecorder::bind(FOREIGN).unwrap();
    let url = format!("stun:127.0.0.2:{}", stun.port().unwrap());
    let script = format!(
        "{HELPERS}
document.querySelector('#b').addEventListener('click', () => {{
  const w = window.open('about:blank');
  const cfg = {{ iceServers: [{{ urls: {url:?} }}], iceCandidatePoolSize: 1 }};
  window.__popup = w === null ? 'null' : attempt(() => new w.RTCPeerConnection(cfg));
}});
window.__done = Promise.resolve(1);
"
    );
    tokio::time::timeout(GUARD, async {
        let f = fixture("<button id=\"b\" class=\"hit\">open</button>", &script).await;
        f.open("/").await.unwrap();
        let mut attached = f.page().cdp().subscribe("Target.attachedToTarget");
        click(&f.page(), "#b").await;
        tokio::time::timeout(std::time::Duration::from_secs(30), attached.recv())
            .await
            .expect("no popup target within the hang guard");
        let outcome = f.page().evaluate("window.__popup").await.unwrap();
        let msg = failure(f.finish().await);
        // The popup is a refused target whatever came of the connection.
        assert!(msg.contains("unexpected page target attached"), "{msg}");
        // The wrapper ran in the popup's first document before the popup was resumed (measured without
        // that: the unwrapped constructor sent a datagram): the constructor threw and the failure names it.
        assert!(msg.contains(&format!("WebRTC: ice {url}")), "{msg}");
        assert_ne!(
            outcome, "constructed",
            "the popup's first document built a connection: {outcome}"
        );
        assert_eq!(stun.datagrams(), 0, "a datagram reached the STUN stand-in");
    })
    .await
    .unwrap();
}

/// (g) Getter switches (#469): a configuration whose `iceServers` getter answers differently on a second
/// read defeated a wrapper written to the letter. The wrapper reads each value once and passes only its own
/// copy to Chrome, so what was checked is what is passed, in both orders.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_configuration_getter_that_switches_between_reads_is_checked_once_and_passed_as_checked()
{
    let stun = UdpRecorder::bind(FOREIGN).unwrap();
    let port = stun.port().unwrap();
    let bad = format!("stun:127.0.0.2:{port}");
    let script = format!(
        "{HELPERS}
const bad = [{{ urls: {bad:?} }}];
const r = {{}};
// Bad on the first read, good on every later one: the check sees the bad one.
let n1 = 0;
r.badFirst = attempt(() => new RTCPeerConnection({{ get iceServers() {{ return n1++ === 0 ? bad : []; }}, iceCandidatePoolSize: 1 }}));
// Good on the first read, bad on every later one: Chrome must be given the good one it was shown.
let n2 = 0;
r.goodFirst = attempt(() => new RTCPeerConnection({{ get iceServers() {{ return n2++ === 0 ? [] : bad; }}, iceCandidatePoolSize: 1 }}));
r.reads = [n1, n2];
// The urls of one server, and the entry itself, switch too.
let n3 = 0;
r.urlsSwitch = attempt(() => new RTCPeerConnection({{ iceServers: [{{ get urls() {{ return n3++ === 0 ? [] : {bad:?}; }} }}], iceCandidatePoolSize: 1 }}));
let n4 = 0;
r.lengthSwitch = attempt(() => new RTCPeerConnection({{ iceServers: {{ get length() {{ return n4++ === 0 ? 0 : 1; }}, 0: {{ urls: {bad:?} }} }}, iceCandidatePoolSize: 1 }}));
r.readsAfter = [n3, n4];
window.__done = Promise.resolve(r);
"
    );
    tokio::time::timeout(GUARD, async {
        let f = fixture("", &script).await;
        f.open("/").await.unwrap();
        let r = done(&f.page()).await;
        assert!(
            r["badFirst"]
                .as_str()
                .unwrap()
                .starts_with("TypeError: wl: ice "),
            "{r}"
        );
        assert_eq!(
            r["goodFirst"], "constructed",
            "the copy that was checked was empty: {r}"
        );
        assert_eq!(
            r["reads"],
            serde_json::json!([1, 1]),
            "each getter was read once: {r}"
        );
        // The first read of `urls` was `[]`: Chrome refuses an empty uri itself; what it was given is the
        // checked copy, never the second read.
        assert!(
            r["urlsSwitch"]
                .as_str()
                .unwrap()
                .starts_with("SyntaxError: "),
            "{r}"
        );
        assert_eq!(r["lengthSwitch"], "constructed", "{r}");
        assert_eq!(r["readsAfter"], serde_json::json!([1, 1]), "{r}");
        let msg = failure(f.finish().await);
        // One refusal (the bad-first case); the others were checked as good and passed as good.
        assert_eq!(msg.matches("WebRTC: ").count(), 1, "{msg}");
        assert_eq!(stun.datagrams(), 0, "a datagram reached the STUN stand-in");
    })
    .await
    .unwrap();
}

/// (g) The registered-port rule: a port the harness registered (`World::allow_ice_port`) is allowed on
/// `127.0.0.1`; any other port of `127.0.0.1` (another local service, such as the NVR's own port), a missing
/// port, a name and `::1` on an unregistered port are refused. Nothing is registered by default.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn only_a_registered_port_on_127_0_0_1_is_allowed() {
    let mine = UdpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let other = UdpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let (mine_port, other_port) = (mine.port().unwrap(), other.port().unwrap());
    let script = format!(
        "{HELPERS}
const r = {{}};
const ok = (u) => attempt(() => new RTCPeerConnection({{ iceServers: [{{ urls: u, username: 'u', credential: 'c' }}] }}));
r.secondEntry = ok(['stun:127.0.0.1:{mine_port}', 'stun:127.0.0.1:{other_port}']);
r.registered = ok('stun:127.0.0.1:{mine_port}');
r.registeredTurn = ok('turn:127.0.0.1:{mine_port}?transport=udp');
r.unregistered = ok('stun:127.0.0.1:{other_port}');
r.noPort = ok('stun:127.0.0.1');
r.name = ok('stun:localhost:{mine_port}');
r.ipv6Other = ok('stun:[::1]:{other_port}');
r.nothing = attempt(() => new RTCPeerConnection());
window.__done = Promise.resolve(r);
"
    );
    tokio::time::timeout(GUARD, async {
        let world = World::new();
        world.allow_ice_port(mine_port);
        let ui = page("", &script);
        let f = Fixture::start(world, ui).await.unwrap();
        f.open("/").await.unwrap();
        let r = done(&f.page()).await;
        assert_eq!(r["registered"], "constructed", "{r}");
        assert_eq!(r["registeredTurn"], "constructed", "{r}");
        assert_eq!(r["nothing"], "constructed", "{r}");
        for case in ["unregistered", "noPort", "name", "ipv6Other", "secondEntry"] {
            assert!(
                r[case].as_str().unwrap().starts_with("TypeError: wl: ice "),
                "{case}: {r}"
            );
        }
        let msg = failure(f.finish().await);
        assert_eq!(msg.matches("WebRTC: ").count(), 5, "{msg}");
        assert_eq!(
            other.datagrams(),
            0,
            "the unregistered port received a datagram"
        );
    })
    .await
    .unwrap();
}

/// The page of the (h) tests: a good remote description is the positive control, then `body` runs its
/// cases in an async function and leaves its results in `r`. `cand(address)` is a candidate line at
/// `address` and the STUN stand-in's port `port`, `remote(lines)` sets a remote description with `lines`
/// added, `add(candidate)` adds an ICE candidate; both name what happened (see [`HELPERS`]).
fn remote_script(port: u16, body: &str) -> String {
    format!(
        "{HELPERS}
const port = {port};
const base = ['v=0', 'o=- 1 2 IN IP4 127.0.0.1', 's=-', 't=0 0', 'a=group:BUNDLE 0', 'a=ice-ufrag:abcd', 'a=ice-pwd:abcdefghijklmnopqrstuvwx', 'a=fingerprint:sha-256 ' + Array(32).fill('AB').join(':'), 'm=application 9 UDP/DTLS/SCTP webrtc-datachannel', 'c=IN IP4 127.0.0.1', 'a=mid:0', 'a=sctp-port:5000', 'a=setup:actpass'];
const sdp = (lines) => base.concat(lines).join('\\r\\n') + '\\r\\n';
const cand = (addr) => 'candidate:1 1 udp 2113937151 ' + addr + ' ' + port + ' typ host';
const pc = new RTCPeerConnection();
const r = {{}};
const remote = (lines) => settled(() => pc.setRemoteDescription({{ type: 'offer', sdp: sdp(lines) }}));
const add = (c) => settled(() => pc.addIceCandidate(c));
window.__done = (async () => {{
  // A good description first: the positive control, and what addIceCandidate needs to be accepted at all.
  // An unwrapped Chrome sends datagrams for the candidates below; the wrapper refuses them.
  r.sdpOk = await remote([]);
  {body}
  return r;
}})();
"
    )
}

/// (h) **Remote description.** `setRemoteDescription` with an SDP whose `a=candidate:` line is at
/// `127.0.0.2` is rejected with a `TypeError`, reported, and fails the test, with the recording listener
/// empty. Also: a name (including an mDNS `.local` name), an unparsable or truncated `a=candidate` line,
/// the upper-case and indented spellings, a lone carriage return as a line end, a `c=` line at the foreign
/// address, an SDP that is not a string or is missing, `null` and `undefined`: all fail closed. A getter
/// that switches between reads is read once.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_remote_description_with_a_foreign_candidate_is_rejected_and_anything_unparsable_fails_closed()
 {
    let stun = UdpRecorder::bind(FOREIGN).unwrap();
    let script = remote_script(
        stun.port().unwrap(),
        "r.sdpCandidate = await remote(['a=' + cand('127.0.0.2')]);
  r.sdpCandidateName = await remote(['a=' + cand('foreign.test')]);
  r.sdpCandidateMdns = await remote(['a=' + cand('2f1c6a2e-0000-4000-8000-000000000000.local')]);
  r.sdpUnparsable = await remote(['a=candidate:garbage']);
  r.sdpTruncated = await remote(['a=candidate:1 1 udp 2113937151 127.0.0.2']);
  r.sdpUpperCase = await remote(['A=CANDIDATE:1 1 udp 2113937151 127.0.0.2 ' + port + ' typ host']);
  r.sdpIndented = await remote([' a=' + cand('127.0.0.2')]);
  r.sdpRemoteCandidates = await remote(['a=remote-candidates:1 127.0.0.2 ' + port]);
  r.sdpLoneCr = await settled(() => pc.setRemoteDescription({ type: 'offer', sdp: 'v=0\\ra=' + cand('127.0.0.2') + '\\r' }));
  r.sdpConnection = await settled(() => pc.setRemoteDescription({ type: 'offer', sdp: 'v=0\\r\\nm=audio 9 UDP/TLS/RTP/SAVPF 111\\r\\nc=IN IP4 127.0.0.2\\r\\n' }));
  r.sdpNotString = await settled(() => pc.setRemoteDescription({ type: 'offer', sdp: 5 }));
  r.sdpMissing = await settled(() => pc.setRemoteDescription({ type: 'offer' }));
  r.descNull = await settled(() => pc.setRemoteDescription(null));
  r.descUndefined = await settled(() => pc.setRemoteDescription());
  let n = 0;
  r.sdpGetter = await settled(() => pc.setRemoteDescription({ type: 'offer', get sdp() { return n++ === 0 ? sdp([]) : sdp(['a=' + cand('127.0.0.2')]); } }));
  r.sdpGetterReads = n;",
    );
    tokio::time::timeout(GUARD, async {
        let f = fixture("", &script).await;
        f.open("/").await.unwrap();
        let r = done(&f.page()).await;
        assert_eq!(r["sdpOk"], "accepted", "the positive control: {r}");
        assert_rejected(
            &r,
            &[
                "sdpCandidate",
                "sdpCandidateName",
                "sdpCandidateMdns",
                "sdpUnparsable",
                "sdpTruncated",
                "sdpUpperCase",
                "sdpIndented",
                "sdpRemoteCandidates",
                "sdpLoneCr",
                "sdpConnection",
                "sdpNotString",
                "sdpMissing",
                "descNull",
                "descUndefined",
            ],
        );
        // `sdp` was read once, and what Chrome was given is what the wrapper had checked: the first read
        // had no candidate, so that copy went through (Chrome accepts it: it has a fingerprint) and the
        // bad second read was never seen.
        assert_eq!(r["sdpGetterReads"], 1, "{r}");
        assert_eq!(r["sdpGetter"], "accepted", "{r}");
        let msg = failure(f.finish().await);
        assert!(
            msg.contains("WebRTC: ice candidate address 127.0.0.2"),
            "{msg}"
        );
        assert_eq!(stun.datagrams(), 0, "a datagram reached the stand-in");
    })
    .await
    .unwrap();
}

/// (h) **Remote candidates.** `addIceCandidate` with a candidate at `127.0.0.2` is rejected with a
/// `TypeError`, reported, and fails the test, with the recording listener empty (M27, corrected: this is
/// the call that made Chrome send datagrams). Also: the `a=` spelling, an unparsable string, `null` and
/// `undefined`, an `address` field at the foreign address, and a getter that switches between reads.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn an_ice_candidate_at_a_foreign_address_is_rejected_and_anything_unparsable_fails_closed() {
    let stun = UdpRecorder::bind(FOREIGN).unwrap();
    let script = remote_script(
        stun.port().unwrap(),
        "r.addCandidate = await add({ candidate: cand('127.0.0.2'), sdpMid: '0' });
  r.addCandidateA = await add({ candidate: 'a=' + cand('127.0.0.2'), sdpMid: '0' });
  r.addUnparsable = await add({ candidate: 'garbage', sdpMid: '0' });
  r.addNull = await add(null);
  r.addUndefined = await add(undefined);
  r.addAddress = await add({ candidate: cand('127.0.0.1'), address: '127.0.0.2', port: port, sdpMid: '0' });
  let m = 0;
  r.candGetter = await add({ get candidate() { return m++ === 0 ? cand('127.0.0.1') : cand('127.0.0.2'); }, sdpMid: '0' });
  r.candGetterReads = m;",
    );
    tokio::time::timeout(GUARD, async {
        let f = fixture("", &script).await;
        f.open("/").await.unwrap();
        let r = done(&f.page()).await;
        assert_eq!(r["sdpOk"], "accepted", "the positive control: {r}");
        assert_rejected(
            &r,
            &[
                "addCandidate",
                "addCandidateA",
                "addUnparsable",
                "addNull",
                "addUndefined",
                "addAddress",
            ],
        );
        // The first read of `candidate` was `127.0.0.1` with a port nobody registered: refused, and read
        // once (the bad second read was never made).
        assert_eq!(r["candGetterReads"], 1, "{r}");
        assert!(
            r["candGetter"]
                .as_str()
                .unwrap()
                .starts_with("TypeError: wl: ice candidate port"),
            "{r}"
        );
        let msg = failure(f.finish().await);
        assert!(
            msg.contains("WebRTC: ice candidate address 127.0.0.2"),
            "{msg}"
        );
        assert_eq!(stun.datagrams(), 0, "a datagram reached the stand-in");
    })
    .await
    .unwrap();
}

/// (h) With a **registered** port the address and the port pass, so what is left to check is the shape of the
/// candidate and the `address` and `port` fields: a candidate with no `typ`, a truncated one, an `address`
/// field at another address and a `port` field at another port are refused, and a well-formed candidate to
/// the registered port is accepted (the positive control: the wrapper is not refusing everything).
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_candidate_to_a_registered_port_is_refused_for_its_shape_and_its_address_fields() {
    let mine = UdpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let port = mine.port().unwrap();
    let script = remote_script(
        port,
        "r.addGood = await add({ candidate: cand('127.0.0.1'), sdpMid: '0' });
  r.noTyp = await add({ candidate: 'candidate:1 1 udp 2113937151 127.0.0.1 ' + port + ' nottyp host', sdpMid: '0' });
  r.tooShort = await add({ candidate: 'candidate:1 1 udp 2113937151 127.0.0.1 ' + port + ' typ', sdpMid: '0' });
  r.addressField = await add({ candidate: cand('127.0.0.1'), address: '127.0.0.2', port: port, sdpMid: '0' });
  r.portField = await add({ candidate: cand('127.0.0.1'), address: '127.0.0.1', port: port + 1, sdpMid: '0' });",
    );
    tokio::time::timeout(GUARD, async {
        let world = World::new();
        world.allow_ice_port(port);
        let f = Fixture::start(world, page("", &script)).await.unwrap();
        f.open("/").await.unwrap();
        let r = done(&f.page()).await;
        assert_eq!(r["sdpOk"], "accepted", "{r}");
        assert_eq!(r["addGood"], "accepted", "the positive control: {r}");
        assert_rejected(&r, &["noTyp", "tooShort", "addressField", "portField"]);
        assert!(
            r["noTyp"].as_str().unwrap().contains("cannot be parsed"),
            "{r}"
        );
        assert!(
            r["tooShort"].as_str().unwrap().contains("cannot be parsed"),
            "{r}"
        );
        assert!(
            r["addressField"]
                .as_str()
                .unwrap()
                .contains("ice candidate address 127.0.0.2"),
            "{r}"
        );
        assert!(
            r["portField"]
                .as_str()
                .unwrap()
                .contains("ice candidate port"),
            "{r}"
        );
        let msg = failure(f.finish().await);
        assert_eq!(msg.matches("WebRTC: ").count(), 4, "{msg}");
    })
    .await
    .unwrap();
}
