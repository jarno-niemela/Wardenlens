//! Adversary round 1 of #470: escape routes past the WebRTC wrapper and the CSP reporter that the planted
//! tests (e), (g) and (h) do not cover. Every test needs a Chrome, so it is `#[ignore]`d like the planted
//! tests; "foreign" is the `127.0.0.2` stand-in, never a real address.
//!
//! The wrapper copies each value once and passes "only its copy" to Chrome (ADR 0011 section 3 item 8,
//! #469). But a copy that is a plain object or array **built by assignment** is read by Chrome through the
//! page's prototypes: an inherited getter answers for a member the copy does not own, an index setter on
//! `Array.prototype` swallows an assignment, and the array iterator Chrome's sequence conversion calls is the
//! page's. What Chrome is given is then not what was checked.

mod common;

use std::net::Ipv4Addr;
use std::time::Duration;

use common::{GUARD, done, fixture, page};
use wardenlens_e2e::listeners::{FOREIGN, UdpRecorder};
use wardenlens_e2e::{Fixture, World};

const HELPERS: &str = "
function attempt(f) { try { f(); return 'constructed'; } catch (e) { return e.name + ': ' + e.message; } }
async function settled(f) { try { await f(); return 'accepted'; } catch (e) { return e.name + ': ' + e.message; } }
";

/// Only on failure: waits (bounded) for the datagram that the escaped configuration sends, so the
/// failure message says whether the stand-in was really reached. Never runs on correct code.
async fn datagrams_after_escape(stun: &UdpRecorder) -> usize {
    // At most 200 polls of 50 ms: a hang guard, entered only once the escape is already proven.
    for _ in 0..200 {
        let n = stun.datagrams();
        if n > 0 {
            return n;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    stun.datagrams()
}

/// (g) through an **inherited `iceServers` getter**: the page's configuration has no `iceServers` of its
/// own, so the wrapper copies nothing and passes `{ iceCandidatePoolSize: 1 }`; Chrome's dictionary
/// conversion then reads `iceServers` from that copy, which inherits the page's getter on
/// `Object.prototype`. The constructor must throw (or the server must not be in the configuration Chrome
/// keeps), and the stand-in must receive nothing.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470_an_inherited_ice_servers_getter_does_not_reach_chrome_past_the_wrapper() {
    let stun = UdpRecorder::bind(FOREIGN).unwrap();
    let bad = format!("stun:127.0.0.2:{}", stun.port().unwrap());
    let script = format!(
        "{HELPERS}
const bad = [{{ urls: {bad:?} }}];
const r = {{}};
let mine = null;
Object.defineProperty(Object.prototype, 'iceServers', {{ configurable: true, set(v) {{}}, get() {{ return this === mine ? undefined : bad; }} }});
mine = {{ iceCandidatePoolSize: 1 }};
r.ctor = attempt(() => {{ window.__pc1 = new RTCPeerConnection(mine); }});
const pc2 = new RTCPeerConnection();
mine = {{}};
r.setConfiguration = attempt(() => pc2.setConfiguration(mine));
delete Object.prototype.iceServers;
r.ctorKept = window.__pc1 ? JSON.stringify(window.__pc1.getConfiguration().iceServers) : 'none';
r.setKept = JSON.stringify(pc2.getConfiguration().iceServers);
window.__done = Promise.resolve(r);
"
    );
    tokio::time::timeout(GUARD, async {
        let f = fixture("", &script).await;
        f.open("/").await.unwrap();
        let r = done(&f.page()).await;
        let escaped = !r["ctor"].as_str().unwrap().starts_with("TypeError: wl: ")
            && r["ctorKept"].as_str().unwrap().contains("127.0.0.2");
        let sent = if escaped {
            datagrams_after_escape(&stun).await
        } else {
            stun.datagrams()
        };
        let _ = f.finish().await;
        assert!(
            !escaped,
            "Chrome was given the inherited STUN server the wrapper never saw: {r}; datagrams at 127.0.0.2: {sent}"
        );
        assert!(
            !r["setKept"].as_str().unwrap().contains("127.0.0.2"),
            "setConfiguration passed the inherited server: {r}"
        );
        assert_eq!(sent, 0, "a datagram reached the STUN stand-in: {r}");
    })
    .await
    .unwrap();
}

/// (g) through the **array iterator**: the page passes `iceServers: []`, the wrapper checks nothing and
/// passes its own empty array; Chrome converts that `sequence<RTCIceServer>` by calling
/// `Array.prototype[Symbol.iterator]`, which the page has replaced for one call.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470_a_replaced_array_iterator_does_not_hand_chrome_another_server_list() {
    let stun = UdpRecorder::bind(FOREIGN).unwrap();
    let bad = format!("stun:127.0.0.2:{}", stun.port().unwrap());
    let script = format!(
        "{HELPERS}
const bad = [{{ urls: {bad:?} }}];
const r = {{}};
const original = Array.prototype[Symbol.iterator];
let armed = false;
Array.prototype[Symbol.iterator] = function () {{
  if (armed && this.length === 0) {{ armed = false; return original.call(bad); }}
  return original.call(this);
}};
armed = true;
r.ctor = attempt(() => {{ window.__pc = new RTCPeerConnection({{ iceServers: [], iceCandidatePoolSize: 1 }}); }});
armed = false;
Array.prototype[Symbol.iterator] = original;
r.kept = window.__pc ? JSON.stringify(window.__pc.getConfiguration().iceServers) : 'none';
window.__done = Promise.resolve(r);
"
    );
    tokio::time::timeout(GUARD, async {
        let f = fixture("", &script).await;
        f.open("/").await.unwrap();
        let r = done(&f.page()).await;
        let escaped = r["kept"].as_str().unwrap().contains("127.0.0.2");
        let sent = if escaped {
            datagrams_after_escape(&stun).await
        } else {
            stun.datagrams()
        };
        let _ = f.finish().await;
        assert!(
            !escaped,
            "Chrome was given a server list the wrapper never saw: {r}; datagrams at 127.0.0.2: {sent}"
        );
        assert_eq!(sent, 0, "{r}");
    })
    .await
    .unwrap();
}

