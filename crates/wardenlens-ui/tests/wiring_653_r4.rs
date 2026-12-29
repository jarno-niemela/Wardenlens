//! #653 round 4 (TEST-9): the event socket's wiring is pinned as a whole, not mutant by mutant. `EventLink` and the page
//! wiring that feeds it are wasm only, so no native test can run them; the browser rows of `crates/wardenlens-e2e/tests/
//! revoke_653.rs` run the 4401 paths, and this file closes the rest: every function that drives `event_stream::Identity` (the
//! decision itself is tested natively) and every argument of the two pages' `EventLink::new` calls must read **exactly** as
//! reviewed. A pin is the function's text without comments or whitespace, so a mutant that changes an argument, drops a
//! statement, inverts a guard or swaps two steps is a different text and fails here, whichever it is.
//!
//! When one of these functions is changed on purpose, update its pin in the same commit, and re-run the browser rows
//! (`scripts/gate-ui`): the pin says the text changed, the rows say whether the behaviour still holds.

#![cfg(not(target_arch = "wasm32"))]
#![expect(
    clippy::expect_used,
    clippy::string_slice,
    clippy::arithmetic_side_effects,
    clippy::panic,
    reason = "test code: a missing source file or function must fail the test loudly"
)]

use std::fs;
use std::path::Path;

fn source(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(name);
    fs::read_to_string(&path).expect("a source file of this crate")
}

/// The code of `src` without line comments (doc comments included) and without whitespace.
fn squashed_code(src: &str) -> String {
    src.lines()
        .map(|line| line.split("//").next().unwrap_or(""))
        .flat_map(str::chars)
        .filter(|c| !c.is_whitespace())
        .collect()
}

/// The text from `fn name(` to the `}` that closes its body.
fn function(text: &str, name: &str) -> String {
    let start = text
        .find(&format!("fn{name}("))
        .unwrap_or_else(|| panic!("fn {name} exists"));
    let open = start + text[start..].find('{').expect("a body");
    let mut depth = 0_usize;
    for (i, c) in text[open..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return text[start..=open + i].to_owned();
                }
            }
            _ => {}
        }
    }
    panic!("fn {name} has no end");
}

/// The text from `marker` (ending in `{`) to the `}` that closes its block.
fn block(text: &str, marker: &str) -> String {
    let start = text
        .find(marker)
        .unwrap_or_else(|| panic!("{marker} exists"));
    let open = start + marker.len() - 1;
    let mut depth = 0_usize;
    for (i, c) in text[open..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return text[start..=open + i].to_owned();
                }
            }
            _ => {}
        }
    }
    panic!("{marker} has no end");
}

/// The argument list of the first `EventLink::new(` call, up to its closing parenthesis.
fn event_link_args(text: &str) -> String {
    let marker = "EventLink::new(";
    let from = text.find(marker).expect("the page builds an EventLink") + marker.len();
    let mut depth = 0_usize;
    for (i, c) in text[from..].char_indices() {
        match c {
            '(' | '{' | '[' => depth += 1,
            ')' | '}' | ']' if depth == 0 => return text[from..from + i].to_owned(),
            ')' | '}' | ']' => depth -= 1,
            _ => {}
        }
    }
    panic!("the EventLink::new call has no end");
}

