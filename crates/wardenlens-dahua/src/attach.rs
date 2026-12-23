//! From nothing to an open event stream: connect, ask, answer the challenge (note 2, 3, 10).
//!
//! A credential is sent at most once per attempt, twice when the camera calls the first nonce
//! stale and the login limit has room for it. A 401 or 403 to it is final (ADR 0012 5.2, amended
//! by #318). How often it is sent across attempts is bounded by [`crate::logins`].

use http_body_util::Empty;
use hyper::body::{Bytes, Incoming};
use hyper::header::{AUTHORIZATION, CONTENT_TYPE, HOST, HeaderValue, WWW_AUTHENTICATE};
use hyper::{Request, Response};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::timeout;
use wardenlens_core::camera::{Credential, CredentialSource};
use wardenlens_core::mode::{Connector, EgressPurpose, EgressRequest};
use wardenlens_core::time::{Clock, DurationMs, MonotonicClock};

use crate::boundary::Boundary;
use crate::challenge::{DigestChallenge, Offer, select};
use crate::digest::{basic_authorization, client_nonce, digest_authorization};
use crate::http::Http;
use crate::logins::Logins;
use crate::parser::Parser;
use crate::session_error::{SessionError, Step};
use crate::source::Target;
use crate::stamp::{Clocks, duration};

/// How long opening one connection may take (ADR 0002 section 5, as for Baichuan).
pub const CONNECT_TIMEOUT: DurationMs = DurationMs::from_secs(3);
/// How long sending one request and receiving the whole head of its response may take (our
/// choice; ADR 0002 section 3 measured up to 1.5 s).
pub const RESPONSE_TIMEOUT: DurationMs = DurationMs::from_secs(10);
/// How long the rest of a 401 may take before a new connection is opened instead (our choice).
const SKIP_TIMEOUT: DurationMs = DurationMs::from_secs(1);

const METHOD: &str = "GET";
/// The request target, with raw brackets, so that it is also the Digest `uri` (note 2.1, 2.3).
const TARGET: &str = "/cgi-bin/eventManager.cgi?action=attach&codes=[All]";

/// What the source remembers about authentication between attempts. No `Debug`: it holds a nonce.
#[derive(Default)]
pub(crate) struct Memory {
    pub(crate) logins: Logins,
    /// The nonce answered last and how often. Some cameras issue the same nonce again and refuse
    /// a repeated count (note 10.3).
    answered: Option<NonceCount>,
    /// The second request of a connection got no response that could be read (a close, a broken
    /// connection, a timeout or a malformed head): from then on the answer to a challenge goes
    /// out on a new connection.
    never_reuse: bool,
}

/// A nonce and how often it was answered.
type NonceCount = (Vec<u8>, u32);

impl Memory {
    /// The nonce count of the next answer to `nonce`. It is used up only when that answer is
    /// sent.
    fn next_count(&self, nonce: &[u8]) -> u32 {
        match &self.answered {
            Some((last, count)) if last == nonce => count.saturating_add(1),
            _ => 1,
        }
    }
}

/// The answer to a challenge, ready to be sent.
struct Answer {
    authorization: HeaderValue,
    /// What it uses up when it is sent; `None` for Basic.
    count: Option<NonceCount>,
}

/// An open event stream. Its response head was a 200.
pub(crate) struct EventStream<S: AsyncRead + AsyncWrite + Unpin> {
    pub(crate) http: Http<S>,
    pub(crate) body: Incoming,
    pub(crate) parser: Parser,
}

pub(crate) struct Attach<'a, C, W, M> {
    pub(crate) target: &'a Target,
    pub(crate) connector: &'a C,
    pub(crate) clocks: &'a Clocks<W, M>,
    pub(crate) memory: &'a mut Memory,
}

/// The connection a 401 came on, when it takes another request.
type Reusable<S> = Option<Http<S>>;

