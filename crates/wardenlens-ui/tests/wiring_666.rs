//! #666 (TEST-9): the media fetchers recover from `403 csrf_failed` (a rotated CSRF key) once: one bootstrap re-fetch through
//! `SessionClient::recover_csrf`, one repeat with the re-fetched token, never a loop. The fetchers are wasm only, so no
//! native test runs them: the decision (`media_csrf_stale`) and the re-fetch (`recover_csrf`) are tested natively
//! (`tests/media_csrf_666.rs`), the browser rows of `crates/wardenlens-e2e/tests/csrf_recovery_542.rs` run the paths, and
//! this file pins the wiring between them as `wiring_647.rs` does for the tile chain: each function must read **exactly**
//! as reviewed (comments and whitespace aside), so a mutant that drops the `recovered.is_none()` guard (a loop), repeats
//! with the old token, skips the re-fetch, or forgets to end the session on a `401` of the repeat is a different text.
//! (`player.rs::session_loop` and `refused`, the tile's other half, are pinned in `wiring_647.rs`.)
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

/// (file, function, reviewed text).
#[rustfmt::skip]
const PINS: &[(&str, &str, &str)] = &[
    (
        "recorded.rs",
        "fetch_media",
        r"fnfetch_media(url:&str,source:&ClipSource<'_>,slot:&RefCell<Option<AbortController>>,current:&dynFn()->bool,how:ClipUse,)->Result<(web_sys::Blob,ClipInfo),Notice>{letwindow=web_sys::window().ok_or(Notice::Failed)?;letmutretries=0;letmutrecovered:Option<(Option<String>,String)>=None;loop{if!current(){returnErr(Notice::None);}letcontroller=AbortController::new().map_err(|_|Notice::Failed)?;letsent_token=match&recovered{Some((_,fresh))=>Some(fresh.clone()),None=>(source.csrf)(),};letend_session=||{end_session_from(source.session,sent_token.as_deref());ifletSome((first,_))=&recovered{end_session_from(source.session,first.as_deref());}};letinit=request_init(&controller,sent_token.clone());*slot.borrow_mut()=Some(controller.clone());letfetched=JsFuture::from(window.fetch_with_str_and_init(url,&init)).await;letresponse=fetched.ok().and_then(|v|v.dyn_into::<web_sys::Response>().ok());if!current(){returnErr(abandon(response.as_ref(),&controller,end_session));}letresponse=response.ok_or(Notice::Failed)?;letstatus=response.status();ifstatus==200{letread=read_clip(&response,current).await;ifread.is_err(){controller.abort();}returnread;}let(code,retry_header)=read_refusal(&response).await;ifanswer(status,code.as_deref(),None)==Answer::SessionEnded{end_session();ifcurrent(){returnErr(Notice::Failed);}controller.abort();returnErr(Notice::None);}if!current(){controller.abort();returnErr(Notice::None);}ifrecovered.is_none()&&media_csrf_stale(status,code.as_deref()){matchrecover_media_token(source,sent_token.as_deref(),current,&controller).await{MediaStep::Repeat(fresh)=>{recovered=Some((sent_token.clone(),fresh));continue;}MediaStep::End(notice)=>returnErr(notice),MediaStep::Refused=>{}}}ifletClipUse::Export{touches_archive}=how&&letSome(notice)=archive_refusal(touches_archive,status,retry_header.as_deref()){returnErr(notice);}letretry_after=retry_header_secs(retry_header.as_deref());letreply=answer(status,code.as_deref(),retry_after);ifletSome(after_secs)=retry_wait_secs(status,reply,retries,retry_after){retries=retries.saturating_add(1);sleep_ms(i32::try_from(after_secs.saturating_mul(1000)).unwrap_or(i32::MAX)).await;continue;}returnErr(matchhow{ClipUse::Export{..}=>export_notice(status,code.as_deref(),reply),ClipUse::Play|ClipUse::Save=>notice_for(status,code.as_deref(),reply),});}}",
    ),
    (
        "recorded.rs",
        "recover_media_token",
        r"fnrecover_media_token(source:&ClipSource<'_>,sent:Option<&str>,current:&dynFn()->bool,controller:&AbortController,)->MediaStep{matchauthed_client(source.session).recover_csrf(sent).await{Recovery::Fresh(fresh)=>MediaStep::Repeat(fresh.expose().to_owned()),Recovery::SessionEnded|Recovery::Failedif!current()=>{controller.abort();MediaStep::End(Notice::None)}Recovery::SessionEnded=>MediaStep::End(Notice::Failed),Recovery::Failed=>MediaStep::Refused,}}",
    ),
    (
        "recorded.rs",
        "abandon",
        r"fnabandon(response:Option<&web_sys::Response>,controller:&AbortController,end_session:implFnOnce(),)->Notice{ifletSome(response)=response&&answer(response.status(),None,None)==Answer::SessionEnded{end_session();}controller.abort();Notice::None}",
    ),
    (
        "player.rs",
        "csrf_step",
        r"fncsrf_step(inner:&Inner,generation:u32,recovered:&mutbool,opened_under:Option<&str>,)->Option<String>{letfresh=if*recovered{None}else{*recovered=true;recover_tile_token(inner,opened_under).await};if!inner.current(generation){returnNone;}iffresh.is_none(){inner.set_status(Status::Failed);}fresh}",
    ),
    (
        "player.rs",
        "recover_tile_token",
        r"fnrecover_tile_token(inner:&Inner,opened_under:Option<&str>)->Option<String>{matchauthed_client(inner.session).recover_csrf(opened_under).await{Recovery::Fresh(fresh)=>Some(fresh.expose().to_owned()),Recovery::SessionEnded|Recovery::Failed=>None,}}",
    ),
];

