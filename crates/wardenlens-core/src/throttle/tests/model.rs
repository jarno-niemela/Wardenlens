//! A naive oracle for the throttle (P11): every count is recomputed from a flat log of events
//! on each call, with its own peer-key rule, so a bug in the maintained counters, the clear, the
//! expiry or the key derivation shows as a disagreement.

#![expect(
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::struct_excessive_bools,
    clippy::too_many_lines,
    reason = "a test oracle: plain arithmetic and flags are what it is made of; the clippy.toml test allowances cover only unwrap, expect, panic and indexing"
)]

use super::*;
use proptest::prelude::*;
use std::net::IpAddr;

#[derive(Debug, Clone, PartialEq, Eq)]
enum MKey {
    Loopback,
    V4(u32),
    Net(u64),
    Full(u128),
}

/// The model's own canonicalisation and key rule, written from the ADR text with no reuse.
fn model_peer(addr: IpAddr) -> (IpAddr, MKey) {
    let canon = match addr {
        IpAddr::V6(v6) => {
            let s = v6.segments();
            if s[..5] == [0, 0, 0, 0, 0] && s[5] == 0xffff {
                let o = [
                    (s[6] >> 8) as u8,
                    (s[6] & 0xff) as u8,
                    (s[7] >> 8) as u8,
                    (s[7] & 0xff) as u8,
                ];
                IpAddr::V4(o.into())
            } else {
                addr
            }
        }
        v4 @ IpAddr::V4(_) => v4,
    };
    let key = match canon {
        IpAddr::V4(v4) if v4.octets()[0] == 127 => MKey::Loopback,
        IpAddr::V4(v4) => MKey::V4(u32::from(v4)),
        IpAddr::V6(v6) if v6.to_bits() == 1 => MKey::Loopback,
        IpAddr::V6(v6) => {
            let s = v6.segments();
            if s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0 {
                MKey::Full(v6.to_bits())
            } else {
                MKey::Net(u64::try_from(v6.to_bits() >> 64).unwrap())
            }
        }
    };
    (canon, key)
}

#[derive(Debug, Clone)]
struct MFail {
    t: i64,
    name: String,
    ip: IpAddr,
    peer: MKey,
    in_pair: bool,
    in_soft: bool,
    in_ceil: bool,
    in_peer: bool,
    in_global: bool,
    /// Recorded after its reservation expired, or as an unverified-login charge.
    late: bool,
}

#[derive(Debug, Clone)]
struct MRes {
    name: String,
    ip: IpAddr,
    peer: MKey,
    at: i64,
    live: bool,
}

#[derive(Default)]
struct Model {
    fails: Vec<MFail>,
    res: Vec<MRes>,
}

fn win(t: i64, now: i64) -> bool {
    now - t < WINDOW_MS
}

fn secs(ms: i64) -> u32 {
    u32::try_from(((ms + 999).div_euclid(1000)).clamp(1, 900)).unwrap()
}

/// Seconds until `times` (in-window failure instants) plus `pending` drop below `limit`.
fn until_below(mut times: Vec<i64>, pending: usize, limit: usize, now: i64) -> u32 {
    times.sort_unstable();
    let need = times.len() + pending + 1 - limit;
    if need >= 1 && need <= times.len() {
        secs(times[need - 1] + WINDOW_MS - now)
    } else {
        5
    }
}

impl Model {
    fn expire(&mut self, now: i64) {
        for r in &mut self.res {
            if r.live && now - r.at >= RESERVATION_TTL_MS {
                r.live = false;
            }
        }
    }

    /// (in-window failure instants, pending) for the scope selected by the two predicates.
    fn scope(
        &self,
        now: i64,
        f: impl Fn(&MFail) -> bool,
        r: impl Fn(&MRes) -> bool,
    ) -> (Vec<i64>, usize) {
        let times = self
            .fails
            .iter()
            .filter(|x| f(x) && win(x.t, now))
            .map(|x| x.t)
            .collect();
        let pending = self.res.iter().filter(|x| x.live && r(x)).count();
        (times, pending)
    }

