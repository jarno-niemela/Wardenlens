//! Browser-only code: the `fetch` transport and document access. Compiled for `wasm32` only.

use js_sys::Uint8Array;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;
use web_sys::{Headers, RequestCredentials, RequestInit, RequestMode, RequestRedirect};

use crate::api::client::{MAX_BODY, Request, Response, Transport, TransportError};
use crate::theme::Theme;

/// The same-origin `fetch` transport: `mode: "same-origin"` (a cross-origin URL is refused by the browser, so the
/// request can never leave the origin), `credentials: "same-origin"` and `redirect: "error"` (a redirect is a failure,
/// never followed to another place).
#[derive(Debug, Clone, Copy, Default)]
pub struct FetchTransport;

impl Transport for FetchTransport {
    async fn send(&self, req: Request) -> Result<Response, TransportError> {
        let window = web_sys::window().ok_or(TransportError::Network)?;
        let init = RequestInit::new();
        init.set_method(req.method.as_str());
        init.set_mode(RequestMode::SameOrigin);
        init.set_credentials(RequestCredentials::SameOrigin);
        init.set_redirect(RequestRedirect::Error);
        let headers = Headers::new().map_err(|_| TransportError::Network)?;
        for (name, value) in &req.headers {
            headers
                .set(name, value)
                .map_err(|_| TransportError::Network)?;
        }
        init.set_headers(&headers);
        if let Some(body) = &req.body {
            init.set_body(&Uint8Array::from(body.as_slice()));
        }
        let promise = window.fetch_with_str_and_init(&req.url, &init);
        let value = JsFuture::from(promise)
            .await
            .map_err(|_| TransportError::Network)?;
        let response: web_sys::Response = value.dyn_into().map_err(|_| TransportError::Network)?;
        // Refuse an oversized body from its declared length before reading it, and again from the bytes read.
        if let Ok(Some(len)) = response.headers().get("content-length")
            && len.parse::<usize>().is_ok_and(|n| n > MAX_BODY)
        {
            return Err(TransportError::TooLarge);
        }
        let buffer = JsFuture::from(
            response
                .array_buffer()
                .map_err(|_| TransportError::Network)?,
        )
        .await
        .map_err(|_| TransportError::Network)?;
        let bytes = Uint8Array::new(&buffer);
        if usize::try_from(bytes.length()).map_or(true, |n| n > MAX_BODY) {
            return Err(TransportError::TooLarge);
        }
        Ok(Response {
            status: response.status(),
            body: bytes.to_vec(),
        })
    }
}

/// Applies the theme to the document element's `data-theme` attribute. Failures are ignored: the theme is cosmetic.
pub fn apply_theme(theme: Theme) {
    let Some(root) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.document_element())
    else {
        return;
    };
    let _ = match theme.attribute() {
        Some(value) => root.set_attribute("data-theme", value),
        None => root.remove_attribute("data-theme"),
    };
}