/// (file, function, reviewed text). `EventLink::new(args)` stands for the argument list of that call in the page.
#[rustfmt::skip]
const PINS: &[(&str, &str, &str)] = &[
    (
        "event_link.rs",
        "jitter_thousandths",
        r"fnjitter_thousandths()->u32{(js_sys::Math::random()*1000.0)asu32}",
    ),
    (
        "event_link.rs",
        "new",
        r"fnnew(token_now:implFn()->Option<String>+'static,on_step:implFn(Step)+'static,on_state:implFn(LinkState)+'static,on_signed_out:implFn(Option<&str>)+'static,recheck:implFn()->Pin<Box<dynFuture<Output=Recheck>>>+'static,)->Rc<Self>{Rc::new(Self{alive:Cell::new(true),session:RefCell::new(Session::new()),socket:RefCell::new(None),backoff:RefCell::new(Backoff::new()),waiting:Cell::new(LinkState::Connecting),token_now:Box::new(token_now),identity:RefCell::new(Identity::new()),on_step:Box::new(on_step),on_state:Box::new(on_state),on_signed_out:Box::new(on_signed_out),recheck:Box::new(recheck),})}",
    ),
    (
        "event_link.rs",
        "open",
        r"fnopen(self:&Rc<Self>){if!self.alive.get(){return;}drop(self.socket.borrow_mut().take());lettoken=(self.token_now)();self.identity.borrow_mut().on_connect(token.as_deref());self.session.borrow_mut().on_connect();self.backoff.borrow_mut().on_connect();(self.on_state)(self.waiting.get());leturl=event_socket_url().ok().and_then(|path|{page_origin().and_then(|(protocol,host)|ws_url(&protocol,&host,&path))});letsocket=url.and_then(|url|{leton_text={letlink=Rc::clone(self);move|text:String|link.on_frame(&text)};leton_close={letlink=Rc::clone(self);move|code|link.on_closed(code)};SharedSocket::open(token.as_deref(),&url,MAX_TEXT,on_text,on_close)});letrefused=socket.is_none();*self.socket.borrow_mut()=socket;ifrefused{self.on_closed(CLOSE_NO_FRAME);}}",
    ),
    (
        "event_link.rs",
        "running",
        r"fnrunning(&self)->bool{self.alive.get()}",
    ),
    (
        "event_link.rs",
        "stop",
        r"fnstop(&self){self.alive.set(false);drop(self.socket.borrow_mut().take());}",
    ),
    (
        "event_link.rs",
        "on_closed",
        r"fnon_closed(self:&Rc<Self>,code:u16){if!self.alive.get(){return;}letserver_asked=matchclose_action(code){CloseAction::SignedOut=>{self.on_revoked();return;}CloseAction::Retry{server_asked}=>server_asked,};self.waiting.set(state_after_close(code));letnow=(self.token_now)();ifself.identity.borrow_mut().on_retry_close(code,now.as_deref()){(self.on_state)(self.waiting.get());self.run_recheck();return;}self.reconnect_later(server_asked);}",
    ),
    (
        "event_link.rs",
        "on_revoked",
        r"fnon_revoked(self:&Rc<Self>){letnow=(self.token_now)();letverdict=self.identity.borrow_mut().on_revoke(now.as_deref());matchverdict{Revoke::EndSession=>self.end(),Revoke::Wait=>{}Revoke::Recheck=>{self.waiting.set(LinkState::Connecting);(self.on_state)(LinkState::Connecting);self.run_recheck();}}}",
    ),
    (
        "event_link.rs",
        "run_recheck",
        r"fnrun_recheck(self:&Rc<Self>){letsettled=Rc::new(Cell::new(false));letanswer=Rc::clone(self);letanswered=Rc::clone(&settled);spawn_local(asyncmove{letresult=(answer.recheck)().await;if!answered.replace(true){answer.on_rechecked(result);}});letlink=Rc::clone(self);spawn_local(asyncmove{sleep_ms(RECHECK_TIMEOUT_MS).await;if!settled.replace(true){link.on_rechecked(Recheck::Failed);}});}",
    ),
    (
        "event_link.rs",
        "end",
        r"fnend(&self){self.alive.set(false);letopened_under=self.identity.borrow().opened_under().map(str::to_owned);(self.on_signed_out)(opened_under.as_deref());(self.on_state)(LinkState::SignedOut);}",
    ),
    (
        "event_link.rs",
        "on_rechecked",
        r"fnon_rechecked(self:&Rc<Self>,result:Recheck){if!self.alive.get(){return;}letrecovery=self.identity.borrow_mut().on_recheck(result);matchrecovery{Recovery::Reconnect=>self.open(),Recovery::ReconnectAfterBackoff=>self.reconnect_later(false),Recovery::Ended=>{letnow=(self.token_now)();ifself.identity.borrow().moved_since_recheck(now.as_deref()){self.open();}else{self.alive.set(false);(self.on_state)(LinkState::SignedOut);}}Recovery::Backoff=>{self.waiting.set(LinkState::Connecting);self.recheck_later();}}}",
    ),
    (
        "event_link.rs",
        "recheck_later",
        r"fnrecheck_later(self:&Rc<Self>){(self.on_state)(self.waiting.get());letdelay=self.next_delay(false);letlink=Rc::clone(self);spawn_local(asyncmove{sleep_ms(delay).await;if!link.running(){return;}letnow=(link.token_now)();link.identity.borrow_mut().begin_recheck(now.as_deref());link.run_recheck();});}",
    ),
    (
        "event_link.rs",
        "next_delay",
        r"fnnext_delay(&self,server_asked:bool)->i32{letjitter=jitter_thousandths();letdelay=self.backoff.borrow_mut().on_close(server_asked,now_ms(),jitter);i32::try_from(delay).unwrap_or(i32::MAX)}",
    ),
    (
        "event_link.rs",
        "reconnect_later",
        r"fnreconnect_later(self:&Rc<Self>,server_asked:bool){(self.on_state)(self.waiting.get());letdelay=self.next_delay(server_asked);letlink=Rc::clone(self);spawn_local(asyncmove{sleep_ms(delay).await;link.open();});}",
    ),
    (
        "event_link.rs",
        "on_frame",
        r"fnon_frame(&self,text:&str){if!self.alive.get(){return;}self.identity.borrow_mut().on_frame();letstep=self.session.borrow_mut().on_text(text);matchstep{Step::Nothing=>{}Step::Snapshot{..}=>{self.waiting.set(LinkState::Connecting);self.backoff.borrow_mut().on_snapshot(now_ms());(self.on_state)(LinkState::Live);(self.on_step)(step);}Step::Event(_)=>(self.on_step)(step),}}",
    ),
    (
        "session.rs",
        "impl StateCell for RwSignal",
        r"implStateCellforleptos::prelude::RwSignal<SessionState>{fnread(&self)->Option<SessionState>{useleptos::prelude::GetUntracked;self.try_get_untracked()}fnmodify(&self,change:implFnOnce(&SessionState)->SessionState){useleptos::prelude::Update;let_=self.try_update(|state|*state=change(state));}}",
    ),
    (
        "session.rs",
        "authed_client",
        r"fnauthed_client(session:leptos::prelude::RwSignal<SessionState>,)->crate::api::resilience::SessionClient<crate::web::FetchTransport,leptos::prelude::RwSignal<SessionState>,>{crate::api::resilience::SessionClient::new(crate::web::FetchTransport,session)}",
    ),
    (
        "session.rs",
        "session_token",
        r"fnsession_token(session:leptos::prelude::RwSignal<SessionState>)->Option<String>{useleptos::prelude::GetUntracked;session.try_get_untracked().and_then(|state|state.csrf_token())}",
    ),
    (
        "session.rs",
        "recheck_session",
        r"fnrecheck_session(session:leptos::prelude::RwSignal<SessionState>,)->crate::event_stream::Recheck{letresult=authed_client(session).get::<Bootstrap>(&crate::api::ops::GET_SESSION,&[],&[]).await;crate::event_stream::Recheck::from_result(&result)}",
    ),
    (
        "session.rs",
        "end_session_from",
        r"fnend_session_from(session:leptos::prelude::RwSignal<SessionState>,captured:Option<&str>,){useleptos::prelude::Update;let_=session.try_update(|state|*state=state.after_unauthenticated_from(captured));}",
    ),
    (
        "recent_page.rs",
        "end_session_on_revoke",
        r"fnend_session_on_revoke(ctx:Ctx,captured:Option<&str>){end_session_from(ctx.session,captured);}",
    ),
    (
        "live.rs",
        "EventLink::new(args)",
        r"move||session_token(session),{letlink=Rc::clone(&link);move|step|{iflink.alive.get(){on_motion_step(&link,motions,session,&step);}}},{letlink=Rc::clone(&link);move|state|{link.synced.set(state==LinkState::Live);let_=feed_live.try_set(state);}},move|opened_under|end_session_from(session,opened_under),move||Box::pin(recheck_session(session)),",
    ),
    // What the live page's step closure did itself until #829.
    (
        "live.rs",
        "on_motion_step",
        r"fnon_motion_step(link:&Rc<MotionLink>,m:Motions,session:RwSignal<SessionState>,step:&Step){ifletStep::Event(event)=step{lettold=m.store.try_update(|s|s.take_live(event));letSome(told)=toldelse{return;};iftold.recap{let_=m.ledger.try_update(|g|g.defer(&event.camera,event.id,monotonic_ms()));}iftold.waits{let(camera,id)=(event.camera.clone(),event.id);spawn_local(asyncmove{sleep_ms(PENDING_WAIT_MS).await;let_=m.store.try_update(|s|s.reveal(&camera,id));});}return;}ifletStep::Snapshot{requery:true,..}=step{link.listings.borrow_mut().missed();}ifm.store.try_update(|s|s.apply_step(step))==Some(true){list_motion(link,m,session,Pass::First);}}",
    ),
    (
        "recent_page.rs",
        "EventLink::new(args)",
        r"move||session_token(session),{letlink=Rc::clone(&link);move|step|on_step(&link,ctx,step)},move|state|{let_=ctx.live.try_set(state);},move|opened_under|end_session_on_revoke(ctx,opened_under),move||Box::pin(recheck_session(session)),",
    ),
];

