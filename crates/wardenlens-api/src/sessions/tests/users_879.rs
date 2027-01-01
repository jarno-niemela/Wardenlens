//! Users over the API (ADR 0020 section 4, #879), over the whole router. That the store decides
//! inside its transaction is tested in `wardenlens-index` and, through the routes, in
//! `wardenlens-cli`.

use super::confirm_879::{VERIFY, error_of, is_fresh};
use super::layer_293::{concrete, full_app, to};
use super::*;
use crate::access::{Access, ROUTES, WhileMustChange};
use crate::tests::{capture, captured};

const USERS: &str = "/api/v1/users";
const ALICE: &str = "/api/v1/users/1";
const ALICE_PW: &str = "/api/v1/users/1/password";
const KEEP: &str = r#"{"remove_passkeys":false,"revoke_keys":false}"#;

/// An admin with a fresh check.
struct Admin {
    login: Login,
    token: String,
}

async fn admin(h: &Harness, app: &Router) -> Admin {
    let login = log_in(h, "root").await;
    let r = unsafe_headers(req(Method::POST, VERIFY), &login)
        .json(&format!(r#"{{"password":"{PW}"}}"#));
    let body = json_of(to(app, r).await).await;
    let token = body["fresh_token"].as_str().unwrap().to_owned();
    assert!(is_fresh(app, &login, &token).await);
    Admin { login, token }
}

impl Admin {
    fn req(&self, method: Method, uri: &'static str) -> Req {
        unsafe_headers(req(method, uri), &self.login).h("x-wardenlens-fresh", self.token.clone())
    }
    fn get(&self, uri: &'static str) -> Req {
        with_session(req(Method::GET, uri), &self.login)
    }
}

/// The four changes, each with a body that works.
fn changes(a: &Admin) -> Vec<Req> {
    vec![
        a.req(Method::POST, USERS)
            .json(r#"{"name":"carol","role":"viewer"}"#),
        a.req(Method::PATCH, ALICE).json(r#"{"role":"admin"}"#),
        a.req(Method::POST, ALICE_PW).json(KEEP),
        a.req(Method::DELETE, ALICE),
    ]
}

/// Everything a change could write.
fn state(h: &Harness) -> String {
    h.fake.with(|d| {
        let users = d.users.iter().map(|u| {
            let hash = u.password_hash.expose();
            format!("{u:?} {hash}")
        });
        let sessions = d.sessions.iter().map(|s| format!("{:?}", s.user_id));
        users.chain(sessions).collect::<Vec<_>>().join("\n")
    })
}

#[tokio::test]
async fn a_viewer_reaches_no_user_route() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let alice = log_in(&h, "alice").await;
    let before = state(&h);
    for r in ROUTES.iter().filter(|r| r.path.starts_with(USERS)) {
        let path = Box::leak(r.path.replace("{id}", "2").into_boxed_str());
        let sent = unsafe_headers(req(r.method.clone(), path), &alice).json("{}");
        let got = error_of(to(&app, sent).await).await;
        assert_eq!(got, (403, "forbidden".to_owned()), "{} {path}", r.method);
    }
    assert_eq!(state(&h), before);
}

#[tokio::test]
async fn each_change_needs_the_csrf_header_and_a_fresh_check() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let a = admin(&h, &app).await;
    let before = state(&h);
    let without = |name: &str| {
        let keep = move |mut r: Req| {
            r.headers.retain(|(k, _)| *k != name);
            r
        };
        changes(&a).into_iter().map(keep).collect::<Vec<_>>()
    };
    for r in without("x-wardenlens-fresh") {
        let got = error_of(to(&app, r).await).await;
        assert_eq!(got, (403, "fresh_check_required".to_owned()));
    }
    for r in without("x-wardenlens-csrf") {
        let got = error_of(to(&app, r).await).await;
        assert_eq!(got, (403, "csrf_failed".to_owned()));
    }
    assert_eq!(state(&h), before);
    for (r, want) in changes(&a).into_iter().zip([201, 200, 200, 204]) {
        let what = format!("{} {}", r.method, r.uri);
        let resp = to(&app, r).await;
        assert_eq!(resp.status().as_u16(), want, "{what}");
        assert_eq!(resp.headers()[CACHE_CONTROL], "no-store", "{what}");
    }
}

#[tokio::test]
async fn an_added_user_logs_in_with_the_password_that_was_shown_once() {
    capture();
    let h = harness();
    let app = full_app(&h, ROUTES);
    let a = admin(&h, &app).await;
    // Spaces around the name are ignored, as at the login.
    let r = a
        .req(Method::POST, USERS)
        .json(r#"{"name":" carol\n","role":"viewer"}"#);
    let resp = to(&app, r).await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let body = json_of(resp).await;
    assert_eq!(
        body["user"],
        serde_json::json!({
            "id": 3, "name": "carol", "role": "viewer", "disabled": false, "created_at_ms": T0,
            "must_change_password": true, "password_enabled": true, "passkeys": 0,
            "active_keys": 0, "active_logins": 0,
        })
    );
    let password = body["password"].as_str().unwrap();
    assert_eq!(password.len(), 23);
    let resp = send(&h, login_req("carol", password)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(json_of(resp).await["must_change_password"], true);
    // Neither the list nor the log has it, nor the token of the check.
    let list = body_of(to(&app, a.get(USERS)).await).await;
    assert!(
        !list.contains(password) && !list.contains("argon2"),
        "{list}"
    );
    let list: Value = serde_json::from_str(&list).unwrap();
    assert_eq!(list["users"][2]["name"], "carol");
    assert_eq!(list["users"][2]["active_logins"], 1);
    let log = captured();
    assert!(log.contains("user added"));
    assert!(!log.contains(password) && !log.contains(&a.token));
}

#[tokio::test]
async fn a_name_that_cannot_be_is_422_and_a_taken_one_409() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let a = admin(&h, &app).await;
    let before = state(&h);
    let add = |name: &str| {
        let body = serde_json::json!({ "name": name, "role": "viewer" });
        a.req(Method::POST, USERS).json(&body.to_string())
    };
    // The login makes capitals small; here they are refused, so the shown name is the stored one.
    for name in [
        "",
        "  ",
        "Carol",
        "car ol",
        "-carol",
        "c\u{e4}rol",
        &"c".repeat(33),
    ] {
        let got = error_of(to(&app, add(name)).await).await;
        assert_eq!(got, (422, "invalid_name".to_owned()), "{name:?}");
    }
    let got = error_of(to(&app, add("alice")).await).await;
    assert_eq!(got, (409, "name_taken".to_owned()));
    assert_eq!(state(&h), before);
}

#[tokio::test]
async fn a_change_shows_the_user_as_they_are_now_and_ends_their_logins() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let a = admin(&h, &app).await;
    let steps = [
        (r#"{"role":"viewer"}"#, "viewer", false, 1),
        (r#"{"disabled":false}"#, "viewer", false, 1),
        (r#"{"role":"admin"}"#, "admin", false, 0),
        (r#"{"disabled":true}"#, "admin", true, 0),
        (r#"{"disabled":true}"#, "admin", true, 0),
        (r#"{"disabled":false}"#, "admin", false, 0),
    ];
    log_in(&h, "alice").await;
    for (body, role, disabled, logins) in steps {
        let resp = to(&app, a.req(Method::PATCH, ALICE).json(body)).await;
        assert_eq!(resp.status(), StatusCode::OK, "{body}");
        let u = json_of(resp).await;
        assert_eq!(u["role"], role, "{body}");
        assert_eq!(u["disabled"], disabled, "{body}");
        assert_eq!(u["active_logins"], logins, "{body}");
    }
    log_in(&h, "alice").await;
    let resp = to(&app, a.req(Method::DELETE, ALICE)).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert_eq!(h.fake.with(|d| (d.users.len(), d.sessions.len())), (1, 1));
}

#[tokio::test]
async fn a_reset_gives_a_new_password_that_must_be_changed() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let a = admin(&h, &app).await;
    log_in(&h, "alice").await;
    let body = json_of(to(&app, a.req(Method::POST, ALICE_PW).json(KEEP)).await).await;
    assert_eq!(body.as_object().unwrap().len(), 1);
    let password = body["password"].as_str().unwrap();
    assert_eq!(h.fake.with(|d| d.sessions.len()), 1, "only the admin's");
    let old = send(&h, login_req("alice", PW)).await;
    assert_eq!(old.status(), StatusCode::UNAUTHORIZED);
    let new = json_of(send(&h, login_req("alice", password)).await).await;
    assert_eq!(new["must_change_password"], true);
}

#[tokio::test]
async fn the_bodies_have_exactly_the_shape_of_the_route() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let a = admin(&h, &app).await;
    let before = state(&h);
    let pad = |body: &str, len: usize| format!("{body}{}", " ".repeat(len - body.len()));
    let add = r#"{"name":"carol","role":"viewer"}"#;
    let cases = [
        (Method::POST, USERS, r#"{"name":"carol"}"#.to_owned(), 400),
        (Method::POST, USERS, r#"{"role":"viewer"}"#.to_owned(), 400),
        (Method::POST, USERS, add.replace("viewer", "owner"), 400),
        (Method::POST, USERS, add.replace("viewer", "Admin"), 400),
        (Method::POST, USERS, add.replace('}', r#","x":1}"#), 400),
        (Method::POST, USERS, r#"["carol","viewer"]"#.to_owned(), 400),
        (Method::POST, USERS, pad(add, 1025), 413),
        (Method::PATCH, ALICE, "{}".to_owned(), 400),
        (Method::PATCH, ALICE, r#"{"role":null}"#.to_owned(), 400),
        (
            Method::PATCH,
            ALICE,
            r#"{"role":"admin","disabled":true}"#.to_owned(),
            400,
        ),
        (
            Method::PATCH,
            ALICE,
            r#"{"disabled":true,"disabled":true}"#.to_owned(),
            400,
        ),
        (
            Method::PATCH,
            ALICE,
            r#"{"disabled":"true"}"#.to_owned(),
            400,
        ),
        (Method::PATCH, ALICE, r#"{"name":"bob"}"#.to_owned(), 400),
        (Method::PATCH, ALICE, r#""role""#.to_owned(), 400),
        (Method::PATCH, ALICE, pad(r#"{"disabled":true}"#, 1025), 413),
        (Method::POST, ALICE_PW, "{}".to_owned(), 400),
        (
            Method::POST,
            ALICE_PW,
            r#"{"revoke_keys":true}"#.to_owned(),
            400,
        ),
        (
            Method::POST,
            ALICE_PW,
            r#"{"remove_passkeys":true}"#.to_owned(),
            400,
        ),
        (Method::POST, ALICE_PW, KEEP.replace('}', r#","x":1}"#), 400),
        (Method::POST, ALICE_PW, pad(KEEP, 1025), 413),
    ];
    for (method, uri, body, want) in cases {
        let got = to(&app, a.req(method, uri).json(&body)).await.status();
        assert_eq!(got.as_u16(), want, "{uri} {}", body.trim_end());
    }
    for (method, uri) in [(Method::POST, USERS), (Method::PATCH, ALICE)] {
        let got = to(&app, a.req(method, uri)).await.status();
        assert_eq!(got.as_u16(), 415, "{uri}");
    }
    assert_eq!(state(&h), before);
    let full = to(&app, a.req(Method::POST, USERS).json(&pad(add, 1024))).await;
    assert_eq!(full.status(), StatusCode::CREATED);
}

#[tokio::test]
async fn an_id_that_names_no_user_is_404_on_every_route() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let a = admin(&h, &app).await;
    let before = state(&h);
    for id in [
        "3",
        "0",
        "-1",
        "+1",
        "01",
        "1.0",
        "x",
        "%FF",
        "9223372036854775808",
    ] {
        for r in ROUTES.iter().filter(|r| r.path.contains("/users/{id}")) {
            let path = Box::leak(r.path.replace("{id}", id).into_boxed_str());
            let body = match r.method {
                Method::PATCH => r#"{"disabled":true}"#,
                _ => KEEP,
            };
            let got = error_of(to(&app, a.req(r.method.clone(), path).json(body)).await).await;
            assert_eq!(got, (404, "not_found".to_owned()), "{} {path}", r.method);
        }
    }
    assert_eq!(state(&h), before);
}

#[tokio::test]
async fn each_refusal_of_the_store_has_its_own_answer() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let a = admin(&h, &app).await;
    let busy = AuthStoreError::Busy;
    for (e, status, code) in [
        (AddUserError::ActorRefused, 401, "unauthorized"),
        (AddUserError::NameTaken, 409, "name_taken"),
        (AddUserError::Full, 409, "user_limit"),
        (AddUserError::Store(busy), 503, "unavailable"),
    ] {
        h.fake.with(|d| d.add_error = Some(e));
        let resp = to(&app, changes(&a).remove(0)).await;
        assert_eq!(set_cookies(&resp), Vec::<String>::new());
        assert_eq!(error_of(resp).await, (status, code.to_owned()), "{e}");
    }
    for (e, status, code) in [
        (UserChangeError::ActorRefused, 401, "unauthorized"),
        (UserChangeError::OwnAccount, 409, "own_account"),
        (UserChangeError::LastAdmin, 409, "last_admin"),
        (UserChangeError::Store(busy), 503, "unavailable"),
    ] {
        h.fake.with(|d| d.change_error = Some(e));
        for r in changes(&a).into_iter().skip(1) {
            let resp = to(&app, r).await;
            assert_eq!(set_cookies(&resp), Vec::<String>::new());
            assert_eq!(error_of(resp).await, (status, code.to_owned()), "{e}");
        }
    }
}

#[tokio::test]
async fn an_admin_cannot_change_their_own_account() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let a = admin(&h, &app).await;
    let before = state(&h);
    let own = "/api/v1/users/2";
    for r in [
        a.req(Method::PATCH, own).json(r#"{"role":"viewer"}"#),
        a.req(Method::PATCH, own).json(r#"{"disabled":true}"#),
        a.req(Method::DELETE, own),
        a.req(Method::POST, "/api/v1/users/2/password").json(KEEP),
    ] {
        let got = error_of(to(&app, r).await).await;
        assert_eq!(got, (409, "own_account".to_owned()));
    }
    assert_eq!(state(&h), before);
}

#[tokio::test]
async fn keys_and_passkeys_are_empty_lists_until_there_are_any() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let root = log_in(&h, "root").await;
    let alice = log_in(&h, "alice").await;
    for (l, uri, want) in [
        (
            &root,
            "/api/v1/users/1/access",
            r#"{"passkeys":[],"keys":[]}"#,
        ),
        (&alice, "/api/v1/me/keys", r#"{"keys":[]}"#),
        (&alice, "/api/v1/me/passkeys", r#"{"passkeys":[]}"#),
    ] {
        let resp = to(&app, with_session(req(Method::GET, uri), l)).await;
        assert_eq!(resp.status(), StatusCode::OK, "{uri}");
        assert_eq!(body_of(resp).await, want, "{uri}");
    }
}

/// Every row of the table, sockets included.
#[tokio::test]
async fn a_user_who_must_change_the_password_reaches_only_what_changes_it() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    for (user, at) in [("alice", 0), ("root", 1)] {
        let l = log_in(&h, user).await;
        h.fake.with(|d| d.users[at].must_change_password = true);
        let (mut open, mut closed) = (0, 0);
        for r in ROUTES.iter().filter(|r| r.access != Access::Public) {
            let what = format!("{user} {} {}", r.method, r.path);
            if (r.method.as_str(), r.path) == ("DELETE", "/api/v1/session") {
                assert_eq!(r.while_must_change, WhileMustChange::Open);
                continue;
            }
            let sent = unsafe_headers(req(r.method.clone(), concrete(r.path)), &l);
            let resp = to(&app, sent).await;
            if r.while_must_change == WhileMustChange::Open {
                open += 1;
                assert_ne!(resp.status(), StatusCode::FORBIDDEN, "{what}");
                continue;
            }
            closed += 1;
            let (status, code) = error_of(resp).await;
            assert_eq!(status, 403, "{what}");
            let not_for_viewers =
                user == "alice" && matches!(r.access, Access::Admin | Access::SessionAdmin);
            let want = if not_for_viewers {
                "forbidden"
            } else {
                "password_change_required"
            };
            assert_eq!(code, want, "{what}");
        }
        assert_eq!(open, 5);
        assert!(closed > 10);
        let get = with_session(req(Method::GET, "/api/v1/session"), &l);
        assert_eq!(
            json_of(to(&app, get).await).await["must_change_password"],
            true
        );
        let out = unsafe_headers(req(Method::DELETE, "/api/v1/session"), &l);
        assert_eq!(to(&app, out).await.status(), StatusCode::NO_CONTENT);
    }
}

/// A refused request is no use of the session.
#[tokio::test]
async fn a_request_refused_for_the_mark_or_the_check_keeps_no_session_alive() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let a = admin(&h, &app).await;
    h.clock.0.fetch_add(120_000, Ordering::SeqCst);
    let mut r = changes(&a).remove(3);
    r.headers.retain(|(k, _)| *k != "x-wardenlens-fresh");
    assert_eq!(to(&app, r).await.status(), StatusCode::FORBIDDEN);
    h.fake.with(|d| d.users[1].must_change_password = true);
    let resp = to(&app, a.get("/api/v1/cameras")).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(h.fake.with(|d| d.flushes), 0);
}

/// The caller is known, so the list does not take a place of those who are not (a flood of logins).
#[tokio::test]
async fn the_list_reads_through_the_share_of_known_callers() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let a = admin(&h, &app).await;
    let (lists, plain) = h.fake.with(|d| (d.lists, d.plain_lists));
    assert_eq!(to(&app, a.get(USERS)).await.status(), StatusCode::OK);
    let after = h.fake.with(|d| (d.lists, d.plain_lists));
    assert_eq!(after, (lists + 1, plain));
}

/// A client that goes away while the store works: the change is made and the log has its line.
#[tokio::test]
async fn a_client_that_disconnects_does_not_cost_the_line_of_the_log() {
    capture();
    for (n, user, line) in [(0, 9001, "user added"), (1, 9002, "user changed")] {
        let fake = Fake::default();
        let h = harness_with(fake.clone(), config(true, true, Environment::Production));
        // An id that no other test has, because all share one log.
        let hash = h.codec.hash(&SecretString::from(PW)).unwrap();
        fake.add_user(user, "root", &hash, Role::Admin);
        fake.add_user(1, "alice", &hash, Role::Viewer);
        let app = full_app(&h, ROUTES);
        let a = admin(&h, &app).await;
        let latch = Arc::new(Notify::new());
        fake.with(|d| d.change_latch = Some(Arc::clone(&latch)));
        let request = changes(&a).remove(n);
        let task = tokio::spawn({
            let app = app.clone();
            async move { to(&app, request).await }
        });
        fake.reached.notified().await;
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        let has_line = || {
            let by = format!("by={user}");
            captured()
                .lines()
                .any(|l| l.contains(line) && l.contains(&by))
        };
        assert!(!has_line());
        latch.notify_one();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !has_line() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the line of a change that was made");
        let made = fake.with(|d| {
            let carol = d.users.iter().any(|u| u.name.as_str() == "carol");
            let alice = d.users.iter().find(|u| u.name.as_str() == "alice");
            [carol, alice.unwrap().role == Role::Admin]
        });
        assert!(made[n]);
    }
}

/// The count of the logins cannot be read: `503`, and nothing was changed. No read comes after the
/// change, so nothing but the change itself decides about the answer.
#[tokio::test]
async fn a_change_whose_answer_cannot_be_made_is_not_made() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let a = admin(&h, &app).await;
    let before = state(&h);
    h.fake.with(|d| d.fail_count = true);
    let change = || changes(&a).remove(1);
    let (status, _) = error_of(to(&app, change()).await).await;
    assert_eq!((status, state(&h)), (503, before));
    h.fake.with(|d| d.fail_count = false);
    assert_eq!(to(&app, change()).await.status(), StatusCode::OK);
}