impl<C, W, M> Attach<'_, C, W, M>
where
    C: Connector,
    C::Stream: AsyncRead + AsyncWrite + Unpin,
    W: Clock,
    M: MonotonicClock,
{
    pub(crate) async fn run<K: CredentialSource>(
        mut self,
        credentials: &K,
    ) -> Result<EventStream<C::Stream>, SessionError> {
        let credential = match credentials.credential(&self.target.camera) {
            Ok(Some(credential)) => credential,
            Ok(None) => return Err(SessionError::NoCredential),
            Err(_) => return Err(SessionError::CredentialUnavailable),
        };
        let mut http = self.dial().await?;
        let asked = ask(&mut http, self.request(None)?).await?;
        match asked.status().as_u16() {
            200 => return open(http, asked),
            401 => {}
            status => return Err(SessionError::Rejected(status)),
        }
        let offer = self.offer(&asked)?;
        let answer = match &offer {
            Offer::Digest(challenge) => self.digest(challenge, &credential)?,
            Offer::Basic => Answer {
                authorization: basic_authorization(&credential)?,
                count: None,
            },
        };
        let reusable = self.reusable(http, asked).await;
        let (http, answered) = self.log_in(reusable, answer).await?;
        let Offer::Digest(first) = offer else {
            return accepted(http, answered);
        };
        // The camera says that the digest was right and only the nonce too old. That is believed
        // once, and only with another nonce.
        let second = match self.offer(&answered) {
            Ok(Offer::Digest(next))
                if answered.status().as_u16() == 401 && next.stale && next.nonce != first.nonce =>
            {
                next
            }
            _ => return accepted(http, answered),
        };
        // The camera may still count the first answer as a failed login.
        if self.memory.logins.slowed() {
            return Err(SessionError::StaleNonce);
        }
        let answer = self.digest(&second, &credential)?;
        let reusable = self.reusable(http, answered).await;
        let (http, answered) = self.log_in(reusable, answer).await?;
        accepted(http, answered)
    }

    /// Every connection is a new request to the connector (ADR 0014).
    async fn dial(&self) -> Result<Http<C::Stream>, SessionError> {
        let request = EgressRequest {
            purpose: EgressPurpose::Camera,
            host: self.target.host.clone(),
            port: self.target.port.get(),
        };
        let stream = timeout(duration(CONNECT_TIMEOUT), self.connector.connect(request))
            .await
            .map_err(|_| SessionError::Timeout(Step::Connect))?
            .map_err(SessionError::Egress)?;
        Http::new(stream).await
    }

    fn request(
        &self,
        authorization: Option<HeaderValue>,
    ) -> Result<Request<Empty<Bytes>>, SessionError> {
        let host = format!("{}:{}", self.target.host.url_host(), self.target.port);
        let mut request = Request::builder()
            .method(METHOD)
            .uri(TARGET)
            .header(HOST, host);
        if let Some(value) = authorization {
            request = request.header(AUTHORIZATION, value);
        }
        // The parts are constants, a checked host and a checked header value.
        request
            .body(Empty::new())
            .map_err(|_| SessionError::CredentialNotSendable)
    }

    fn offer(&self, response: &Response<Incoming>) -> Result<Offer, SessionError> {
        let fields = response.headers().get_all(WWW_AUTHENTICATE);
        let fields = fields.iter().map(HeaderValue::as_bytes);
        Ok(select(fields, self.target.allow_basic_auth)?)
    }

    fn digest(
        &self,
        challenge: &DigestChallenge,
        credential: &Credential,
    ) -> Result<Answer, SessionError> {
        let count = self.memory.next_count(&challenge.nonce);
        let nonce = client_nonce()?;
        Ok(Answer {
            authorization: digest_authorization(
                challenge, credential, METHOD, TARGET, count, &nonce,
            )?,
            count: Some((challenge.nonce.clone(), count)),
        })
    }

    /// Finishes a 401, so that the answer can go out on the same connection if the camera keeps
    /// it open.
    async fn reusable(
        &self,
        mut http: Http<C::Stream>,
        response: Response<Incoming>,
    ) -> Reusable<C::Stream> {
        if self.memory.never_reuse {
            return None;
        }
        let skipped = timeout(duration(SKIP_TIMEOUT), http.skip(response.into_body())).await;
        matches!(skipped, Ok(true)).then_some(http)
    }

    /// Sends the request with the credential, the only place that does.
    async fn log_in(
        &mut self,
        reusable: Reusable<C::Stream>,
        answer: Answer,
    ) -> Result<(Http<C::Stream>, Response<Incoming>), SessionError> {
        let request = self.request(Some(answer.authorization))?;
        let reused = reusable.is_some();
        let mut http = match reusable {
            Some(http) => http,
            None => self.dial().await?,
        };
        self.memory.logins.sending(self.clocks.now());
        if answer.count.is_some() {
            self.memory.answered = answer.count;
        }
        let response = ask(&mut http, request).await;
        if reused && response.is_err() {
            self.memory.never_reuse = true;
        }
        let response = response?;
        if response.status().as_u16() == 200 {
            self.memory.logins.accepted();
        }
        Ok((http, response))
    }
}

async fn ask<S: AsyncRead + AsyncWrite + Unpin>(
    http: &mut Http<S>,
    request: Request<Empty<Bytes>>,
) -> Result<Response<Incoming>, SessionError> {
    timeout(duration(RESPONSE_TIMEOUT), http.send(request))
        .await
        .map_err(|_| SessionError::Timeout(Step::ResponseHead))?
}

/// Judges the response to a request with a credential.
fn accepted<S: AsyncRead + AsyncWrite + Unpin>(
    http: Http<S>,
    response: Response<Incoming>,
) -> Result<EventStream<S>, SessionError> {
    match response.status().as_u16() {
        200 => open(http, response),
        status @ (401 | 403) => Err(SessionError::LoginRefused(status)),
        status => Err(SessionError::Rejected(status)),
    }
}

/// The event stream of a 200 (note 3.1).
fn open<S: AsyncRead + AsyncWrite + Unpin>(
    http: Http<S>,
    response: Response<Incoming>,
) -> Result<EventStream<S>, SessionError> {
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let parser = Parser::new(&Boundary::from_content_type(content_type)?);
    Ok(EventStream {
        http,
        body: response.into_body(),
        parser,
    })
}
