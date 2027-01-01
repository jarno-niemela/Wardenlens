//! The API client: URL building, the transport seam and response handling (ADR 0010 section 7).
//!
//! The transport is a trait so the client is tested natively with a fake; the browser implementation is
//! `web::FetchTransport` (wasm only).

use std::future::Future;

use serde::{Serialize, de::DeserializeOwned};

use super::ops::{Method, Op, OpKind, QueryKind};
use super::types::Secret;
use crate::routes::is_valid_segment;

/// Name of the CSRF header (ADR 0009 section 4.3). It is attached to every request, `GET` included.
pub const CSRF_HEADER: &str = "X-Wardenlens-Csrf";

/// Name of the header of a fresh check (ADR 0020 section 5), sent only with a change that needs one.
pub const FRESH_HEADER: &str = "X-Wardenlens-Fresh";

/// The largest response body accepted, in bytes. A larger body is an error, never a truncation.
pub const MAX_BODY: usize = 4 * 1024 * 1024;

/// A request handed to a [`Transport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// The method.
    pub method: Method,
    /// The URL: a path and query, same-origin.
    pub url: String,
    /// Header names and values.
    pub headers: Vec<(&'static str, String)>,
    /// The body, when there is one.
    pub body: Option<Vec<u8>>,
}

/// A response from a [`Transport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// The HTTP status.
    pub status: u16,
    /// The body, at most [`MAX_BODY`] bytes.
    pub body: Vec<u8>,
    /// The raw value of the `Retry-After` header, if the response had one (see [`parse_retry_after`]).
    pub retry_after: Option<String>,
}

/// Why a transport failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TransportError {
    /// The request did not complete (offline, refused, aborted).
    #[error("the request did not complete")]
    Network,
    /// The body was larger than [`MAX_BODY`].
    #[error("the response body is larger than {MAX_BODY} bytes")]
    TooLarge,
}

/// The longest error code kept from a response body, in bytes.
const MAX_CODE_LEN: usize = 64;

/// The most digits of a `Retry-After` delay that are read; more is not a delay a page may honour.
const MAX_RETRY_AFTER_DIGITS: usize = 9;

/// Reads the delay-seconds form of a `Retry-After` value (RFC 9110 section 10.2.3): 1 to 9 ASCII digits and nothing
/// else. The HTTP-date form, a sign, a fraction, a space or an empty value is `None`: the caller then has no delay
/// to honour, which it treats as "do not retry" (the server in this project only ever sends delay-seconds).
pub fn parse_retry_after(value: &str) -> Option<u32> {
    let ok = (1..=MAX_RETRY_AFTER_DIGITS).contains(&value.len())
        && value.bytes().all(|b| b.is_ascii_digit());
    if ok { value.parse().ok() } else { None }
}

/// Reads the `code` of an error body `{"error":"<code>"}` (ADR 0009 section 6.3): at most 64 bytes of
/// `a-z`, `0-9` and `_`. A body that is not that, or a code that is not that, is `None`; the body is never shown.
pub fn parse_error_code(body: &[u8]) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Body {
        error: String,
    }
    // An object only: a derived struct also reads the array `["csrf_failed"]` in field order. (Unlike a `Map`, the
    // struct refuses a repeated `error` key, so `{"error":"a","error":"csrf_failed"}` stays `None`.)
    if body.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return None;
    }
    let code = serde_json::from_slice::<Body>(body).ok()?.error;
    let ok = !code.is_empty()
        && code.len() <= MAX_CODE_LEN
        && code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    ok.then_some(code)
}

/// Sends one request. Single-threaded by design (the browser), so no `Send` bound.
pub trait Transport {
    /// Sends `req` and returns the response whatever its status.
    fn send(&self, req: Request) -> impl Future<Output = Result<Response, TransportError>>;
}

