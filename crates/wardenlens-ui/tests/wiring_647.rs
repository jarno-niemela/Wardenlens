//! #647 (TEST-9): a `401` on a live stream tile ends the session at once, under the token the connection was opened
//! under. The tile's glue (`player.rs`) is wasm only, so no native test runs it; the pure decisions are tested natively
//! (`stream::plan_tests`: which ends and which answers end the session; `session::tests`: a late `401` of an old token
//! ends nothing), the browser row of `crates/wardenlens-e2e/tests/tile_401_647.rs` runs the HTTP path, and this file pins
//! the chain between them as a whole, as `wiring_653_r4.rs` does for the event socket: each function of it must read
//! **exactly** as reviewed (comments and whitespace aside), so a mutant that reads the token at page build, drops the
//! `end_session_from` call, ends under another token, or maps the `401` answer to a plain stop is a different text.
//!
//! When one of these functions is changed on purpose, update its pin in the same commit and re-run the browser rows.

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

/// The text of the `nth` (from 0) `TileStream::new(` call in `text`, up to its closing parenthesis.
fn tile_stream_args(text: &str, nth: usize) -> String {
    let marker = "TileStream::new(";
    let from = text
        .match_indices(marker)
        .nth(nth)
        .expect("the page builds a TileStream")
        .0
        + marker.len();
    let mut depth = 0_usize;
    for (i, c) in text[from..].char_indices() {
        match c {
            '(' | '{' | '[' => depth += 1,
            ')' | '}' | ']' if depth == 0 => return text[from..from + i].to_owned(),
            ')' | '}' | ']' => depth -= 1,
            _ => {}
        }
    }
    panic!("the TileStream::new call has no end");
}