    fn decide(&self, now: i64, name: &str, ip: IpAddr, peer: &MKey) -> Result<(), Refused> {
        let (p_t, p_p) = self.scope(
            now,
            |f| f.in_pair && f.name == name && f.ip == ip,
            |r| r.name == name && r.ip == ip,
        );
        let (u_t, u_p) = self.scope(now, |f| f.in_soft && f.name == name, |r| r.name == name);
        let (c_t, c_p) = self.scope(now, |f| f.in_ceil && f.name == name, |r| r.name == name);
        let (e_t, e_p) = self.scope(now, |f| f.in_peer && f.peer == *peer, |r| r.peer == *peer);
        let (g_t, g_p) = self.scope(now, |f| f.in_global, |_| true);
        let dirty = p_t.len() + p_p > 0;
        let pair_clean = if p_p > 0 {
            5
        } else {
            p_t.iter().max().map_or(1, |t| secs(t + WINDOW_MS - now))
        };
        let mut worst: Option<Refused> = None;
        let mut add = |scope: Scope, s: u32| {
            if worst.is_none_or(|w| s > w.retry_after_secs) {
                worst = Some(Refused {
                    scope,
                    retry_after_secs: s,
                });
            }
        };
        if p_t.len() + p_p >= PAIR_LIMIT {
            add(Scope::Pair, until_below(p_t.clone(), p_p, PAIR_LIMIT, now));
        }
        if c_t.len() + c_p >= USERNAME_CEILING {
            add(
                Scope::UsernameCeiling,
                until_below(c_t.clone(), c_p, USERNAME_CEILING, now),
            );
        }
        if e_t.len() + e_p >= PEER_LIMIT {
            let own = until_below(e_t.clone(), e_p, PEER_LIMIT, now);
            if *peer != MKey::Loopback {
                add(Scope::Peer, own);
            } else if dirty {
                add(Scope::Peer, own.min(pair_clean));
            }
        }
        if dirty && u_t.len() + u_p >= USERNAME_SOFT_LIMIT {
            add(
                Scope::Username,
                until_below(u_t.clone(), u_p, USERNAME_SOFT_LIMIT, now).min(pair_clean),
            );
        }
        if dirty && g_t.len() + g_p >= GLOBAL_SOFT_LIMIT {
            add(
                Scope::Global,
                until_below(g_t.clone(), g_p, GLOBAL_SOFT_LIMIT, now).min(pair_clean),
            );
        }
        worst.map_or(Ok(()), Err)
    }

    fn pending_of(&self, idx: usize) -> bool {
        self.res.get(idx).is_some_and(|r| r.live)
    }

    fn fail(&mut self, r: &MRes, now: i64, late: bool) {
        self.fails.push(MFail {
            t: now,
            name: r.name.clone(),
            ip: r.ip,
            peer: r.peer.clone(),
            in_pair: true,
            in_soft: true,
            in_ceil: true,
            in_peer: true,
            in_global: true,
            late,
        });
    }
}

const USERS: [&str; 6] = ["alice", "bob", "carol", "dave", "erin", "frank"];
const PEERS: [&str; 30] = [
    "10.0.0.1",
    "127.0.0.1",
    "2001:db8:1:2::1",
    "fd7a:115c:a1e0::1",
    "::ffff:10.0.0.1",
    "2001:db8:1:2::2",
    "fd7a:115c:a1e0::2",
    "::1",
    "::ffff:127.0.0.1",
    "10.0.0.2",
    "2001:db8:1:3::1",
    "fd7a:115c:a1e1::1",
    "10.0.0.3",
    "10.0.0.4",
    "10.0.0.5",
    "10.0.0.6",
    "10.0.0.7",
    "10.0.0.8",
    "10.0.0.9",
    "10.0.0.10",
    "10.0.0.11",
    "10.0.0.12",
    "2001:db8:1:2::3",
    "fd7a:115c:a1e1::2",
    "192.0.2.1",
    "192.0.2.2",
    "2001:db8:9::1",
    "2001:db8:9::2",
    "fe80::1",
    "100.64.0.1",
];
/// The `i`th test peer: the 30 hand-picked addresses, then distinct IPv4 addresses.
fn peer_str(i: usize) -> String {
    match PEERS.get(i) {
        Some(p) => (*p).to_owned(),
        None => format!(
            "10.1.{}.{}",
            (i - PEERS.len()) / 256,
            (i - PEERS.len()) % 256
        ),
    }
}
const DT: [i64; 10] = [
    0, 1, 1000, 29_999, 30_000, 30_001, 450_000, 899_999, 900_000, 900_001,
];

