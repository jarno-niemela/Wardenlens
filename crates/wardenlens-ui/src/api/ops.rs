//! The single operation table (ADR 0010 section 7). This is the only file in the crate that may contain an `/api/`
//! path; `tests/source_scan.rs` enforces that.

/// An HTTP method of an operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// `GET`.
    Get,
    /// `POST`.
    Post,
    /// `PUT`.
    Put,
    /// `PATCH`.
    Patch,
    /// `DELETE`.
    Delete,
}

impl Method {
    /// The method token as sent on the wire and as the lower-case key in an `OpenAPI` path item.
    pub const fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Patch => "PATCH",
            Method::Delete => "DELETE",
        }
    }
}

/// How an operation is invoked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    /// A plain request and response.
    Http(Method),
    /// A WebSocket upgrade (a `GET`). No row uses this yet: the contract test fails closed on one until the message
    /// schemas of ADR 0007 and ADR 0008 are wired in (ADR 0010 section 7, check 7).
    Ws,
}

/// The type of a query parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryKind {
    /// A string.
    String,
    /// An integer, negative values allowed.
    Integer,
    /// An integer that is never negative: a leading `-` is refused before a URL exists.
    Unsigned,
    /// A string restricted to these values (the contract test checks them against the spec's `enum`).
    Enum(&'static [&'static str]),
    /// A boolean.
    Boolean,
}

/// One query parameter of an operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueryParam {
    /// The name, exactly as in the `OpenAPI` document. Query names come only from here.
    pub name: &'static str,
    /// The value type.
    pub kind: QueryKind,
    /// Whether the server requires it.
    pub required: bool,
}

/// The path template of an [`Op`], for example `/api/v1/cameras/{id}`.
///
/// The text is readable only inside `crate::api` (#649, SEC-10): a page cannot turn an operation into a string, so it
/// cannot hand the browser an API URL that skips the hooked client. The pages get the few URLs they need from
/// `api::urls`. `Debug` shows no text for the same reason.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct OpPath(&'static str);

impl OpPath {
    /// A path template. Only the operation table makes one (and the host-only `api::spec` for tests).
    pub(in crate::api) const fn new(template: &'static str) -> Self {
        Self(template)
    }

    /// The template text.
    pub(in crate::api) const fn as_str(self) -> &'static str {
        self.0
    }
}

impl std::fmt::Debug for OpPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OpPath(..)")
    }
}

/// One API operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Op {
    /// The `operationId` this row mirrors in spirit; a stable name for tests and messages.
    pub id: &'static str,
    /// Method or WebSocket.
    pub kind: OpKind,
    /// The path template exactly as in `docs/openapi.json`, for example `/api/v1/cameras/{id}`.
    pub path: OpPath,
    /// The names of the `{...}` template parameters, in template order.
    pub path_params: &'static [&'static str],
    /// The query parameters.
    pub query: &'static [QueryParam],
    /// The `OpenAPI` component schema name of the JSON request body, if any.
    pub request: Option<&'static str>,
    /// The `OpenAPI` component schema name of the JSON success response, if any.
    pub response: Option<&'static str>,
}

/// `GET /api/v1/health`.
pub const HEALTH: Op = Op {
    id: "health",
    kind: OpKind::Http(Method::Get),
    path: OpPath::new("/api/v1/health"),
    path_params: &[],
    query: &[],
    request: None,
    response: Some("Health"),
};

/// `GET /api/v1/cameras`.
pub const LIST_CAMERAS: Op = Op {
    id: "list_cameras",
    kind: OpKind::Http(Method::Get),
    path: OpPath::new("/api/v1/cameras"),
    path_params: &[],
    query: &[],
    request: None,
    response: Some("CameraList"),
};

/// `GET /api/v1/cameras/{id}`.
pub const GET_CAMERA: Op = Op {
    id: "get_camera",
    kind: OpKind::Http(Method::Get),
    path: OpPath::new("/api/v1/cameras/{id}"),
    path_params: &["id"],
    query: &[],
    request: None,
    response: Some("CameraDto"),
};