fn actual(file: &str, name: &str) -> String {
    let text = squashed_code(&source(file));
    if name == "EventLink::new(args)" {
        event_link_args(&text)
    } else if name == "impl StateCell for RwSignal" {
        // The browser's session cell (#542): `read` is untracked and must stay `try_get_untracked` (a `None` here drops the
        // CSRF header of every call, which no native test would notice), `modify` must stay `try_update`.
        block(
            &text,
            "implStateCellforleptos::prelude::RwSignal<SessionState>{",
        )
    } else {
        function(&text, name)
    }
}

/// Every pinned function reads as reviewed. One row per function or call, so a failure names it.
#[test]
fn every_function_of_the_event_socket_wiring_reads_as_reviewed() {
    let mut changed = Vec::new();
    for (file, name, want) in PINS {
        let got = actual(file, name);
        if got != *want {
            changed.push(format!(
                "{file}: {name}\n  reviewed: {want}\n  now:      {got}"
            ));
        }
    }
    assert!(changed.is_empty(), "{}", changed.join("\n"));
}

/// The pins cover what they claim: each is a non-empty function text or argument list, and every function of the two files
/// that the wiring is made of is among them (a function added to `event_link.rs` without a pin fails here).
#[test]
fn every_function_of_event_link_has_a_pin() {
    let text = squashed_code(&source("event_link.rs"));
    let mut declared = Vec::new();
    let mut rest = text.as_str();
    while let Some(at) = rest.find("fn") {
        let tail = &rest[at + 2..];
        if let Some(end) = tail.find('(') {
            let name = &tail[..end];
            // A real function name: identifier characters only (the `fn` of a `Fn(` bound is followed by `(` at once).
            if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                declared.push(name.to_owned());
            }
        }
        rest = tail;
    }
    assert!(declared.len() > 3, "{declared:?}");
    for name in &declared {
        assert!(
            PINS.iter()
                .any(|(f, n, _)| *f == "event_link.rs" && n == name),
            "event_link.rs: fn {name} has no pin in PINS"
        );
    }
    for (file, name, want) in PINS {
        assert!(want.len() > 8, "{file}: {name} is pinned to nothing");
    }
}

