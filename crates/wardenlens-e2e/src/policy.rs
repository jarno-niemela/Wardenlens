//! The pure decisions of the no-network layers (ADR 0011 section 3): which requests, `WebSockets` and
//! targets a test's page may have. No I/O; the layers that act on them are in `monitor`.
//!
//! The URLs judged here are the ones Chrome reports over CDP, which are already in Chrome's canonical
//! form (lower-case scheme and host, `\` turned into `/`, userinfo and port kept). The comparison is an
//! exact prefix of that form ending in the `/` that closes the authority, so a URL with another host, a
//! userinfo that *looks* like the origin (`http://127.0.0.1:1@evil/`), a longer port (`:12345` against
//! `:1234`) or any other spelling does not match, and a URL that is not in canonical form fails closed.

/// What the harness has to say about a request it saw (a reason is text for the failure message).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Let it go through.
    Allow,
    /// Fail the request (or, for a WebSocket, report it); the string names why.
    Refuse(String),
}

/// The `http` origin prefix of the test page: `http://127.0.0.1:<port>/`. `None` for port 0, which is
/// "no test origin set yet": nothing is the test's own then.
fn http_prefix(port: u16) -> Option<String> {
    (port != 0).then(|| format!("http://127.0.0.1:{port}/"))
}

/// Judges one network request seen by `Fetch` (section 3 item 3).
///
/// `http` and `https` are allowed only to the test origin; `data:` and `blob:` are not network requests
/// and are allowed; `about:blank` and `about:srcdoc` (the same-origin frames the production CSP admits)
/// are allowed; every other scheme, and anything that is not an absolute URL, is refused.
pub(crate) fn judge_request(url: &str, port: u16) -> Verdict {
    if let Some(prefix) = http_prefix(port)
        && url.starts_with(&prefix)
    {
        return Verdict::Allow;
    }
    if url.starts_with("http://") || url.starts_with("https://") {
        return Verdict::Refuse("a request to an origin other than the test origin".to_owned());
    }
    if url.starts_with("data:") || url.starts_with("blob:") {
        return Verdict::Allow;
    }
    if url == "about:blank" || url == "about:srcdoc" {
        return Verdict::Allow;
    }
    let scheme = url.split_once(':').map_or("", |(s, _)| s);
    if !scheme.is_empty()
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        Verdict::Refuse(format!("a request with the scheme {scheme}:"))
    } else {
        Verdict::Refuse("a request whose URL has no scheme".to_owned())
    }
}

/// Judges one WebSocket Chrome reported through `Network.webSocketCreated` (section 3 item 4): only
/// `ws://127.0.0.1:<test port>/...`.
pub(crate) fn judge_websocket(url: &str, port: u16) -> Verdict {
    let own = port != 0 && url.starts_with(&format!("ws://127.0.0.1:{port}/"));
    if own {
        Verdict::Allow
    } else {
        Verdict::Refuse("a WebSocket to anything but the test origin".to_owned())
    }
}

/// Whether an attached target is one the test may have (section 3 item 7 (d)): the adopted page, and
/// `iframe` targets. Everything else, whatever its type, is not: an allow-list, so a type added by a
/// later Chrome fails closed.
pub(crate) fn target_allowed(kind: &str, target_id: &str, adopted: &str) -> bool {
    (kind == "page" && !adopted.is_empty() && target_id == adopted) || kind == "iframe"
}

#[cfg(test)]
#[path = "policy_tests.rs"]
mod tests;