/// `GET /api/v1/cameras/{id}/motion-mask`: what the false-alarm filter of a camera does and has learned (#912).
pub const GET_MOTION_MASK: Op = Op {
    id: "get_motion_mask",
    kind: OpKind::Http(Method::Get),
    path: OpPath::new("/api/v1/cameras/{id}/motion-mask"),
    path_params: &["id"],
    query: &[],
    request: None,
    response: Some("MotionMaskDto"),
};

/// `PUT /api/v1/cameras/{id}/motion-mask`: replaces the areas and the switch of the filter, for an admin. It answers once
/// they are stored.
pub const PUT_MOTION_MASK: Op = Op {
    id: "put_motion_mask",
    kind: OpKind::Http(Method::Put),
    path: OpPath::new("/api/v1/cameras/{id}/motion-mask"),
    path_params: &["id"],
    query: &[],
    request: Some("MotionMaskRequest"),
    response: Some("MotionMaskDto"),
};

/// `GET /api/v1/recordings`.
pub const LIST_RECORDINGS: Op = Op {
    id: "list_recordings",
    kind: OpKind::Http(Method::Get),
    path: OpPath::new("/api/v1/recordings"),
    path_params: &[],
    query: &[
        QueryParam {
            name: "camera",
            kind: QueryKind::String,
            required: true,
        },
        QueryParam {
            name: "from",
            kind: QueryKind::String,
            required: false,
        },
        QueryParam {
            name: "to",
            kind: QueryKind::String,
            required: false,
        },
        QueryParam {
            name: "limit",
            kind: QueryKind::Unsigned,
            required: false,
        },
        QueryParam {
            name: "cursor",
            kind: QueryKind::String,
            required: false,
        },
    ],
    request: None,
    response: Some("SegmentList"),
};

/// `GET /api/v1/session`: the session bootstrap (user, role, environment and the CSRF token).
pub const GET_SESSION: Op = Op {
    id: "get_session",
    kind: OpKind::Http(Method::Get),
    path: OpPath::new("/api/v1/session"),
    path_params: &[],
    query: &[],
    request: None,
    response: Some("Bootstrap"),
};

/// `POST /api/v1/session`: logs in.
pub const LOGIN: Op = Op {
    id: "login",
    kind: OpKind::Http(Method::Post),
    path: OpPath::new("/api/v1/session"),
    path_params: &[],
    query: &[],
    request: Some("LoginRequest"),
    response: Some("Bootstrap"),
};

/// `DELETE /api/v1/session`: logs out; the server answers `204`.
pub const LOGOUT: Op = Op {
    id: "logout",
    kind: OpKind::Http(Method::Delete),
    path: OpPath::new("/api/v1/session"),
    path_params: &[],
    query: &[],
    request: None,
    response: None,
};

/// `GET /api/v1/me/preferences`: the caller's UI preferences, read only through `preferences_owner`.
pub const GET_PREFERENCES: Op = Op {
    id: "get_preferences",
    kind: OpKind::Http(Method::Get),
    path: OpPath::new("/api/v1/me/preferences"),
    path_params: &[],
    query: &[],
    request: None,
    response: Some("Preferences"),
};

/// `PUT /api/v1/me/preferences`: replaces the caller's UI preferences and answers what was stored.
pub const PUT_PREFERENCES: Op = Op {
    id: "put_preferences",
    kind: OpKind::Http(Method::Put),
    path: OpPath::new("/api/v1/me/preferences"),
    path_params: &[],
    query: &[],
    request: Some("Preferences"),
    response: Some("Preferences"),
};

/// `POST /api/v1/me/password`: another password for the caller, and a new session in place of all their logins.
pub const CHANGE_OWN_PASSWORD: Op = Op {
    id: "change_own_password",
    kind: OpKind::Http(Method::Post),
    path: OpPath::new("/api/v1/me/password"),
    path_params: &[],
    query: &[],
    request: Some("OwnPasswordRequest"),
    response: Some("Bootstrap"),
};