/// Every pinned function reads as reviewed. One row per function, so a failure names it.
#[test]
fn every_function_of_the_media_recovery_reads_as_reviewed() {
    let mut changed = Vec::new();
    for (file, name, want) in PINS {
        let got = function(&squashed_code(&source(file)), name);
        if got != *want {
            changed.push(format!(
                "{file}: {name}\n  reviewed: {want}\n  now:      {got}"
            ));
        }
    }
    assert!(changed.is_empty(), "{}", changed.join("\n"));
}

/// #672: a clip request superseded while its bootstrap re-fetch was in flight shows no notice. Whatever the re-fetch gave
/// (a `401`, or nothing: `Recovery::Failed`), `recover_media_token` checks `current()` first, aborts its own controller and
/// ends the request with `Notice::None`, before `fetch_media` can hand the refusal to `notice_for`.
#[test]
fn a_clip_superseded_during_the_refetch_is_not_given_a_notice() {
    let code = squashed_code(&source("recorded.rs"));
    let recover = function(&code, "recover_media_token");
    let arm = "Recovery::SessionEnded|Recovery::Failedif!current()=>{controller.abort();MediaStep::End(Notice::None)}Recovery::SessionEnded=>MediaStep::End(Notice::Failed),Recovery::Failed=>MediaStep::Refused,";
    assert!(
        recover.contains(arm),
        "a superseded request must end quietly, whichever way the re-fetch went: {recover}"
    );
}

/// #672: the tile's repeat is opened under the token the re-fetch returned, once. The loop reads it with `take()` before the
/// page's token (so a later connection reads the page again), sets it from `csrf_step`'s `Some` and never from the page,
/// and `csrf_step` checks the generation between the re-fetch and any write of the shared status.
#[test]
fn the_tile_repeat_is_opened_under_the_refetched_token_once() {
    let code = squashed_code(&source("player.rs"));
    let looped = function(&code, "session_loop");
    for part in [
        "letmutrefetched:Option<String>=None;",
        "letopened_under=refetched.take().or_else(||session_token(inner.session));",
        "csrf_step(&inner,generation,&mutrecovered,opened_under.as_deref()).awaitelse{return;};refetched=Some(fresh);continue;",
    ] {
        assert!(
            looped.contains(part),
            "session_loop lost `{part}`: {looped}"
        );
    }
    let step = function(&code, "csrf_step");
    assert!(
        step.contains("recover_tile_token(inner,opened_under).await};if!inner.current(generation){returnNone;}iffresh.is_none(){inner.set_status(Status::Failed);}fresh"),
        "{step}"
    );
    let recover = function(&code, "recover_tile_token");
    assert!(
        recover.contains("Recovery::Fresh(fresh)=>Some(fresh.expose().to_owned())"),
        "{recover}"
    );
}