/// (file, function, reviewed text).
#[rustfmt::skip]
const PINS: &[(&str, &str, &str)] = &[
    (
        "player.rs",
        "session_loop",
        r"fnsession_loop(inner:Rc<Inner>,generation:u32){letmutrecovered=false;letmutrefetched:Option<String>=None;loop{if!inner.current(generation){return;}inner.set_status(Status::Connecting);letSome(transport)=next_transport(&inner,generation).awaitelse{return;};inner.set_transport(transport);letprofile=inner.escalation.borrow().profile();letopened_under=refetched.take().or_else(||session_token(inner.session));letoutcome=matchtransport{Transport::Http=>{run_http(&inner,generation,profile,HttpSlot::take(),opened_under.clone(),).await}Transport::Ws=>run_ws(&inner,generation,profile).await,};if!inner.current(generation){return;}inner.close_connection();if!matches!(outcome,Outcome::CsrfStale){recovered=false;}letwait_ms=matchoutcome{Outcome::CsrfStale=>{letSome(fresh)=csrf_step(&inner,generation,&mutrecovered,opened_under.as_deref()).awaitelse{return;};refetched=Some(fresh);continue;}Outcome::UseWs=>{inner.forced_ws.set(true);continue;}Outcome::Stop=>{inner.set_status(Status::Failed);return;}Outcome::SessionEnded=>{matchauth_ended(&inner,generation,opened_under.as_deref()).await{AuthEnd::Reconnect=>continue,AuthEnd::Over=>return,}}Outcome::Retry{after_secs}=>{retry_wait_ms(after_secs,jittered(&inner))}Outcome::Ended{reason,media_ms}=>{inner.backoff.borrow_mut().connection_ended(media_ms);inner.escalation.borrow_mut().on_end(reason,monotonic_ms());ifends_session(reason){matchauth_ended(&inner,generation,opened_under.as_deref()).await{AuthEnd::Reconnect=>continue,AuthEnd::Over=>return,}}jittered(&inner)}};inner.set_status(Status::Retrying);sleep_ms(i32::try_from(wait_ms).unwrap_or(i32::MAX)).await;}}",
    ),
    (
        "player.rs",
        "next_transport",
        r"fnnext_transport(inner:&Inner,generation:u32)->Option<Transport>{letknown=page_capabilities(inner.session).await;if!inner.current(generation){returnNone;}letclass=ifinner.forced_ws.get(){Class::Remote}else{Class::Local};Some(pick_transport_with(page_protocol(),class,HTTP_OPEN.with(Cell::get),known,))}",
    ),
    (
        "player.rs",
        "page_capabilities",
        r"fnpage_capabilities(session:RwSignal<SessionState>)->Capabilities{lettoken=session_token(session);letstep=CAPABILITIES.with(|c|c.borrow_mut().ask(token.as_deref(),monotonic_ms()));letwaiting=matchstep{Step::Use(known)=>returnknown,Step::Wait=>CAPABILITIES_WAIT.with(|slot|slot.borrow().clone()),Step::Fetch(ticket)=>{letpromise=start_capabilities_fetch(session,ticket);CAPABILITIES_WAIT.with(|slot|*slot.borrow_mut()=Some(promise.clone()));Some(promise)}};ifletSome(waiting)=waiting{let_=JsFuture::from(waiting).await;}CAPABILITIES.with(|c|c.borrow().known())}",
    ),
    (
        "player.rs",
        "start_capabilities_fetch",
        r"fnstart_capabilities_fetch(session:RwSignal<SessionState>,ticket:u32)->js_sys::Promise{letwake:Rc<RefCell<Option<js_sys::Function>>>=Rc::new(RefCell::new(None));letpromise=js_sys::Promise::new(&mut|resolve,_reject|{*wake.borrow_mut()=Some(resolve);});letsettle={letwake=Rc::clone(&wake);Rc::new(move|outcome:Result<Capabilities,Failure>|{letcounted=CAPABILITIES.with(|c|c.borrow_mut().settle(ticket,outcome,monotonic_ms()));ifcounted&&letSome(resolve)=wake.borrow().as_ref(){let_=resolve.call0(&wasm_bindgen::JsValue::UNDEFINED);}ifcounted{tell_capabilities_watchers();}})};letcontroller=web_sys::AbortController::new().ok();letclient=authed_client_abortable(session,controller.as_ref().map(web_sys::AbortController::signal),);{letsettle=Rc::clone(&settle);spawn_local(asyncmove{letoutcome=matchclient.get::<serde_json::Value>(&GET_LIVE_CAPABILITIES,&[],&[]).await{Ok(document)=>Ok(Capabilities::from_value(&document)),Err(error)=>Err(Failure::of(&error)),};settle(outcome);});}spawn_local(asyncmove{sleep_ms(CAPABILITIES_TIMEOUT_MS).await;settle(Err(Failure::Transient));ifletSome(controller)=&controller{controller.abort();}});promise}",
    ),
    (
        "player.rs",
        "auth_ended",
        r"fnauth_ended(inner:&Inner,generation:u32,opened_under:Option<&str>)->AuthEnd{let(mutend,first)=TileAuthEnd::begin(opened_under,session_token(inner.session).as_deref());iffirst==TileAuth::EndSession{end_session_from(inner.session,opened_under);inner.set_status(Status::Failed);returnAuthEnd::Over;}loop{letresult=recheck_timed(inner.session).await;if!inner.current(generation){returnAuthEnd::Over;}matchend.on_recheck(result,session_token(inner.session).as_deref()){TileNext::Reconnect=>returnAuthEnd::Reconnect,TileNext::Over=>{inner.set_status(Status::Failed);returnAuthEnd::Over;}TileNext::Again=>{inner.set_status(Status::Retrying);sleep_ms(i32::try_from(jittered(inner)).unwrap_or(i32::MAX)).await;if!inner.current(generation){returnAuthEnd::Over;}end.recheck_again(session_token(inner.session).as_deref());}}}}",
    ),
    (
        "player.rs",
        "recheck_timed",
        r"fnrecheck_timed(session:RwSignal<SessionState>)->Recheck{letsettled:Rc<Cell<Option<Recheck>>>=Rc::new(Cell::new(None));letwake:Rc<RefCell<Option<js_sys::Function>>>=Rc::new(RefCell::new(None));letwaiting=js_sys::Promise::new(&mut|resolve,_reject|{*wake.borrow_mut()=Some(resolve);});letsettle=|settled:&Cell<Option<Recheck>>,wake:&RefCell<Option<js_sys::Function>>,result|{ifsettled.get().is_none(){settled.set(Some(result));ifletSome(resolve)=wake.borrow().as_ref(){let_=resolve.call0(&wasm_bindgen::JsValue::UNDEFINED);}}};{let(settled,wake)=(Rc::clone(&settled),Rc::clone(&wake));spawn_local(asyncmove{letresult=recheck_session(session).await;settle(&settled,&wake,result);});}{let(settled,wake)=(Rc::clone(&settled),Rc::clone(&wake));spawn_local(asyncmove{sleep_ms(RECHECK_TIMEOUT_MS).await;settle(&settled,&wake,Recheck::Failed);});}let_=JsFuture::from(waiting).await;settled.get().unwrap_or(Recheck::Failed)}",
    ),
    (
        "player.rs",
        "refused",
        r"fnrefused(response:&web_sys::Response)->Outcome{let(code,retry_after)=read_refusal(response).await;ifmedia_csrf_stale(response.status(),code.as_deref()){returnOutcome::CsrfStale;}letretry_after=retry_after.as_deref().and_then(parse_retry_after);matchanswer(response.status(),code.as_deref(),retry_after){Answer::UseWs=>Outcome::UseWs,Answer::Retry{after_secs}=>Outcome::Retry{after_secs},Answer::SessionEnded=>Outcome::SessionEnded,Answer::Stream|Answer::Refused(_)=>Outcome::Stop,}}",
    ),
    (
        "player.rs",
        "run_http",
        r#"fnrun_http(inner:&Rc<Inner>,generation:u32,profile:Profile,slot:HttpSlot,opened_under:Option<String>,)->Outcome{*inner.http_slot.borrow_mut()=Some(slot.share());let_slot=slot;let(Some(url),Some(window))=(live_url(LiveStream::Http,&inner.camera,profile),web_sys::window(),)else{returnOutcome::Stop;};letOk(controller)=AbortController::new()else{returnOutcome::Stop;};letinit=request_init(&controller,opened_under);*inner.abort.borrow_mut()=Some(controller);letresponse=JsFuture::from(window.fetch_with_str_and_init(&url,&init)).await;if!inner.current(generation){returnOutcome::Stop;}letSome(response)=response.ok().and_then(|v|v.dyn_into::<web_sys::Response>().ok())else{returnlost(0);};letstatus=response.status();ifstatus!=200{returnrefused(&response).await;}letmime=response.headers().get("content-type").ok().flatten();let(Some(mime),Some(body))=(mime,response.body())else{returnlost(0);};if!inner.current(generation){returnOutcome::Stop;}letSome(pipe)=Pipe::new(&inner.video,&mime)else{returnOutcome::Stop;};*inner.pipe.borrow_mut()=Some(pipe);letreader:ReadableStreamDefaultReader=body.get_reader().unchecked_into();letmutboxes=BoxReader::new();letmutmedia=MediaClock::new();loop{letread=JsFuture::from(reader.read()).await;if!inner.current(generation){returnOutcome::Stop;}letSome((done,bytes))=read.ok().map(|r|read_result(&r))else{break;};ifdone{break;}letpushed=boxes.push(&bytes);forunitinpushed.units{media.unit(&unit,monotonic_ms());if!feed(inner,unit){returnlost(media.elapsed(monotonic_ms()));}}ifletSome(ended)=pushed.ended{returnOutcome::Ended{reason:ended.reason,media_ms:media.elapsed(monotonic_ms()),};}}Outcome::Ended{reason:boxes.finish().reason,media_ms:media.elapsed(monotonic_ms()),}}"#,
    ),
    (
        "live.rs",
        "TileStream::new(args)",
        r"video,id.clone(),tile_profile(has_sub),has_sub,playback.session,status,transport,",
    ),
    (
        "live.rs",
        "TileStream::new(args) full screen",
        r"video,id.clone(),Profile{stream:Role::Main,mode:Mode::All,},cameras.with_untracked(|c|{c.iter().find(|x|x.id==id).is_some_and(|c|c.streams.sub.is_some())}),playback.session,status,transport,",
    ),
];

fn actual(file: &str, name: &str) -> String {
    let text = squashed_code(&source(file));
    if name == "TileStream::new(args)" {
        tile_stream_args(&text, 0)
    } else if name == "TileStream::new(args) full screen" {
        tile_stream_args(&text, 1)
    } else {
        function(&text, name)
    }
}

/// Every pinned function reads as reviewed. One row per function or call, so a failure names it.
#[test]
fn every_function_of_the_tile_session_chain_reads_as_reviewed() {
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