/// `GET /api/v1/me/passkeys`: the caller's passkeys.
pub const GET_MY_PASSKEYS: Op = Op {
    id: "my_passkeys",
    kind: OpKind::Http(Method::Get),
    path: OpPath::new("/api/v1/me/passkeys"),
    path_params: &[],
    query: &[],
    request: None,
    response: Some("PasskeyList"),
};

/// `GET /api/v1/me/keys`: the caller's API keys.
pub const GET_MY_KEYS: Op = Op {
    id: "my_keys",
    kind: OpKind::Http(Method::Get),
    path: OpPath::new("/api/v1/me/keys"),
    path_params: &[],
    query: &[],
    request: None,
    response: Some("KeyList"),
};

/// `POST /api/v1/session/verify`: asks the password again; the answer is the token for the changes that need it.
pub const VERIFY_SESSION: Op = Op {
    id: "verify_session",
    kind: OpKind::Http(Method::Post),
    path: OpPath::new("/api/v1/session/verify"),
    path_params: &[],
    query: &[],
    request: Some("VerifyRequest"),
    response: Some("FreshCheck"),
};

/// `GET /api/v1/users`: every user, for an admin.
pub const LIST_USERS: Op = Op {
    id: "list_users",
    kind: OpKind::Http(Method::Get),
    path: OpPath::new("/api/v1/users"),
    path_params: &[],
    query: &[],
    request: None,
    response: Some("UserList"),
};

/// `POST /api/v1/users`: adds a user with a generated password.
pub const ADD_USER: Op = Op {
    id: "add_user",
    kind: OpKind::Http(Method::Post),
    path: OpPath::new("/api/v1/users"),
    path_params: &[],
    query: &[],
    request: Some("NewUserRequest"),
    response: Some("AddedUser"),
};

/// `PATCH /api/v1/users/{id}`: another role, or whether the user can log in.
pub const CHANGE_USER: Op = Op {
    id: "change_user",
    kind: OpKind::Http(Method::Patch),
    path: OpPath::new("/api/v1/users/{id}"),
    path_params: &["id"],
    query: &[],
    request: Some("UserChangeRequest"),
    response: Some("UserDto"),
};

/// `DELETE /api/v1/users/{id}`; the server answers `204`.
pub const DELETE_USER: Op = Op {
    id: "delete_user",
    kind: OpKind::Http(Method::Delete),
    path: OpPath::new("/api/v1/users/{id}"),
    path_params: &["id"],
    query: &[],
    request: None,
    response: None,
};

/// `GET /api/v1/users/{id}/access`: what besides the password lets the user in.
pub const GET_USER_ACCESS: Op = Op {
    id: "user_access",
    kind: OpKind::Http(Method::Get),
    path: OpPath::new("/api/v1/users/{id}/access"),
    path_params: &["id"],
    query: &[],
    request: None,
    response: Some("UserAccess"),
};

/// `POST /api/v1/users/{id}/password`: another generated password.
pub const RESET_PASSWORD: Op = Op {
    id: "reset_password",
    kind: OpKind::Http(Method::Post),
    path: OpPath::new("/api/v1/users/{id}/password"),
    path_params: &["id"],
    query: &[],
    request: Some("ResetRequest"),
    response: Some("GeneratedPassword"),
};

/// `GET /api/v1/storage`: the storage tiers, their use and the latest check. It names no path.
pub const GET_STORAGE: Op = Op {
    id: "get_storage",
    kind: OpKind::Http(Method::Get),
    path: OpPath::new("/api/v1/storage"),
    path_params: &[],
    query: &[],
    request: None,
    response: Some("StorageDto"),
};

/// `GET /api/v1/live/capabilities`: what this connection may use for live video and what the server recommends (ADR 0008
/// section 8, task #570). The player reads it once per page for `recommended` and `limits.live_streams_per_connection`,
/// through `stream::capabilities`, and falls back to its own detection when the answer is missing or invalid.
pub const GET_LIVE_CAPABILITIES: Op = Op {
    id: "get_live_capabilities",
    kind: OpKind::Http(Method::Get),
    path: OpPath::new("/api/v1/live/capabilities"),
    path_params: &[],
    query: &[],
    request: None,
    response: Some("LiveCapabilities"),
};