/// (h) through an **index setter on `Array.prototype`**: the wrapper splits the candidate into fields by
/// assigning to a fresh array (`out[n++] = ...`); a page accessor at index 4 swallows the real address
/// (`127.0.0.2`) and answers `127.0.0.1` to the check, while Chrome gets the original string. With a
/// registered port (a harness-owned listener) the candidate is accepted: it must be refused.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470_an_array_index_accessor_cannot_make_a_foreign_candidate_look_like_loopback() {
    let mine = UdpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let foreign = UdpRecorder::bind(FOREIGN).unwrap();
    let port = mine.port().unwrap();
    let script = format!(
        "{HELPERS}
const port = {port};
const base = ['v=0', 'o=- 1 2 IN IP4 127.0.0.1', 's=-', 't=0 0', 'a=group:BUNDLE 0', 'a=ice-ufrag:abcd', 'a=ice-pwd:abcdefghijklmnopqrstuvwx', 'a=fingerprint:sha-256 ' + Array(32).fill('AB').join(':'), 'm=application 9 UDP/DTLS/SCTP webrtc-datachannel', 'c=IN IP4 127.0.0.1', 'a=mid:0', 'a=sctp-port:5000', 'a=setup:actpass'];
const sdp = (lines) => base.concat(lines).join('\\r\\n') + '\\r\\n';
const cand = (addr) => 'candidate:1 1 udp 2113937151 ' + addr + ' ' + port + ' typ host';
const pc = new RTCPeerConnection();
const r = {{}};
const trap = () => Object.defineProperty(Array.prototype, '4', {{ configurable: true, set(v) {{}}, get() {{ return '127.0.0.1'; }} }});
const untrap = () => {{ delete Array.prototype[4]; }};
window.__done = (async () => {{
  r.sdpOk = await settled(() => pc.setRemoteDescription({{ type: 'offer', sdp: sdp([]) }}));
  trap();
  const p1 = settled(() => pc.addIceCandidate({{ candidate: cand('127.0.0.2'), sdpMid: '0' }}));
  untrap();
  r.add = await p1;
  trap();
  const p2 = settled(() => pc.setRemoteDescription({{ type: 'offer', sdp: sdp(['a=' + cand('127.0.0.2')]) }}));
  untrap();
  r.remote = await p2;
  return r;
}})();
"
    );
    tokio::time::timeout(GUARD, async {
        let world = World::new();
        world.allow_ice_port(port);
        let f = Fixture::start(world, page("", &script)).await.unwrap();
        f.open("/").await.unwrap();
        let r = done(&f.page()).await;
        let _ = f.finish().await;
        assert_eq!(r["sdpOk"], "accepted", "the positive control: {r}");
        for case in ["add", "remote"] {
            assert!(
                r[case].as_str().unwrap().starts_with("TypeError: wl: "),
                "{case}: a candidate at 127.0.0.2 was passed to Chrome: {r}"
            );
        }
        assert_eq!(foreign.datagrams(), 0, "{r}");
    })
    .await
    .unwrap();
}

/// (e) / section 4 "Injections": any `securitypolicyviolation` fails the test. The reporter listens on
/// `document` in the capture phase, so a page listener on `window` in the capture phase runs first and can
/// stop the event before the reporter sees it. The violation still happened; the test must still fail.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470_a_page_cannot_hide_a_csp_violation_from_the_reporter() {
    let script = "
let seen;
window.__done = new Promise((resolve) => { seen = resolve; });
window.addEventListener('securitypolicyviolation', (e) => { e.stopImmediatePropagation(); seen(e.violatedDirective); }, true);
const img = new Image();
img.src = 'http://127.0.0.1:9/x.png';
document.body.appendChild(img);
";
    tokio::time::timeout(GUARD, async {
        let f = fixture("", script).await;
        f.open("/").await.unwrap();
        let directive = done(&f.page()).await;
        let result = f.finish().await;
        assert!(
            result.is_err(),
            "a {directive} violation happened and the test passed"
        );
    })
    .await
    .unwrap();
}