#[derive(Debug, Clone)]
enum Op {
    Reserve(usize, usize),
    CommitFail(usize),
    CommitOk(usize),
    Release(usize),
    Advance(usize),
    PeerFail(usize),
    Clear(usize),
    Peek(usize),
}

fn op() -> impl Strategy<Value = Op> {
    let u = 0..USERS.len();
    let p = any::<usize>();
    prop_oneof![
        6 => (u.clone(), p).prop_map(|(a, b)| Op::Reserve(a, b)),
        5 => any::<usize>().prop_map(Op::CommitFail),
        1 => any::<usize>().prop_map(Op::CommitOk),
        1 => any::<usize>().prop_map(Op::Release),
        2 => (0..DT.len()).prop_map(Op::Advance),
        1 => p.prop_map(Op::PeerFail),
        1 => u.prop_map(Op::Clear),
        1 => p.prop_map(Op::Peek),
    ]
}

/// Mostly reserve and fail with little time passing: this is what fills the username ceiling, the
/// username-wide and global soft limits and the peer buckets, which the general mix rarely reaches.
fn heavy_op() -> impl Strategy<Value = Op> {
    let u = 0..USERS.len();
    let p = any::<usize>();
    prop_oneof![
        12 => (u, p).prop_map(|(a, b)| Op::Reserve(a, b)),
        10 => any::<usize>().prop_map(Op::CommitFail),
        1 => any::<usize>().prop_map(Op::Release),
        1 => (0..3usize).prop_map(Op::Advance),
    ]
}

/// Charges, leaked reservations, time and peeks on one peer key: this is the regime where a peek
/// that forgets the reservation expiry disagrees with `try_reserve` (19 failures and one leaked
/// reservation sit exactly at the limit until the 30 s expiry).
fn peek_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        8 => Just(Op::PeerFail(0)),
        4 => (0..USERS.len()).prop_map(|u| Op::Reserve(u, 0)),
        1 => any::<usize>().prop_map(Op::Release),
        3 => (0..DT.len()).prop_map(Op::Advance),
        6 => Just(Op::Peek(0)),
    ]
}

/// Runs `ops` against the throttle and the model, asserting agreement after every step.
fn run(nu: usize, np: usize, ops: &[Op], with_clear_and_charge: bool) {
    let (user, peer_at) = (|u: usize| USERS[u % nu], |p: usize| peer_str(p % np));
    let mut t = Throttle::new();
    let mut m = Model::default();
    let mut held: Vec<(Reservation, usize)> = Vec::new();
    let mut now = T0;
    for (step, o) in ops.iter().enumerate() {
        m.expire(now);
        match o {
            Op::Reserve(u, p) => {
                let (name, addr) = (user(*u), peer_at(*p).parse::<IpAddr>().unwrap());
                let (canon, key) = model_peer(addr);
                let want = m.decide(now, name, canon, &key);
                let got = t.try_reserve(ts(now), &nk(name), &Peer::new(addr));
                match (&got, &want) {
                    (Ok(_), Ok(())) => {}
                    (Err(g), Err(w)) => assert_eq!(g, w, "refusal at {now} for {name} {addr}"),
                    _ => panic!(
                        "decision differs at {now} for {name} {addr}: sut {got:?} model {want:?}"
                    ),
                }
                if let Ok(r) = got {
                    m.res.push(MRes {
                        name: name.to_owned(),
                        ip: canon,
                        peer: key,
                        at: now,
                        live: true,
                    });
                    held.push((r, m.res.len() - 1));
                }
            }
            Op::CommitFail(i) | Op::CommitOk(i) | Op::Release(i) if !held.is_empty() => {
                let (r, idx) = held.remove(i % held.len());
                let was_live = m.pending_of(idx);
                let mr = m.res[idx].clone();
                m.res[idx].live = false;
                let got = match o {
                    Op::CommitFail(_) => {
                        m.fail(&mr, now, !was_live);
                        t.commit_failure(r, ts(now))
                    }
                    Op::CommitOk(_) => {
                        for f in &mut m.fails {
                            if f.name == mr.name && f.ip == mr.ip {
                                f.in_pair = false;
                            }
                            if f.name == mr.name {
                                f.in_soft = false;
                            }
                        }
                        t.commit_success(r, ts(now))
                    }
                    _ => t.release(r, ts(now)),
                };
                assert_eq!(
                    got,
                    if was_live {
                        Commit::InTime
                    } else {
                        Commit::Late
                    },
                    "{o:?}"
                );
            }
            Op::Advance(i) => now += DT[*i],
            Op::PeerFail(p) if with_clear_and_charge => {
                let addr = peer_at(*p).parse::<IpAddr>().unwrap();
                let (canon, key) = model_peer(addr);
                t.record_peer_failure(ts(now), Peer::new(addr).key());
                m.fails.push(MFail {
                    t: now,
                    name: String::new(),
                    ip: canon,
                    peer: key,
                    in_pair: false,
                    in_soft: false,
                    in_ceil: false,
                    in_peer: true,
                    in_global: false,
                    late: true,
                });
            }
            Op::Clear(u) if with_clear_and_charge => {
                t.clear_name(ts(now), &nk(user(*u)));
                for f in &mut m.fails {
                    if f.name == user(*u) {
                        f.in_pair = false;
                        f.in_soft = false;
                        f.in_ceil = false;
                    }
                }
            }
            Op::Peek(p) => {
                let addr = peer_at(*p).parse::<IpAddr>().unwrap();
                let (_, key) = model_peer(addr);
                let (e_t, e_p) = m.scope(now, |f| f.in_peer && f.peer == key, |r| r.peer == key);
                let want = if key != MKey::Loopback && e_t.len() + e_p >= PEER_LIMIT {
                    Err(Refused {
                        scope: Scope::Peer,
                        retry_after_secs: until_below(e_t, e_p, PEER_LIMIT, now),
                    })
                } else {
                    Ok(())
                };
                assert_eq!(
                    t.peek_peer(ts(now), Peer::new(addr).key()),
                    want,
                    "peek {addr} at {now}"
                );
            }
            Op::CommitFail(_)
            | Op::CommitOk(_)
            | Op::Release(_)
            | Op::PeerFail(_)
            | Op::Clear(_) => {}
        }
        m.expire(now);
        // The full sweep is the slow part: every fiftieth step and the last (decisions are checked every step).
        if step % 50 == 49 || step + 1 == ops.len() {
            check_invariants(&mut t, &m, now, nu, np);
        }
    }
}