/// `GET /api/v1/cameras/{id}/live`: the live fMP4 stream over HTTP (ADR 0008 section 4). The body is read as a stream
/// by the player, never as JSON, so there is no response type. `stream` and `mode` take the values of
/// `crate::stream::Role` and `crate::stream::Mode`.
pub const LIVE_STREAM: Op = Op {
    id: "live_stream",
    kind: OpKind::Http(Method::Get),
    path: OpPath::new("/api/v1/cameras/{id}/live"),
    path_params: &["id"],
    query: &[
        QueryParam {
            name: "stream",
            kind: QueryKind::String,
            required: false,
        },
        QueryParam {
            name: "mode",
            kind: QueryKind::String,
            required: false,
        },
    ],
    request: None,
    response: None,
};

/// `GET /api/v1/cameras/{id}/live/ws`: the same stream over a WebSocket (ADR 0008 section 5). The upgrade is a `GET`
/// with the same query; the table row is `OpKind::Http` because the contract test fails closed on `OpKind::Ws` until the
/// message-schema check exists (ADR 0010 section 7, check 7). The player builds the URL with `build_url` and turns the
/// scheme into `ws` or `wss` (`stream::plan::ws_url`); the text messages are tested against their schema in
/// `stream::socket`.
pub const LIVE_STREAM_WS: Op = Op {
    id: "live_ws",
    kind: OpKind::Http(Method::Get),
    path: OpPath::new("/api/v1/cameras/{id}/live/ws"),
    path_params: &["id"],
    query: &[
        QueryParam {
            name: "stream",
            kind: QueryKind::String,
            required: false,
        },
        QueryParam {
            name: "mode",
            kind: QueryKind::String,
            required: false,
        },
    ],
    request: None,
    response: None,
};

/// `GET /api/v1/cameras/{id}/clip`: a recorded range as one fragmented MP4 (ADR 0008 section 10), played in the
/// full-screen view (task #309) and saved with `download=1`. The body is read as bytes by the player, never as JSON, so
/// there is no response type. `from` and `to` are RFC 3339 (`timeline::rfc3339`); `download` is `1` or absent.
pub const GET_CLIP: Op = Op {
    id: "get_clip",
    kind: OpKind::Http(Method::Get),
    path: OpPath::new("/api/v1/cameras/{id}/clip"),
    path_params: &["id"],
    query: &[
        QueryParam {
            name: "from",
            kind: QueryKind::String,
            required: true,
        },
        QueryParam {
            name: "to",
            kind: QueryKind::String,
            required: true,
        },
        QueryParam {
            name: "download",
            kind: QueryKind::String,
            required: false,
        },
    ],
    request: None,
    response: None,
};

/// `GET /api/v1/cameras/{id}/recap`: a clip of the camera's latest eligible closed event, from 2 s before its start to its end
/// at most 30 s (ADR 0008 section 10), looped by the motion tiles of the live grid (task #326). The body is read as bytes,
/// never as JSON, so there is no response type. The tiles send no `kind`.
pub const GET_RECAP: Op = Op {
    id: "get_recap",
    kind: OpKind::Http(Method::Get),
    path: OpPath::new("/api/v1/cameras/{id}/recap"),
    path_params: &["id"],
    query: &[QueryParam {
        name: "kind",
        kind: QueryKind::String,
        required: false,
    }],
    request: None,
    response: None,
};

