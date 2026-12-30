//! The one browser smoke test of ADR 0011 part 1 (#285): launch Chrome, adopt the starting `about:blank`
//! page, navigate to a loopback page this test serves, read the title, tear down.
//!
//! Needs a Chrome on the host, so it is `#[ignore]`d and run by `scripts/gate-ui`
//! (`cargo test -p wardenlens-e2e --locked --tests -- --ignored`). Loopback only, an ephemeral port
//! (never 8080), synthetic page.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml in-tests allowances do not reach them"
)]

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use wardenlens_e2e::{Browser, BrowserPermit, START_GUARD};

const TITLE: &str = "wardenlens e2e smoke";

/// Serves one fixed page to every request on `127.0.0.1:<ephemeral>` until stopped.
struct Page {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

impl Page {
    fn start() -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = std::thread::spawn(move || {
            let body = format!(
                "<!doctype html><html><head><title>{TITLE}</title></head><body>ok</body></html>"
            );
            for stream in listener.incoming() {
                if flag.load(Ordering::SeqCst) {
                    return;
                }
                let Ok(mut stream) = stream else { continue };
                // The request is irrelevant; read what the first packet holds, answer, close.
                let mut buf = [0_u8; 4096];
                let _read = stream.read(&mut buf);
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _written = stream.write_all(reply.as_bytes());
            }
        });
        Self { addr, stop, thread }
    }

    fn url(&self) -> String {
        format!("http://{}/", self.addr)
    }

    fn stop(self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the blocking accept so the thread sees the flag.
        let _wake = TcpStream::connect_timeout(&self.addr, Duration::from_secs(5));
        self.thread.join().unwrap();
    }
}

#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn launches_chrome_navigates_to_a_loopback_page_and_reads_the_title() {
    // A hang guard only (TEST-5 (a)): the harness has its own bounds for every step.
    tokio::time::timeout(START_GUARD.saturating_add(Duration::from_secs(60)), async {
        let page = Page::start();
        assert_ne!(page.addr.port(), 8080);
        let browser = Browser::launch(BrowserPermit::acquire().await.unwrap())
            .await
            .unwrap();
        // The page's own origin is the only network a page may use (ADR 0011 section 3).
        browser.layers().allow_origin_port(page.addr.port());
        let session = browser.page();
        let dir = browser.dir().to_path_buf();
        let initial = session.evaluate("location.href").await.unwrap();
        assert_eq!(initial, "about:blank");
        session.navigate(&page.url()).await.unwrap();
        let title = session.evaluate("document.title").await.unwrap();
        // Nothing but the page's own origin was used: no blocked request, no WebSocket, no violation.
        browser.check_layers().await.unwrap();
        browser.teardown().await.unwrap();
        assert!(!dir.exists(), "teardown removed the browser directory");
        page.stop();
        assert_eq!(title, TITLE);
    })
    .await
    .unwrap();
}
