//! Users over the API against the real index, through the real accept loop (ADR 0020 section 4, #879). Synthetic users,
//! loopback only. The shapes and the refusals are tested in `wardenlens-api`; here is what only the store can show.

use super::sessions_447::{PASSWORD, Reply, add_user, cookie_pair, login, request};
use super::*;
use wardenlens_core::user::Role;

const USERS: &str = "/api/v1/users";
const CAMERAS: &str = "/api/v1/cameras";
const KEEP: &str = r#"{"remove_passkeys":false,"revoke_keys":false}"#;

/// A logged-in page.
struct Page {
    addr: SocketAddr,
    cookie: String,
    csrf: String,
    fresh: String,
}

impl Page {
    fn new(addr: SocketAddr, r: &Reply) -> Self {
        assert_eq!(r.status, 200, "{} {}", r.head, r.body);
        let text = |v: &serde_json::Value| v.as_str().unwrap().to_owned();
        let body = r.json();
        Self {
            addr,
            cookie: cookie_pair(r),
            csrf: text(&body["csrf_token"]),
            fresh: text(&body["fresh"]["fresh_token"]),
        }
    }

    async fn log_in(addr: SocketAddr, user: &str, password: &str) -> Self {
        Self::new(addr, &login(addr, user, password).await)
    }

    async fn send(&self, method: &str, path: &str, body: &str) -> Reply {
        let origin = format!("http://{}", self.addr);
        let headers = [
            ("Cookie", self.cookie.as_str()),
            ("Origin", &origin),
            ("Content-Type", "application/json"),
            ("X-Wardenlens-Csrf", &self.csrf),
            ("X-Wardenlens-Fresh", &self.fresh),
        ];
        request(self.addr, method, path, &headers, body).await
    }

    async fn change_own(&self, current: &str, new: &str) -> Reply {
        let body = serde_json::json!({
            "current": current, "new": new, "remove_passkeys": false, "revoke_keys": false,
        });
        self.send("POST", "/api/v1/me/password", &body.to_string())
            .await
    }
}

fn error(r: &Reply) -> (u16, String) {
    let code = r.json()["error"].as_str().unwrap_or_default().to_owned();
    (r.status, code)
}

/// From the admin's form to a user who works: the whole way.
#[tokio::test(flavor = "multi_thread")]
async fn an_added_user_changes_the_generated_password_and_then_reaches_the_cameras() {
    let site = Site::new();
    add_user(&site, "alice", Role::Admin);
    let key = Token::generate().unwrap();
    Index::open(site.config.database_path())
        .unwrap()
        .insert_token(&NewToken {
            id: *key.id(),
            digest: key.secret().digest(),
            name: TokenName::new("an admin's key").unwrap(),
            created_at: UnixMs::new(1_700_000_000_000).unwrap(),
            role: Role::Admin,
        })
        .unwrap();
    let svc = site.start::<Fake>(Vec::new(), quick()).await;
    let alice = Page::log_in(svc.addr, "alice", PASSWORD).await;
    let added = alice
        .send("POST", USERS, r#"{"name":"bob","role":"viewer"}"#)
        .await;
    assert_eq!(added.status, 201, "{}", added.body);
    let generated = added.json()["password"].as_str().unwrap().to_owned();

    let bob = Page::log_in(svc.addr, "bob", &generated).await;
    let refused = bob.send("GET", CAMERAS, "").await;
    let marked = (403, "password_change_required".to_owned());
    assert_eq!(error(&refused), marked);
    let changed = bob.change_own(&generated, "synthetic-own-pass-7").await;
    let new = Page::new(svc.addr, &changed);
    assert_eq!(new.send("GET", CAMERAS, "").await.status, 200);
    assert_eq!(bob.send("GET", CAMERAS, "").await.status, 401);
    let list = alice.send("GET", USERS, "").await.json();
    assert_eq!(list["users"][1]["name"], "bob");
    assert_eq!(list["users"][1]["must_change_password"], false);
    assert_eq!(list["users"][1]["active_logins"], 1);
    // An API key reaches no user, not even the key of an admin.
    let bearer = format!("Bearer {}", key.expose());
    let headers = [("Authorization", bearer.as_str())];
    assert_eq!(
        request(svc.addr, "GET", CAMERAS, &headers, "").await.status,
        200
    );
    let by_key = request(svc.addr, "GET", USERS, &headers, "").await;
    assert_eq!(error(&by_key), (403, "forbidden".to_owned()));
    svc.shutdown().await.1.unwrap();
}

/// Two admins disable each other in the same moment: one of them stays.
#[tokio::test(flavor = "multi_thread")]
async fn of_two_admins_who_disable_each_other_one_stays() {
    let site = Site::new();
    add_user(&site, "alice", Role::Admin);
    add_user(&site, "bob", Role::Admin);
    let svc = site.start::<Fake>(Vec::new(), quick()).await;
    let alice = Page::log_in(svc.addr, "alice", PASSWORD).await;
    let bob = Page::log_in(svc.addr, "bob", PASSWORD).await;
    let off = r#"{"disabled":true}"#;
    let (a, b) = tokio::join!(
        alice.send("PATCH", "/api/v1/users/2", off),
        bob.send("PATCH", "/api/v1/users/1", off),
    );
    let mut got = [a.status, b.status];
    got.sort_unstable();
    assert_eq!(got, [200, 401], "{} {}", a.body, b.body);
    svc.shutdown().await.1.unwrap();
    let index = Index::open(site.config.database_path()).unwrap();
    let active = index
        .list_users()
        .unwrap()
        .iter()
        .filter(|u| !u.disabled)
        .count();
    assert_eq!(active, 1);
}

/// ADR 0020 section 4: whichever of the two comes first, the admin's reset stands.
#[tokio::test(flavor = "multi_thread")]
async fn an_own_password_at_the_moment_of_a_reset_does_not_undo_it() {
    let site = Site::new();
    add_user(&site, "alice", Role::Admin);
    add_user(&site, "bob", Role::Viewer);
    let svc = site.start::<Fake>(Vec::new(), quick()).await;
    let alice = Page::log_in(svc.addr, "alice", PASSWORD).await;
    let bob = Page::log_in(svc.addr, "bob", PASSWORD).await;
    let (own, reset) = tokio::join!(
        bob.change_own(PASSWORD, "synthetic-own-pass-7"),
        alice.send("POST", "/api/v1/users/2/password", KEEP),
    );
    assert!([200, 401].contains(&own.status), "{}", own.body);
    assert_eq!(reset.status, 200, "{}", reset.body);
    let generated = reset.json()["password"].as_str().unwrap().to_owned();
    let bob = login(svc.addr, "bob", &generated).await;
    assert_eq!(bob.status, 200);
    assert_eq!(bob.json()["must_change_password"], true);
    svc.shutdown().await.1.unwrap();
}