/// Invariant (a): a hard scope's count never exceeds its limit by more than the failures recorded
/// late (after an expiry, or as a charge). Plus: the maintained counters equal the model's.
fn check_invariants(t: &mut Throttle, m: &Model, now: i64, nu: usize, np: usize) {
    // The counters are compared after the same expiry the operations apply; the decisions above
    // are made on a throttle nothing has expired for.
    t.expire(now);
    for u in USERS.iter().take(nu).copied() {
        let n = nk(u);
        let (c_t, c_p) = m.scope(now, |f| f.in_ceil && f.name == u, |r| r.name == u);
        assert_eq!(t.ceiling_count(now, &n), c_t.len() + c_p, "ceiling {u}");
        let late = m
            .fails
            .iter()
            .filter(|f| f.in_ceil && f.name == u && f.late && win(f.t, now))
            .count();
        assert!(
            c_t.len() + c_p <= USERNAME_CEILING + late,
            "ceiling overshoot {u}"
        );
        let (s_t, s_p) = m.scope(now, |f| f.in_soft && f.name == u, |r| r.name == u);
        assert_eq!(t.username_count(now, &n), s_t.len() + s_p, "username {u}");
        for pi in 0..np {
            let p = peer_str(pi);
            let p = p.as_str();
            let addr = p.parse::<IpAddr>().unwrap();
            let (canon, key) = model_peer(addr);
            let peer = Peer::new(addr);
            let (p_t, p_p) = m.scope(
                now,
                |f| f.in_pair && f.name == u && f.ip == canon,
                |r| r.name == u && r.ip == canon,
            );
            assert_eq!(
                t.pair_count(now, &n, &peer),
                p_t.len() + p_p,
                "pair {u} {p}"
            );
            let late = m
                .fails
                .iter()
                .filter(|f| f.in_pair && f.name == u && f.ip == canon && f.late && win(f.t, now))
                .count();
            assert!(
                p_t.len() + p_p <= PAIR_LIMIT + late,
                "pair overshoot {u} {p}"
            );
            let (e_t, e_p) = m.scope(now, |f| f.in_peer && f.peer == key, |r| r.peer == key);
            assert_eq!(t.peer_count(now, peer.key()), e_t.len() + e_p, "peer {p}");
            if key != MKey::Loopback {
                let late = m
                    .fails
                    .iter()
                    .filter(|f| f.in_peer && f.peer == key && f.late && win(f.t, now))
                    .count();
                assert!(e_t.len() + e_p <= PEER_LIMIT + late, "peer overshoot {p}");
            }
        }
    }
    let (g_t, g_p) = m.scope(now, |f| f.in_global, |_| true);
    assert_eq!(t.global_count(now), g_t.len() + g_p, "global");
    assert_eq!(
        t.reservations_in_flight(),
        m.res.iter().filter(|r| r.live).count()
    );
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 100, ..ProptestConfig::default() })]

    /// ACCEPTANCE: for any interleaving of users and peers (IPv4, IPv6, mapped, loopback,
    /// tailnet), reserve, commit, release, time, the clear and the peer charge, the throttle
    /// agrees with the naive model on every decision and `Retry-After`, and no hard scope
    /// exceeds its limit except by the failures recorded late.
    #[test]
    fn throttle_matches_the_naive_model(nu in 1usize..=6, np in 1usize..=30, ops in proptest::collection::vec(op(), 1..400)) {
        run(nu, np, &ops, true);
    }

    /// Without the clear and the peer charge (late commits stay in) the same agreement holds.
    #[test]
    fn throttle_matches_the_model_without_clear_and_charge(nu in 1usize..=6, np in 1usize..=30, ops in proptest::collection::vec(op(), 1..400)) {
        run(nu, np, &ops, false);
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 24, ..ProptestConfig::default() })]

    /// The same agreement in the regime that reaches the ceiling, the soft scopes and the peer
    /// buckets: few names, many peers, little time passing.
    #[test]
    fn throttle_matches_the_model_under_sustained_failures(
        nu in 1usize..=2,
        np in 100usize..=230,
        ops in proptest::collection::vec(heavy_op(), 300..900),
    ) {
        run(nu, np, &ops, true);
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 200, ..ProptestConfig::default() })]

    /// The admission peek agrees with the model (and so with `try_reserve`) after reservations
    /// leaked past their expiry: the oracle expires on its own, the throttle only inside its calls.
    #[test]
    fn the_peek_matches_the_model_around_leaked_reservations(
        ops in proptest::collection::vec(peek_op(), 10..120),
    ) {
        run(6, 1, &ops, true);
    }
}