/// `GET /api/v1/events`: one page of events, newest first (task #325). A `kind` needs both `from` and `to`, at most 7 days
/// apart (the server answers 400 otherwise); the Recent page's `recent::Query` never builds a request that breaks that. A
/// `cursor` is bound to the other parameters of the page it came from, so a later page repeats them unchanged.
pub const LIST_EVENTS: Op = Op {
    id: "list_events",
    kind: OpKind::Http(Method::Get),
    path: OpPath::new("/api/v1/events"),
    path_params: &[],
    query: &[
        QueryParam {
            name: "camera",
            kind: QueryKind::String,
            required: false,
        },
        QueryParam {
            name: "kind",
            kind: QueryKind::String,
            required: false,
        },
        QueryParam {
            name: "from",
            kind: QueryKind::String,
            required: false,
        },
        QueryParam {
            name: "to",
            kind: QueryKind::String,
            required: false,
        },
        QueryParam {
            name: "limit",
            kind: QueryKind::Unsigned,
            required: false,
        },
        QueryParam {
            name: "show",
            kind: QueryKind::String,
            required: false,
        },
        QueryParam {
            name: "cursor",
            kind: QueryKind::String,
            required: false,
        },
    ],
    request: None,
    response: Some("EventList"),
};

/// `POST /api/v1/events/{id}/verdict`: an admin says that an event is no false alarm (#841). It answers once that is stored.
pub const SET_EVENT_VERDICT: Op = Op {
    id: "set_event_verdict",
    kind: OpKind::Http(Method::Post),
    path: OpPath::new("/api/v1/events/{id}/verdict"),
    path_params: &["id"],
    query: &[],
    request: Some("VerdictRequest"),
    response: Some("VerdictResponse"),
};

/// `GET /api/v1/events/ws`: the event socket (ADR 0007 section 9; `events-ws.schema.json`). The upgrade is a `GET` with no
/// query; the table row is `OpKind::Http` for the reason of [`LIVE_STREAM_WS`] (the contract test fails closed on
/// `OpKind::Ws`). The page builds the URL with `build_url` and turns the scheme into `ws` or `wss`
/// (`stream::plan::ws_url`). The text messages are read by `event_stream`, whose tests use frames written from the schema by
/// hand: nothing checks them against `events-ws.schema.json` automatically.
pub const EVENTS_WS: Op = Op {
    id: "events_ws",
    kind: OpKind::Http(Method::Get),
    path: OpPath::new("/api/v1/events/ws"),
    path_params: &[],
    query: &[],
    request: None,
    response: None,
};

/// Every operation the UI may call. A page task adds its rows here and nowhere else.
pub const OPS: &[Op] = &[
    HEALTH,
    LIST_CAMERAS,
    GET_CAMERA,
    GET_MOTION_MASK,
    PUT_MOTION_MASK,
    LIST_RECORDINGS,
    GET_SESSION,
    LOGIN,
    LOGOUT,
    GET_PREFERENCES,
    PUT_PREFERENCES,
    CHANGE_OWN_PASSWORD,
    GET_MY_PASSKEYS,
    GET_MY_KEYS,
    VERIFY_SESSION,
    LIST_USERS,
    ADD_USER,
    CHANGE_USER,
    DELETE_USER,
    GET_USER_ACCESS,
    RESET_PASSWORD,
    GET_STORAGE,
    GET_LIVE_CAPABILITIES,
    LIVE_STREAM,
    LIVE_STREAM_WS,
    GET_CLIP,
    GET_RECAP,
    LIST_EVENTS,
    SET_EVENT_VERDICT,
    EVENTS_WS,
];

#[cfg(test)]
mod tests {
    use super::*;

    /// `OpPath`'s `Debug` shows no path text, however it is printed, alone or inside its `Op` (#649: a page cannot turn an
    /// operation into an API URL, not even through a log line).
    #[test]
    fn an_op_path_never_prints_its_text() {
        assert!(OPS.len() > 1, "the table to loop over");
        for op in OPS {
            let text = op.path.as_str();
            for shown in [
                format!("{:?}", op.path),
                format!("{:#?}", op.path),
                format!("{op:?}"),
                format!("{op:#?}"),
            ] {
                assert!(!shown.contains("/api/"), "{}: {shown}", op.id);
                assert!(!shown.contains(text), "{}: {shown}", op.id);
            }
            assert_eq!(format!("{:?}", op.path), "OpPath(..)", "{}", op.id);
        }
    }
}