/// Why a call failed. Each variant names the observed cause.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApiError {
    /// The operation is a WebSocket row; it has no request/response call.
    #[error("operation {0} is not a plain HTTP operation")]
    NotHttp(&'static str),
    /// A path parameter did not match the segment pattern; nothing was sent.
    #[error("path parameter {0} is not a valid segment")]
    InvalidPathParam(&'static str),
    /// The path parameters given do not match the operation's template.
    #[error("operation {0} takes different path parameters than given")]
    PathParamMismatch(&'static str),
    /// A query name that the operation does not declare.
    #[error("operation {op} has no query parameter {name}")]
    UnknownQuery {
        /// The operation.
        op: &'static str,
        /// The offending name.
        name: String,
    },
    /// A required query parameter that was not given.
    #[error("operation {op} needs query parameter {name}")]
    MissingQuery {
        /// The operation.
        op: &'static str,
        /// The missing name.
        name: &'static str,
    },
    /// A scalar query parameter was given more than once.
    #[error("operation {op} takes query parameter {name} at most once")]
    DuplicateQuery {
        /// The operation.
        op: &'static str,
        /// The repeated name.
        name: &'static str,
    },
    /// A query value does not fit the declared kind of its parameter.
    #[error("operation {op} query parameter {name} is not a valid {expected}")]
    InvalidQueryValue {
        /// The operation.
        op: &'static str,
        /// The parameter.
        name: &'static str,
        /// The kind that was expected.
        expected: &'static str,
    },
    /// The request body could not be serialised.
    #[error("the request body could not be serialised")]
    Encode,
    /// The transport failed.
    #[error(transparent)]
    Transport(#[from] TransportError),
    /// The response body was larger than [`MAX_BODY`].
    #[error("the response body is larger than {MAX_BODY} bytes")]
    TooLarge,
    /// HTTP `401`: the app returns to the login page (see `session::guard`).
    #[error("not authenticated")]
    Unauthenticated,
    /// Any other non-success status.
    #[error("the server answered status {0}")]
    Status(u16),
    /// The success body was not the expected JSON.
    #[error("the response body is not the expected JSON")]
    Decode,
}

/// A failed call with what the response said besides its status: the error `code` of the body and the `Retry-After`
/// delay. [`Client::call_detailed`] returns it; [`Client::call`] drops it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallFailure {
    /// The error, exactly as [`Client::call`] returns it.
    pub error: ApiError,
    /// The `code` of an error body (`csrf_failed`, `origin_not_allowed`, ...), for a non-success response only.
    pub code: Option<String>,
    /// The `Retry-After` delay in seconds, uncapped; the caller caps it (`resilience::MAX_RETRY_AFTER_SECS`).
    pub retry_after: Option<u32>,
}

impl CallFailure {
    pub(in crate::api) fn bare(error: ApiError) -> Self {
        Self {
            error,
            code: None,
            retry_after: None,
        }
    }

    /// The status of a non-success response, if that is what failed.
    pub fn status(&self) -> Option<u16> {
        match self.error {
            ApiError::Status(s) => Some(s),
            ApiError::Unauthenticated => Some(401),
            _ => None,
        }
    }
}

/// The upper-case hex digit of a nibble.
fn hex_digit(nibble: u8) -> char {
    char::from_digit(u32::from(nibble), 16)
        .unwrap_or('0')
        .to_ascii_uppercase()
}

/// Percent-encodes a query value: everything except the unreserved set `A-Za-z0-9-._~` becomes `%XX` per UTF-8 byte.
pub fn encode_query_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            out.push('%');
            out.push(hex_digit(b >> 4));
            out.push(hex_digit(b & 0x0f));
        }
    }
    out
}

/// Checks that a query value fits its declared kind, before any URL exists.
fn check_query_value(
    op: &Op,
    name: &'static str,
    kind: QueryKind,
    value: &str,
) -> Result<(), ApiError> {
    // 1 to 18 ASCII digits fit an i64 (and a u32) without parsing.
    let digits_ok = |d: &str| (1..=18).contains(&d.len()) && d.bytes().all(|b| b.is_ascii_digit());
    let (ok, expected) = match kind {
        QueryKind::String => (true, "string"),
        QueryKind::Integer => (
            digits_ok(value.strip_prefix('-').unwrap_or(value)),
            "integer",
        ),
        QueryKind::Unsigned => (digits_ok(value), "unsigned integer"),
        QueryKind::Enum(values) => (values.contains(&value), "one of the declared values"),
        QueryKind::Boolean => (value == "true" || value == "false", "boolean"),
    };
    if ok {
        Ok(())
    } else {
        Err(ApiError::InvalidQueryValue {
            op: op.id,
            name,
            expected,
        })
    }
}