/// Invariant (a), strict form: when no reservation ever expires, no hard scope is ever over its
/// limit (the overshoot is exactly zero, which is the number of late commits).
#[test]
fn without_expiry_no_hard_scope_is_ever_over_its_limit() {
    proptest!(ProptestConfig { cases: 200, ..ProptestConfig::default() }, |(nu in 1usize..=6, np in 1usize..=30, ops in proptest::collection::vec(op(), 1..300))| {
        let mut t = Throttle::new();
        let mut held: Vec<Reservation> = Vec::new();
        let mut now = T0;
        for o in &ops {
            match o {
                Op::Reserve(u, p) => {
                    if let Ok(r) = t.try_reserve(ts(now), &nk(USERS[*u % nu]), &ip(PEERS[*p % np])) {
                        held.push(r);
                    }
                }
                Op::CommitFail(i) if !held.is_empty() => {
                    let r = held.remove(i % held.len());
                    prop_assert_eq!(t.commit_failure(r, ts(now)), Commit::InTime);
                }
                Op::CommitOk(i) if !held.is_empty() => {
                    let r = held.remove(i % held.len());
                    prop_assert_eq!(t.commit_success(r, ts(now)), Commit::InTime);
                }
                Op::Release(i) if !held.is_empty() => {
                    let r = held.remove(i % held.len());
                    prop_assert_eq!(t.release(r, ts(now)), Commit::InTime);
                }
                // Time moves, but never so far that a held reservation reaches its expiry.
                Op::Advance(i) if held.is_empty() => now += DT[*i],
                _ => {}
            }
            for u in USERS {
                prop_assert!(t.ceiling_count(now, &nk(u)) <= USERNAME_CEILING);
                for p in PEERS {
                    prop_assert!(t.pair_count(now, &nk(u), &ip(p)) <= PAIR_LIMIT);
                }
            }
            for p in PEERS {
                if ip(p).key() != PeerKey::Loopback {
                    prop_assert!(t.peer_count(now, ip(p).key()) <= PEER_LIMIT);
                }
            }
        }
    });
}