/// The pages start the link they build, keep it for their cleanup and stop it there. Dropping any of the three statements
/// leaves a page with no socket, or one that outlives it.
#[test]
fn both_pages_open_keep_and_stop_their_link() {
    for page in ["live.rs", "recent_page.rs"] {
        let text = squashed_code(&source(page));
        let new = text.find("EventLink::new(").expect("the link is built");
        let open = text.find("events.open();").expect("the link is opened");
        let keep = text
            .find("=StoredValue::new_local(Some(events));")
            .expect("the link is kept");
        let stop = text
            .find("{ifletSome(events)=slot.take(){events.stop();}}")
            .expect("the link is stopped in the cleanup");
        assert!(new < open && new < keep && keep < stop, "{page}");
        assert!(
            text.contains("letsocket=StoredValue::new_local(Some(events));"),
            "{page}: the cleanup stops the stored link"
        );
        assert!(
            text.contains("let_=socket.try_update_value(|slot|{ifletSome(events)=slot.take(){events.stop();}});"),
            "{page}: the cleanup takes the stored link and stops it"
        );
    }
}

/// The two constants the driver reads: the close code a refused socket is reported as (`1006`, a retried close: any other code
/// changes what the page shows or ends) and the re-check timeout (10 s, ADR 0007 section 9; `0` fails every re-check).
#[test]
fn the_constants_of_the_event_link_are_as_reviewed() {
    for (file, line) in [
        // #657: the close code moved to `event_stream.rs`, where `Identity::on_retry_close` reads it, and the number of
        // refused closes that start a re-check is there too (ADR 0007 section 9).
        ("event_stream.rs", "pubconstCLOSE_NO_FRAME:u16=1006;"),
        ("event_stream.rs", "pubconstREFUSED_RECHECK_AFTER:u32=2;"),
        ("event_link.rs", "constRECHECK_TIMEOUT_MS:i32=10_000;"),
    ] {
        let text = squashed_code(&source(file));
        assert!(text.contains(line), "{file}: {line}");
    }
}