/// Builds the request URL of `op`: path parameters substituted (each must pass [`is_valid_segment`]), query values
/// percent-encoded, query names taken from `op` only. Nothing is built if anything is wrong.
///
/// # Errors
///
/// [`ApiError::NotHttp`], [`ApiError::PathParamMismatch`], [`ApiError::InvalidPathParam`],
/// [`ApiError::UnknownQuery`], [`ApiError::MissingQuery`], [`ApiError::DuplicateQuery`] or
/// [`ApiError::InvalidQueryValue`].
pub(in crate::api) fn build_url(
    op: &Op,
    path_params: &[(&str, &str)],
    query: &[(&str, &str)],
) -> Result<String, ApiError> {
    if matches!(op.kind, OpKind::Ws) {
        return Err(ApiError::NotHttp(op.id));
    }
    let names_match = path_params.len() == op.path_params.len()
        && op
            .path_params
            .iter()
            .all(|n| path_params.iter().filter(|(k, _)| k == n).count() == 1);
    if !names_match {
        return Err(ApiError::PathParamMismatch(op.id));
    }
    let mut url = op.path.as_str().to_owned();
    for name in op.path_params {
        let value = path_params
            .iter()
            .find(|(k, _)| k == name)
            .map_or("", |(_, v)| *v);
        if !is_valid_segment(value) {
            return Err(ApiError::InvalidPathParam(name));
        }
        url = url.replace(&format!("{{{name}}}"), value);
    }
    for (name, _) in query {
        if !op.query.iter().any(|q| q.name == *name) {
            return Err(ApiError::UnknownQuery {
                op: op.id,
                name: (*name).to_owned(),
            });
        }
    }
    let mut parts = Vec::new();
    for declared in op.query {
        let given: Vec<&str> = query
            .iter()
            .filter(|(k, _)| *k == declared.name)
            .map(|(_, v)| *v)
            .collect();
        if declared.required && given.is_empty() {
            return Err(ApiError::MissingQuery {
                op: op.id,
                name: declared.name,
            });
        }
        if given.len() > 1 {
            return Err(ApiError::DuplicateQuery {
                op: op.id,
                name: declared.name,
            });
        }
        for value in given {
            check_query_value(op, declared.name, declared.kind, value)?;
            parts.push(format!("{}={}", declared.name, encode_query_value(value)));
        }
    }
    if !parts.is_empty() {
        url.push('?');
        url.push_str(&parts.join("&"));
    }
    Ok(url)
}

/// What a client runs when a call is answered `401` (#640).
type UnauthenticatedHook = std::rc::Rc<dyn Fn()>;

/// The API client.
#[derive(Clone)]
pub struct Client<T> {
    transport: T,
    csrf: Option<String>,
    /// The token of a fresh check.
    fresh: Option<Secret>,
    /// Run on every `401` answer, before the error is returned: the one place a page's session ends (#640).
    on_unauthenticated: Option<UnauthenticatedHook>,
}

/// The CSRF token is a credential of the session: it never appears in `Debug` output.
impl<T> std::fmt::Debug for Client<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("csrf", &self.csrf.as_ref().map(|_| "<redacted>"))
            .finish_non_exhaustive()
    }
}

impl<T: Transport> Client<T> {
    /// A client without a session: no CSRF header is attached until [`Client::with_csrf`] sets one.
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            csrf: None,
            fresh: None,
            on_unauthenticated: None,
        }
    }

    /// Runs `hook` on every call of this client that is answered `401` (an [`ApiError::Unauthenticated`]), before the
    /// error is returned, whichever of `get`, `call` or `call_detailed` made it. Pages build their client through
    /// `session::authed_client` so that none can drop a `401` (#640; `tests/api_401_scan.rs` pins who may build an
    /// unhooked one). The hook must not panic and must not call this client again.
    #[must_use]
    pub fn with_unauthenticated(mut self, hook: impl Fn() + 'static) -> Self {
        self.on_unauthenticated = Some(std::rc::Rc::new(hook));
        self
    }

    /// Sets the per-session CSRF token (from the session bootstrap, see `session`).
    #[must_use]
    pub fn with_csrf(mut self, token: String) -> Self {
        self.csrf = Some(token);
        self
    }

    /// Sends the token of a fresh check with every call of this client.
    #[must_use]
    pub fn with_fresh(mut self, token: Secret) -> Self {
        self.fresh = Some(token);
        self
    }

    /// Calls a plain HTTP operation and decodes the JSON success body.
    ///
    /// # Errors
    ///
    /// Any [`ApiError`]; a bad parameter fails before the transport is used.
    pub async fn call<R: DeserializeOwned, B: Serialize>(
        &self,
        op: &Op,
        path_params: &[(&str, &str)],
        query: &[(&str, &str)],
        body: Option<&B>,
    ) -> Result<R, ApiError> {
        self.call_detailed(op, path_params, query, body)
            .await
            .map_err(|failure| failure.error)
    }

    /// As [`Client::call`], and a failure also carries the error `code` and the `Retry-After` delay.
    ///
    /// # Errors
    ///
    /// A [`CallFailure`] whose `error` is what [`Client::call`] returns.
    pub async fn call_detailed<R: DeserializeOwned, B: Serialize>(
        &self,
        op: &Op,
        path_params: &[(&str, &str)],
        query: &[(&str, &str)],
        body: Option<&B>,
    ) -> Result<R, CallFailure> {
        let result = self.send_detailed(op, path_params, query, body).await;
        if let (Err(failure), Some(hook)) = (&result, &self.on_unauthenticated)
            && failure.error == ApiError::Unauthenticated
        {
            hook();
        }
        result
    }

    async fn send_detailed<R: DeserializeOwned, B: Serialize>(
        &self,
        op: &Op,
        path_params: &[(&str, &str)],
        query: &[(&str, &str)],
        body: Option<&B>,
    ) -> Result<R, CallFailure> {
        let OpKind::Http(method) = op.kind else {
            return Err(CallFailure::bare(ApiError::NotHttp(op.id)));
        };
        let url = build_url(op, path_params, query).map_err(CallFailure::bare)?;
        let mut headers = vec![("Accept", "application/json".to_owned())];
        if let Some(token) = &self.csrf {
            headers.push((CSRF_HEADER, token.clone()));
        }
        if let Some(token) = &self.fresh {
            headers.push((FRESH_HEADER, token.expose().to_owned()));
        }
        let body = match body {
            Some(b) => {
                headers.push(("Content-Type", "application/json".to_owned()));
                Some(serde_json::to_vec(b).map_err(|_| CallFailure::bare(ApiError::Encode))?)
            }
            None => None,
        };
        let response = self
            .transport
            .send(Request {
                method,
                url,
                headers,
                body,
            })
            .await
            .map_err(|e| CallFailure::bare(ApiError::Transport(e)))?;
        if response.body.len() > MAX_BODY {
            return Err(CallFailure::bare(ApiError::TooLarge));
        }
        match response.status {
            200..=299 => {
                // An operation with no JSON success body (for example a 204) accepts an empty body.
                let bytes: &[u8] = if op.response.is_none() && response.body.is_empty() {
                    b"null"
                } else {
                    &response.body
                };
                serde_json::from_slice(bytes).map_err(|_| CallFailure::bare(ApiError::Decode))
            }
            status => Err(CallFailure {
                error: if status == 401 {
                    ApiError::Unauthenticated
                } else {
                    ApiError::Status(status)
                },
                code: parse_error_code(&response.body),
                retry_after: response.retry_after.as_deref().and_then(parse_retry_after),
            }),
        }
    }

    /// `call` for an operation with no request body.
    ///
    /// # Errors
    ///
    /// As [`Client::call`].
    pub async fn get<R: DeserializeOwned>(
        &self,
        op: &Op,
        path_params: &[(&str, &str)],
        query: &[(&str, &str)],
    ) -> Result<R, ApiError> {
        self.call::<R, ()>(op, path_params, query, None).await
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    use super::*;
    use crate::api::ops::{GET_CAMERA, HEALTH, LIST_RECORDINGS, OPS, QueryKind};
    use crate::api::types::{CameraList, Health};

    fn block_on<F: Future>(fut: F) -> F::Output {
        let mut fut = pin!(fut);
        let mut cx = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(out) = fut.as_mut().poll(&mut cx) {
                return out;
            }
        }
    }

    struct Fake {
        seen: RefCell<Vec<Request>>,
        reply: Result<Response, TransportError>,
    }

    impl Fake {
        fn ok(status: u16, body: &str) -> Self {
            Self {
                seen: RefCell::new(Vec::new()),
                reply: Ok(Response {
                    status,
                    body: body.as_bytes().to_vec(),
                    retry_after: None,
                }),
            }
        }
    }

    impl Transport for &Fake {
        fn send(&self, req: Request) -> impl Future<Output = Result<Response, TransportError>> {
            self.seen.borrow_mut().push(req);
            std::future::ready(self.reply.clone())
        }
    }

    #[test]
    fn path_parameter_table() {
        let long = "a".repeat(65);
        for bad in [
            "",
            ".",
            "..",
            "%2e",
            "%2E",
            "%2e%2e",
            ".%2e",
            "%2e.",
            "a/b",
            "a%2Fb",
            "a\\b",
            "a\0b",
            long.as_str(),
        ] {
            assert_eq!(
                build_url(&GET_CAMERA, &[("id", bad)], &[]),
                Err(ApiError::InvalidPathParam("id")),
                "{bad:?}"
            );
        }
        assert_eq!(
            build_url(&GET_CAMERA, &[("id", "reolink-1")], &[]),
            Ok(GET_CAMERA.path.as_str().replace("{id}", "reolink-1"))
        );
        assert_eq!(
            build_url(&GET_CAMERA, &[("id", "2026-11-29T10:00:00+02:00")], &[]),
            Ok(GET_CAMERA
                .path
                .as_str()
                .replace("{id}", "2026-11-29T10:00:00+02:00"))
        );
    }

    #[test]
    fn path_parameters_must_match_the_template() {
        assert_eq!(
            build_url(&GET_CAMERA, &[], &[]),
            Err(ApiError::PathParamMismatch("get_camera"))
        );
        assert_eq!(
            build_url(&GET_CAMERA, &[("other", "x")], &[]),
            Err(ApiError::PathParamMismatch("get_camera"))
        );
        assert_eq!(
            build_url(&GET_CAMERA, &[("id", "a"), ("id", "b")], &[]),
            Err(ApiError::PathParamMismatch("get_camera"))
        );
        assert_eq!(
            build_url(&HEALTH, &[("id", "a")], &[]),
            Err(ApiError::PathParamMismatch("health"))
        );
    }

    #[test]
    fn query_values_are_percent_encoded() {
        for (raw, encoded) in [
            ("a+b", "a%2Bb"),
            ("a&b=c", "a%26b%3Dc"),
            ("a b", "a%20b"),
            ("é", "%C3%A9"),
            ("A-z_0.9~", "A-z_0.9~"),
            ("%", "%25"),
            ("a\0", "a%00"),
        ] {
            assert_eq!(
                build_url(&LIST_RECORDINGS, &[], &[("camera", raw)]),
                Ok(format!(
                    "{}?camera={encoded}",
                    LIST_RECORDINGS.path.as_str()
                )),
                "{raw:?}"
            );
        }
    }

    #[test]
    fn query_names_come_only_from_the_operation_in_declared_order() {
        assert_eq!(
            build_url(&LIST_RECORDINGS, &[], &[("limit", "5"), ("camera", "c1")]),
            Ok(format!(
                "{}?camera=c1&limit=5",
                LIST_RECORDINGS.path.as_str()
            ))
        );
        assert_eq!(
            build_url(&LIST_RECORDINGS, &[], &[("camera", "c1"), ("evil&x", "1")]),
            Err(ApiError::UnknownQuery {
                op: "list_recordings",
                name: "evil&x".into()
            })
        );
        assert_eq!(
            build_url(&LIST_RECORDINGS, &[], &[("limit", "5")]),
            Err(ApiError::MissingQuery {
                op: "list_recordings",
                name: "camera"
            })
        );
    }

    #[test]
    fn a_scalar_query_parameter_is_sent_at_most_once() {
        assert_eq!(
            build_url(&LIST_RECORDINGS, &[], &[("camera", "a"), ("camera", "b")]),
            Err(ApiError::DuplicateQuery {
                op: "list_recordings",
                name: "camera"
            })
        );
        assert!(build_url(&LIST_RECORDINGS, &[], &[("camera", "a"), ("limit", "1")]).is_ok());
    }

    #[test]
    fn integer_and_boolean_query_values_are_checked() {
        const FLAG: Op = Op {
            query: &[crate::api::ops::QueryParam {
                name: "f",
                kind: QueryKind::Boolean,
                required: false,
            }],
            ..HEALTH
        };
        for bad in [
            "",
            "-",
            "x",
            "1x",
            "1.5",
            "+1",
            " 1",
            "1 ",
            "--1",
            "1234567890123456789",
            "١٢",
            "-5",
            "-0",
        ] {
            assert_eq!(
                build_url(&LIST_RECORDINGS, &[], &[("camera", "c"), ("limit", bad)]),
                Err(ApiError::InvalidQueryValue {
                    op: "list_recordings",
                    name: "limit",
                    expected: "unsigned integer"
                }),
                "{bad:?}"
            );
        }
        for good in ["0", "5", "100", "123456789012345678"] {
            assert!(
                build_url(&LIST_RECORDINGS, &[], &[("camera", "c"), ("limit", good)]).is_ok(),
                "{good}"
            );
        }
        // A signed integer parameter takes a leading minus, an unsigned one does not.
        let signed = Op {
            query: &[crate::api::ops::QueryParam {
                name: "n",
                kind: QueryKind::Integer,
                required: false,
            }],
            ..HEALTH
        };
        assert!(build_url(&signed, &[], &[("n", "-5")]).is_ok());
        assert!(build_url(&signed, &[], &[("n", "--5")]).is_err());
        assert!(build_url(&signed, &[], &[("n", "-")]).is_err());
        assert!(build_url(&FLAG, &[], &[("f", "true")]).is_ok());
        assert!(build_url(&FLAG, &[], &[("f", "false")]).is_ok());
        for bad in ["", "True", "1", "yes"] {
            assert!(
                matches!(
                    build_url(&FLAG, &[], &[("f", bad)]),
                    Err(ApiError::InvalidQueryValue {
                        expected: "boolean",
                        ..
                    })
                ),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn an_enum_query_value_must_be_one_of_the_declared_values() {
        let op = Op {
            query: &[crate::api::ops::QueryParam {
                name: "m",
                kind: QueryKind::Enum(&["a", "b"]),
                required: false,
            }],
            ..HEALTH
        };
        assert!(build_url(&op, &[], &[("m", "a")]).is_ok());
        for bad in ["", "A", "c", "a&m=b", "ab"] {
            assert!(
                matches!(
                    build_url(&op, &[], &[("m", bad)]),
                    Err(ApiError::InvalidQueryValue { name: "m", .. })
                ),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn an_operation_without_a_response_type_accepts_an_empty_success_body() {
        let none = Op {
            response: None,
            ..HEALTH
        };
        for status in [200, 204] {
            let fake = Fake::ok(status, "");
            assert_eq!(
                block_on(Client::new(&fake).call::<(), ()>(&none, &[], &[], None)),
                Ok(()),
                "{status}"
            );
        }
        // An operation WITH a response type still needs a body, and an error status is still an error.
        let fake = Fake::ok(204, "");
        assert_eq!(
            block_on(Client::new(&fake).get::<Health>(&HEALTH, &[], &[])),
            Err(ApiError::Decode)
        );
        let fake = Fake::ok(500, "");
        assert_eq!(
            block_on(Client::new(&fake).call::<(), ()>(&none, &[], &[], None)),
            Err(ApiError::Status(500))
        );
    }

    #[test]
    fn debug_output_never_contains_the_csrf_token() {
        let fake = Fake::ok(200, "{}");
        let shown = format!("{:?}", Client::new(&fake).with_csrf("sekrit-token".into()));
        assert!(!shown.contains("sekrit"), "{shown}");
        assert!(shown.contains("redacted"));
    }

    #[test]
    fn every_operation_path_builds() {
        for op in OPS {
            let params: Vec<(&str, &str)> = op.path_params.iter().map(|n| (*n, "x")).collect();
            let query: Vec<(&str, &str)> = op
                .query
                .iter()
                .filter(|q| q.required)
                .map(|q| (q.name, "x"))
                .collect();
            let url = build_url(op, &params, &query).expect("builds");
            assert!(url.starts_with(op.path.as_str().split('{').next().unwrap_or_default()));
            assert!(!url.contains('{'), "{url}");
        }
    }

    #[test]
    fn decodes_a_success_body_and_attaches_the_csrf_header_to_get() {
        let fake = Fake::ok(200, r#"{"status":"ok","remote":"up"}"#);
        let client = Client::new(&fake).with_csrf("tok".into());
        let health: Health = block_on(client.get(&HEALTH, &[], &[])).expect("ok");
        assert_eq!(health.status, "ok");
        let seen = fake.seen.borrow();
        assert_eq!(seen[0].method, Method::Get);
        assert!(seen[0].headers.contains(&(CSRF_HEADER, "tok".to_owned())));
        assert_eq!(seen[0].body, None);
    }

    #[test]
    fn no_session_means_no_csrf_header() {
        let fake = Fake::ok(200, r#"{"status":"ok","remote":"up"}"#);
        let client = Client::new(&fake);
        let _: Health = block_on(client.get(&HEALTH, &[], &[])).expect("ok");
        assert!(
            fake.seen.borrow()[0]
                .headers
                .iter()
                .all(|(k, _)| *k != CSRF_HEADER)
        );
    }

    #[test]
    fn a_bad_parameter_never_reaches_the_transport() {
        let fake = Fake::ok(200, "{}");
        let client = Client::new(&fake);
        let r: Result<Health, _> = block_on(client.get(&GET_CAMERA, &[("id", "../x")], &[]));
        assert_eq!(r, Err(ApiError::InvalidPathParam("id")));
        assert!(fake.seen.borrow().is_empty());
    }

    #[test]
    fn status_mapping() {
        for (status, want) in [
            (401, ApiError::Unauthenticated),
            (403, ApiError::Status(403)),
            (404, ApiError::Status(404)),
            (500, ApiError::Status(500)),
            (199, ApiError::Status(199)),
            (300, ApiError::Status(300)),
        ] {
            let fake = Fake::ok(status, r#"{"status":"ok","remote":"up"}"#);
            let r: Result<Health, _> = block_on(Client::new(&fake).get(&HEALTH, &[], &[]));
            assert_eq!(r, Err(want), "{status}");
        }
        let fake = Fake::ok(204, r#"{"status":"ok","remote":"up"}"#);
        assert!(block_on(Client::new(&fake).get::<Health>(&HEALTH, &[], &[])).is_ok());
    }

    #[test]
    fn body_cap_is_an_error_not_a_truncation() {
        let at_cap = format!(
            "{{\"status\":\"{}\",\"remote\":\"up\"}}",
            "a".repeat(MAX_BODY - 27)
        );
        assert_eq!(at_cap.len(), MAX_BODY);
        let fake = Fake::ok(200, &at_cap);
        assert!(block_on(Client::new(&fake).get::<Health>(&HEALTH, &[], &[])).is_ok());
        let over = format!("{at_cap} ");
        let fake = Fake::ok(200, &over);
        assert_eq!(
            block_on(Client::new(&fake).get::<Health>(&HEALTH, &[], &[])),
            Err(ApiError::TooLarge)
        );
    }

    #[test]
    fn undecodable_and_transport_failures_are_distinct() {
        let fake = Fake::ok(200, "not json");
        assert_eq!(
            block_on(Client::new(&fake).get::<CameraList>(&HEALTH, &[], &[])),
            Err(ApiError::Decode)
        );
        let fake = Fake {
            seen: RefCell::new(Vec::new()),
            reply: Err(TransportError::Network),
        };
        assert_eq!(
            block_on(Client::new(&fake).get::<Health>(&HEALTH, &[], &[])),
            Err(ApiError::Transport(TransportError::Network))
        );
        let fake = Fake {
            seen: RefCell::new(Vec::new()),
            reply: Err(TransportError::TooLarge),
        };
        assert_eq!(
            block_on(Client::new(&fake).get::<Health>(&HEALTH, &[], &[])),
            Err(ApiError::Transport(TransportError::TooLarge))
        );
    }

    #[test]
    fn a_websocket_row_is_not_a_plain_call() {
        let ws = Op {
            kind: OpKind::Ws,
            ..HEALTH
        };
        assert_eq!(build_url(&ws, &[], &[]), Err(ApiError::NotHttp("health")));
        let fake = Fake::ok(200, "{}");
        let r: Result<Health, _> = block_on(Client::new(&fake).get(&ws, &[], &[]));
        assert_eq!(r, Err(ApiError::NotHttp("health")));
    }

    #[test]
    fn a_body_is_serialised_with_a_content_type_and_the_csrf_header() {
        let fake = Fake::ok(200, r#"{"status":"ok","remote":"up"}"#);
        let op = Op {
            kind: OpKind::Http(Method::Post),
            ..HEALTH
        };
        let client = Client::new(&fake).with_csrf("t".into());
        let _: Health =
            block_on(client.call(&op, &[], &[], Some(&serde_json::json!({"a": 1})))).expect("ok");
        let seen = fake.seen.borrow();
        assert_eq!(seen[0].method, Method::Post);
        assert_eq!(seen[0].body.as_deref(), Some(br#"{"a":1}"#.as_slice()));
        assert!(
            seen[0]
                .headers
                .contains(&("Content-Type", "application/json".to_owned()))
        );
        assert!(seen[0].headers.contains(&(CSRF_HEADER, "t".to_owned())));
    }

    #[test]
    fn once_a_session_token_exists_every_method_carries_the_csrf_header_exactly_once() {
        for method in [
            Method::Get,
            Method::Post,
            Method::Put,
            Method::Patch,
            Method::Delete,
        ] {
            let fake = Fake::ok(200, "null");
            let op = Op {
                kind: OpKind::Http(method),
                response: None,
                ..HEALTH
            };
            let client = Client::new(&fake).with_csrf("tok".into());
            let _: () = block_on(client.call::<(), ()>(&op, &[], &[], None)).expect("ok");
            let seen = fake.seen.borrow();
            assert_eq!(seen[0].method, method);
            let sent: Vec<_> = seen[0]
                .headers
                .iter()
                .filter(|(k, _)| *k == CSRF_HEADER)
                .collect();
            assert_eq!(sent, [&(CSRF_HEADER, "tok".to_owned())], "{method:?}");
        }
    }

    #[test]
    fn before_login_no_method_carries_a_csrf_header() {
        for method in [Method::Get, Method::Post, Method::Delete] {
            let fake = Fake::ok(200, "null");
            let op = Op {
                kind: OpKind::Http(method),
                response: None,
                ..HEALTH
            };
            let _: () =
                block_on(Client::new(&fake).call::<(), ()>(&op, &[], &[], None)).expect("ok");
            assert!(
                fake.seen.borrow()[0]
                    .headers
                    .iter()
                    .all(|(k, _)| *k != CSRF_HEADER),
                "{method:?}"
            );
        }
    }

    #[test]
    fn the_session_operations_have_the_exact_methods_and_shapes() {
        use crate::api::ops::{GET_SESSION, LOGIN, LOGOUT};
        use crate::api::types::{Bootstrap, LoginRequest, Secret};
        let boot = r#"{"user":{"name":"a","role":"admin"},"csrf_token":"T0K","environment":"staging","idle_expires_at_ms":1,"absolute_expires_at_ms":2,"ui_bundle":null}"#;
        let fake = Fake::ok(200, boot);
        let b: Bootstrap = block_on(Client::new(&fake).get(&GET_SESSION, &[], &[])).expect("ok");
        assert_eq!(b.environment, "staging");
        assert_eq!(b.csrf_token.expose(), "T0K");
        assert!(!format!("{b:?}").contains("T0K"));
        assert_eq!(fake.seen.borrow()[0].method, Method::Get);

        let fake = Fake::ok(200, boot);
        let body = LoginRequest {
            username: "a".into(),
            password: Secret::new("pw-secret".into()),
        };
        assert!(!format!("{body:?}").contains("pw-secret"));
        let _: Bootstrap =
            block_on(Client::new(&fake).call(&LOGIN, &[], &[], Some(&body))).expect("ok");
        let seen = fake.seen.borrow();
        assert_eq!(seen[0].method, Method::Post);
        assert_eq!(
            seen[0].body.as_deref(),
            Some(br#"{"username":"a","password":"pw-secret"}"#.as_slice())
        );
        drop(seen);

        let fake = Fake::ok(204, "");
        let client = Client::new(&fake).with_csrf("T0K".into());
        let _: () = block_on(client.call::<(), ()>(&LOGOUT, &[], &[], None)).expect("ok");
        let seen = fake.seen.borrow();
        assert_eq!(seen[0].method, Method::Delete);
        assert!(seen[0].headers.contains(&(CSRF_HEADER, "T0K".to_owned())));
    }

    /// A client whose hook counts its runs.
    fn counted<'a>(fake: &'a Fake, runs: &std::rc::Rc<std::cell::Cell<u32>>) -> Client<&'a Fake> {
        let runs = std::rc::Rc::clone(runs);
        Client::new(fake).with_unauthenticated(move || runs.set(runs.get().saturating_add(1)))
    }

    #[test]
    fn a_401_runs_the_hook_once_for_every_way_of_calling() {
        // `get` and `call` with the type inferred (no turbofish), `call_detailed`, with and without a body.
        let runs = std::rc::Rc::new(std::cell::Cell::new(0));
        let fake = Fake::ok(401, "");
        let r: Result<Health, _> = block_on(counted(&fake, &runs).get(&HEALTH, &[], &[]));
        assert_eq!(r, Err(ApiError::Unauthenticated));
        assert_eq!(runs.get(), 1, "get");
        let r: Result<Health, _> =
            block_on(counted(&fake, &runs).call::<_, ()>(&HEALTH, &[], &[], None));
        assert_eq!(r, Err(ApiError::Unauthenticated));
        assert_eq!(runs.get(), 2, "call");
        let r: Result<Health, _> =
            block_on(counted(&fake, &runs).call_detailed::<_, ()>(&HEALTH, &[], &[], None));
        assert_eq!(r.map_err(|f| f.error), Err(ApiError::Unauthenticated));
        assert_eq!(runs.get(), 3, "call_detailed");
    }

    #[test]
    fn only_a_401_runs_the_hook() {
        let runs = std::rc::Rc::new(std::cell::Cell::new(0));
        for status in [200, 204, 400, 403, 404, 409, 429, 500, 502, 503] {
            let fake = Fake::ok(status, r#"{"status":"ok","remote":"up"}"#);
            let _: Result<Health, _> = block_on(counted(&fake, &runs).get(&HEALTH, &[], &[]));
        }
        // A transport failure, an oversized body, a bad parameter and a non-HTTP operation are not a `401`.
        let down = Fake {
            seen: RefCell::new(Vec::new()),
            reply: Err(TransportError::Network),
        };
        let _: Result<Health, _> = block_on(counted(&down, &runs).get(&HEALTH, &[], &[]));
        let big = Fake {
            seen: RefCell::new(Vec::new()),
            reply: Ok(Response {
                status: 401,
                body: vec![0; MAX_BODY + 1],
                retry_after: None,
            }),
        };
        let r: Result<Health, _> = block_on(counted(&big, &runs).get(&HEALTH, &[], &[]));
        assert_eq!(r, Err(ApiError::TooLarge));
        let fake = Fake::ok(401, "");
        let r: Result<Health, _> =
            block_on(counted(&fake, &runs).get(&GET_CAMERA, &[("id", "../x")], &[]));
        assert!(r.is_err());
        assert!(fake.seen.borrow().is_empty());
        assert_eq!(runs.get(), 0);
    }

    #[test]
    fn a_client_without_a_hook_and_a_cloned_one_behave() {
        let fake = Fake::ok(401, "");
        let r: Result<Health, _> = block_on(Client::new(&fake).get(&HEALTH, &[], &[]));
        assert_eq!(r, Err(ApiError::Unauthenticated));
        // A clone keeps the hook (resilience clones the transport, not the client, but a page may clone).
        let runs = std::rc::Rc::new(std::cell::Cell::new(0));
        let copy = counted(&fake, &runs).clone();
        let _: Result<Health, _> = block_on(copy.get(&HEALTH, &[], &[]));
        assert_eq!(runs.get(), 1);
    }
}
