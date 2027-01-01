//! Request and response types (ADR 0010 section 7).
//!
//! Each type is declared once by `api_type!`, which expands to the `serde` struct and to `SCHEMA` and `FIELDS`
//! built from the same tokens, so the declared fields cannot drift from the struct. Whether a field is required
//! follows from its Rust type: `Option<T>` is optional.

use serde::{Deserialize, Serialize};

/// The JSON kind of a field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A string.
    String,
    /// An integer.
    Integer,
    /// An unsigned integer of this many bits: 32 or 64 only (`u32`, `u64`). The contract test refuses any other width,
    /// because an `int32` property with a minimum of 0 admits values a `u8` or `u16` cannot hold.
    Unsigned(u8),
    /// A number that is not necessarily an integer.
    Number,
    /// A boolean.
    Boolean,
    /// An array.
    Array,
    /// An object.
    Object,
    /// A string restricted to these values.
    Enum(&'static [&'static str]),
    /// Only used as [`Field::items`]: each item is an array of exactly two `u32` ([`Cell`]).
    PairOfUnsigned,
    /// Only used as [`Field::items`]: the items are `Option<T>`, so a `null` item decodes. The wrapped kind is the
    /// kind of `T`.
    Nullable(&'static Kind),
}

/// One declared field of an API type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Field {
    /// The JSON property name.
    pub name: &'static str,
    /// The JSON kind.
    pub kind: Kind,
    /// `false` for an `Option<T>` field.
    pub required: bool,
    /// The component schema name of the nested type: the type itself for an object field, the item type for an
    /// array of objects. The contract test checks it recursively.
    pub reference: Option<&'static str>,
    /// The kind of the array items, for an array field.
    pub items: Option<Kind>,
}

impl Field {
    /// A field with no nested type and no items.
    pub const fn new(name: &'static str, kind: Kind, required: bool) -> Self {
        Self {
            name,
            kind,
            required,
            reference: None,
            items: None,
        }
    }
}

/// The schema description of one API type.
pub trait ApiType {
    /// The `OpenAPI` component schema name.
    const SCHEMA: &'static str;
    /// The declared fields.
    const FIELDS: &'static [Field];
}

/// What a Rust type means as a field.
pub trait ApiField {
    /// The JSON kind.
    const KIND: Kind;
    /// `false` for `Option<T>`.
    const REQUIRED: bool = true;
    /// The component schema name when the type is an API object (see [`Field::reference`]).
    const REFERENCE: Option<&'static str> = None;
    /// The item kind when the type is an array (see [`Field::items`]).
    const ITEMS: Option<Kind> = None;
    /// `true` when serialising the value must leave the property out (`None` of an `Option`). Every field of an
    /// `api_type!` type is skipped through this, so an optional request field is never sent as `null`.
    fn is_absent(&self) -> bool {
        false
    }
}

impl ApiField for String {
    const KIND: Kind = Kind::String;
}
impl ApiField for i64 {
    const KIND: Kind = Kind::Integer;
}
impl ApiField for u32 {
    const KIND: Kind = Kind::Unsigned(32);
}
impl ApiField for u64 {
    const KIND: Kind = Kind::Unsigned(64);
}
/// A credential carried in a body: a password or the CSRF token. It serialises as a plain string, and its `Debug`
/// output is redacted, so no type that holds one can print it by accident.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Serialize for Secret {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self)
    }
}

impl Secret {
    /// Wraps a credential.
    pub fn new(value: String) -> Self {
        Self(value)
    }

    /// The credential, for the one place that must send it (a header or a body).
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

impl ApiField for Secret {
    const KIND: Kind = Kind::String;
}
impl ApiField for bool {
    const KIND: Kind = Kind::Boolean;
}

/// A cell of the motion mask: its column and its row. The page sends them back as it got them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub struct Cell(pub [u32; 2]);

impl ApiField for Cell {
    const KIND: Kind = Kind::PairOfUnsigned;
}

impl<T: ApiField> ApiField for Vec<T> {
    const KIND: Kind = Kind::Array;
    const REFERENCE: Option<&'static str> = T::REFERENCE;
    const ITEMS: Option<Kind> = Some(if T::REQUIRED {
        T::KIND
    } else {
        Kind::Nullable(&T::KIND)
    });
}
impl<T: ApiField> ApiField for Option<T> {
    const KIND: Kind = T::KIND;
    const REQUIRED: bool = false;
    const REFERENCE: Option<&'static str> = T::REFERENCE;
    const ITEMS: Option<Kind> = T::ITEMS;
    fn is_absent(&self) -> bool {
        self.is_none()
    }
}

/// Declares an API type. The macro accepts ONLY doc comments as attributes: a `#[serde(...)]` (a rename, a flatten)
/// would change the wire names while `FIELDS` kept the Rust names, so the input pattern does not match one.
macro_rules! api_type {
    ($(#[doc = $doc:literal])* $name:ident = $schema:literal { $($(#[doc = $fdoc:literal])* $field:ident : $ty:ty),+ $(,)? }) => {
        $(#[doc = $doc])*
        #[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
        pub struct $name {
            $($(#[doc = $fdoc])* #[serde(skip_serializing_if = "ApiField::is_absent")] pub $field: $ty,)+
        }
        impl ApiType for $name {
            const SCHEMA: &'static str = $schema;
            const FIELDS: &'static [Field] = &[
                $(Field {
                    name: stringify!($field),
                    kind: <$ty as ApiField>::KIND,
                    required: <$ty as ApiField>::REQUIRED,
                    reference: <$ty as ApiField>::REFERENCE,
                    items: <$ty as ApiField>::ITEMS,
                },)+
            ];
        }
        impl ApiField for $name {
            const KIND: Kind = Kind::Object;
            const REFERENCE: Option<&'static str> = Some($schema);
        }
    };
}

/// Declares a string enum with its wire values.
macro_rules! api_enum {
    ($(#[doc = $doc:literal])* $name:ident { $($(#[doc = $vdoc:literal])* $variant:ident = $wire:literal),+ $(,)? }) => {
        $(#[doc = $doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
        pub enum $name {
            $($(#[doc = $vdoc])* #[serde(rename = $wire)] $variant,)+
        }
        impl $name {
            /// Every value of the enum as the server spells it.
            pub const VALUES: &'static [&'static str] = &[$($wire),+];
        }
        impl ApiField for $name {
            const KIND: Kind = Kind::Enum(Self::VALUES);
        }
    };
}

api_enum! {
    /// State of a camera's supervised connection.
    ConnectionState {
        /// Frames are arriving.
        Streaming = "streaming",
        /// Opening the connection.
        Connecting = "connecting",
        /// Waiting before the next attempt.
        Backoff = "backoff",
        /// Connected but unhealthy.
        Degraded = "degraded",
    }
}

api_enum! {
    /// Why a connection attempt failed.
    FailureKind {
        /// Timed out.
        Timeout = "timeout",
        /// Refused.
        Refused = "refused",
        /// Authentication failed.
        Auth = "auth",
        /// Protocol error.
        Protocol = "protocol",
        /// Wardenlens refused to make the connection.
        Denied = "denied",
        /// Anything else.
        Other = "other",
    }
}

api_enum! {
    /// The volume a recorded segment was on when listed (`StorageTierDto`, not the usage figures of `TierDto`).
    StorageTier {
        /// The fast volume.
        Hot = "hot",
        /// The archive volume.
        Archive = "archive",
        /// A tier this API version does not know.
        Other = "other",
    }
}

api_enum! {
    /// The remote-access state the health body reports (ADR 0015 section 10).
    RemoteState {
        /// Remote access is off, or no source was wired.
        NotConfigured = "not_configured",
        /// tailscaled is running.
        Up = "up",
        /// tailscaled needs a login or machine approval.
        LoginRequired = "login_required",
        /// tailscaled is missing, refused, timed out or stopped.
        Down = "down",
        /// Anything else.
        Unknown = "unknown",
    }
}

api_enum! {
    /// Whether the service has an event source for a camera: what is configured, not whether it works.
    EventSourceState {
        /// The service listens for the camera's events.
        Configured = "configured",
        /// The service has no event source for the camera's model.
        None = "none",
    }
}

api_enum! {
    /// What a user may do.
    RoleDto {
        /// Sees everything and changes only what is their own.
        Viewer = "viewer",
        /// Changes everything.
        Admin = "admin",
    }
}

api_type! {
    /// The vendor and model of a camera.
    ModelDto = "ModelDto" {
        /// Vendor id.
        vendor: String,
        /// Model id.
        model: String,
    }
}

api_type! {
    /// The stream URLs of a camera.
    StreamsDto = "StreamsDto" {
        /// Main stream.
        main: String,
        /// Sub stream, when the camera has one.
        sub: Option<String>,
    }
}

api_type! {
    /// The latest failure of a connection.
    LastFailureDto = "LastFailureDto" {
        /// What failed.
        kind: FailureKind,
        /// When, in UTC Unix milliseconds.
        at: i64,
    }
}

api_type! {
    /// The supervised connection of a camera.
    ConnectionDto = "ConnectionDto" {
        /// Current state.
        state: ConnectionState,
        /// Since when, in UTC Unix milliseconds.
        since: i64,
        /// Attempts since the last success.
        attempts: u32,
        /// Kind of the latest failure.
        error_kind: Option<FailureKind>,
        /// The latest failure.
        last_failure: Option<LastFailureDto>,
    }
}

api_type! {
    /// One camera.
    CameraDto = "CameraDto" {
        /// Inventory id.
        id: String,
        /// Name to show.
        display_name: String,
        /// Vendor and model.
        model: ModelDto,
        /// Network host.
        host: String,
        /// Stream URLs.
        streams: StreamsDto,
        /// Whether Basic authentication is answered.
        allow_basic_auth: bool,
        /// Whether the service has an event source for it.
        event_source: EventSourceState,
        /// Connection state, when supervised.
        connection: Option<ConnectionDto>,
    }
}

api_type! {
    /// Response of the camera list.
    CameraList = "CameraList" {
        /// The cameras.
        cameras: Vec<CameraDto>,
    }
}

api_type! {
    /// Response of the health endpoint.
    Health = "Health" {
        /// Always `ok` when the service answers.
        status: String,
        /// The remote-access state (ADR 0015 section 10).
        remote: RemoteState,
    }
}

api_enum! {
    /// State of the archive.
    ArchiveState {
        /// Available and taking moves.
        Available = "available",
        /// Available, but it cannot take what has to move even after evicting everything.
        Full = "full",
        /// Not available; the cause says why.
        Unavailable = "unavailable",
    }
}

api_enum! {
    /// Class of the cause of an unavailable archive. Never a path.
    UnavailableCause {
        /// The root is missing, not a directory, a symlink, or cannot be opened.
        Missing = "missing",
        /// On the filesystem of the hot tier (an unmounted disk).
        SameFilesystem = "same_filesystem",
        /// Mounted read-only.
        ReadOnly = "read_only",
        /// The marker file is missing.
        NoMarker = "no_marker",
        /// Several moves to it failed in a row.
        MoveFailures = "move_failures",
        /// Zero capacity or overflowing arithmetic.
        Unusable = "unusable",
        /// The probe's own calls failed.
        ProbeFailed = "probe_failed",
        /// Anything else, also before the first check.
        Other = "other",
    }
}

api_enum! {
    /// Why the latest storage check failed.
    TickError {
        /// The hot volume could not be probed or is unusable.
        HotVolume = "hot_volume",
        /// The index could not be read.
        Index = "index",
        /// The planner refused its input.
        Plan = "plan",
        /// Anything else.
        Other = "other",
    }
}

api_type! {
    /// One storage tier.
    TierDto = "TierDto" {
        /// Segment rows on the tier.
        segments: u64,
        /// Free bytes, when measured.
        free_bytes: Option<u64>,
        /// Free space in percent, when measured.
        free_percent: Option<u32>,
        /// Capacity in bytes, when measured.
        total_bytes: Option<u64>,
        /// The configured floor in percent.
        min_free_percent: Option<u32>,
        /// Whether free space is under the floor.
        below_floor: Option<bool>,
        /// End of the newest segment, UTC Unix milliseconds.
        newest_segment: Option<i64>,
        /// End of the oldest segment, UTC Unix milliseconds.
        oldest_segment: Option<i64>,
    }
}

api_type! {
    /// The archive tier and its state. The server flattens the tier into it, so its fields are those of [`TierDto`] and two
    /// more; [`ArchiveDto::tier`] gives them back as one.
    ArchiveDto = "ArchiveDto" {
        /// Segment rows on the tier.
        segments: u64,
        /// Free bytes, when measured.
        free_bytes: Option<u64>,
        /// Free space in percent, when measured.
        free_percent: Option<u32>,
        /// Capacity in bytes, when measured.
        total_bytes: Option<u64>,
        /// The configured floor in percent.
        min_free_percent: Option<u32>,
        /// Whether free space is under the floor.
        below_floor: Option<bool>,
        /// End of the newest segment, UTC Unix milliseconds.
        newest_segment: Option<i64>,
        /// End of the oldest segment, UTC Unix milliseconds.
        oldest_segment: Option<i64>,
        /// The state.
        state: ArchiveState,
        /// Present exactly when the state is unavailable.
        unavailable_cause: Option<UnavailableCause>,
    }
}

impl ArchiveDto {
    /// The figures of the tier.
    #[must_use]
    pub const fn tier(&self) -> TierDto {
        TierDto {
            segments: self.segments,
            free_bytes: self.free_bytes,
            free_percent: self.free_percent,
            total_bytes: self.total_bytes,
            min_free_percent: self.min_free_percent,
            below_floor: self.below_floor,
            newest_segment: self.newest_segment,
            oldest_segment: self.oldest_segment,
        }
    }
}

api_type! {
    /// Storage status.
    StorageDto = "StorageDto" {
        /// The hot tier.
        hot: TierDto,
        /// The archive tier.
        archive: ArchiveDto,
        /// Times, since start, a segment was left alone because nothing could be concluded about it.
        unverified_total: u64,
        /// Files moved into a quarantine since start.
        quarantined_total: u64,
        /// Checks since start, per volume, that found it under its floor.
        floor_breaches_total: u64,
        /// When storage was last checked, UTC Unix milliseconds; absent before the first check.
        last_tick: Option<i64>,
        /// Why the latest check failed; absent when it succeeded.
        last_error: Option<TickError>,
    }
}

api_type! {
    /// One recorded segment.
    SegmentDto = "SegmentDto" {
        /// Segment id.
        id: u64,
        /// Camera id.
        camera: String,
        /// Start, UTC Unix milliseconds.
        started_at: i64,
        /// End, UTC Unix milliseconds.
        ended_at: i64,
        /// Duration in milliseconds.
        duration: u64,
        /// Size in bytes.
        bytes: u64,
        /// The tier holding the file.
        tier: StorageTier,
    }
}

api_type! {
    /// One page of segments.
    SegmentList = "SegmentList" {
        /// The segments, ordered by start time then id.
        segments: Vec<SegmentDto>,
        /// Cursor of the next page; absent on the last page.
        next_cursor: Option<String>,
    }
}

api_type! {
    /// One event, as the list and the event socket both send it (`EventDto`). The kind, the sources and the end reason
    /// are read as text, never as enums: the server may add a value, and a card shows whatever it is as text only.
    EventDto = "EventDto" {
        /// The event id.
        id: u64,
        /// The camera id.
        camera: String,
        /// The kind, such as `person` or `motion`.
        kind: String,
        /// The channels that were active at any time in the event.
        sources: Vec<String>,
        /// Start, UTC Unix milliseconds.
        started_at: i64,
        /// End, UTC Unix milliseconds; `null` (read as absent) while the event is open.
        ended_at: Option<i64>,
        /// Why it ended; `null` (read as absent) while open.
        end_reason: Option<String>,
        /// True when `ended_at` is not the end of the activity.
        truncated: bool,
        /// What is thought of the event: `none`, `pending`, `real` or `filtered`; read by `verdict::Verdict::of`. Absent from a
        /// server that does not judge events yet.
        verdict: Option<String>,
        /// Why it is a false alarm; `null` (read as absent) unless `verdict` is `filtered`.
        filter_reason: Option<String>,
    }
}

api_type! {
    /// One page of events, newest first.
    EventList = "EventList" {
        /// The events: `started_at` descending, then id descending.
        events: Vec<EventDto>,
        /// Cursor of the next page; `null` (read as absent) on the last page.
        next_cursor: Option<String>,
    }
}

api_enum! {
    /// The verdicts that a user can give.
    UserVerdict {
        /// It is no false alarm.
        Real = "real",
    }
}

api_type! {
    /// What a user says about an event.
    VerdictRequest = "VerdictRequest" {
        /// The verdict.
        verdict: UserVerdict,
    }
}

api_type! {
    /// The answer to it.
    VerdictResponse = "VerdictResponse" {
        /// The event as it is stored now.
        event: EventDto,
    }
}

api_type! {
    /// The login request body.
    LoginRequest = "LoginRequest" {
        /// The login name.
        username: String,
        /// The password.
        password: Secret,
    }
}

api_type! {
    /// The user part of the bootstrap body.
    BootstrapUser = "BootstrapUser" {
        /// The login name.
        name: String,
        /// `admin` or `viewer`.
        role: String,
    }
}

api_type! {
    /// The body of the login and of the session bootstrap.
    Bootstrap = "Bootstrap" {
        /// The signed-in user.
        user: BootstrapUser,
        /// The CSRF token to send as `X-Wardenlens-Csrf`.
        csrf_token: Secret,
        /// `production` or `staging`.
        environment: String,
        /// When the session ends unless it is used before, Unix milliseconds.
        idle_expires_at_ms: i64,
        /// When the session ends whatever happens, Unix milliseconds; without such a limit the same as
        /// `idle_expires_at_ms`.
        absolute_expires_at_ms: i64,
        /// The UI bundle id, when the server has one.
        ui_bundle: Option<String>,
        /// The password was generated for the user, who has to choose their own first (ADR 0020 section 4).
        must_change_password: Option<bool>,
        /// A login and an own password change count as a fresh check; the session bootstrap never has one.
        fresh: Option<FreshCheck>,
    }
}

api_type! {
    /// A fresh check (ADR 0020 section 5): the password was asked a moment ago.
    FreshCheck = "FreshCheck" {
        /// Sent as `X-Wardenlens-Fresh`; it lives only in the memory of the page.
        fresh_token: Secret,
        /// How long it counts, seconds.
        valid_secs: u64,
    }
}

api_type! {
    /// The body of an own password change.
    OwnPasswordRequest = "OwnPasswordRequest" {
        /// The current password.
        current: Secret,
        /// The new one.
        new: Secret,
        /// Whether the own passkeys go too.
        remove_passkeys: bool,
        /// Whether the own API keys go too.
        revoke_keys: bool,
    }
}

api_type! {
    /// A passkey or an API key. Two may have the same name.
    AccessItem = "AccessItem" {
        /// The name its user gave it.
        name: String,
        /// Unix milliseconds.
        created_at_ms: i64,
        /// Unix milliseconds; missing when it was never used.
        last_used_at_ms: Option<i64>,
    }
}

api_type! {
    /// The body of a fresh check.
    VerifyRequest = "VerifyRequest" {
        /// The password of the signed-in user.
        password: Secret,
    }
}

api_type! {
    /// One user, as an admin sees them.
    UserDto = "UserDto" {
        /// The id.
        id: i64,
        /// The name for the login.
        name: String,
        /// The role.
        role: RoleDto,
        /// Cannot log in.
        disabled: bool,
        /// Unix milliseconds.
        created_at_ms: i64,
        /// The password was generated and not changed yet.
        must_change_password: bool,
        /// Whether the user can log in with a password.
        password_enabled: bool,
        /// How many passkeys the user has.
        passkeys: u32,
        /// How many API keys of the user are active.
        active_keys: u32,
        /// How many logins of the user have not ended.
        active_logins: u32,
    }
}

api_type! {
    /// Every user, oldest first.
    UserList = "UserList" {
        /// The users.
        users: Vec<UserDto>,
    }
}

api_type! {
    /// A user to add.
    NewUserRequest = "NewUserRequest" {
        /// The name.
        name: String,
        /// The role.
        role: RoleDto,
    }
}

api_type! {
    /// The added user and their password, which is shown once.
    AddedUser = "AddedUser" {
        /// The user.
        user: UserDto,
        /// The generated password.
        password: Secret,
    }
}

api_type! {
    /// A change of a user: exactly one of the fields (`users::Action::request`).
    UserChangeRequest = "UserChangeRequest" {
        /// Another role.
        role: Option<RoleDto>,
        /// Whether the user cannot log in.
        disabled: Option<bool>,
    }
}

api_type! {
    /// What goes with the old password when a new one is generated.
    ResetRequest = "ResetRequest" {
        /// Whether the user's passkeys go too.
        remove_passkeys: bool,
        /// Whether the user's API keys go too.
        revoke_keys: bool,
    }
}

api_type! {
    /// A generated password, which is shown once.
    GeneratedPassword = "GeneratedPassword" {
        /// The password.
        password: Secret,
    }
}

api_type! {
    /// What besides the password lets a user in.
    UserAccess = "UserAccess" {
        /// The passkeys.
        passkeys: Vec<AccessItem>,
        /// The active API keys.
        keys: Vec<AccessItem>,
    }
}

api_type! {
    /// The caller's API keys.
    KeyList = "KeyList" {
        /// The active ones.
        keys: Vec<AccessItem>,
    }
}

api_type! {
    /// The caller's passkeys.
    PasskeyList = "PasskeyList" {
        /// All of them.
        passkeys: Vec<AccessItem>,
    }
}

api_type! {
    /// A user's UI preferences (the `get_preferences` and `put_preferences` operations). The ranges are in
    /// `preferences::Field::range`.
    Preferences = "Preferences" {
        /// Most tiles in the live grid.
        grid_max: u32,
        /// Recap playback speed.
        recap_speed: u32,
        /// How far "recent motion" looks back, minutes.
        recent_motion_minutes: u32,
        /// Smallest tile height, CSS pixels.
        tile_min_height: u32,
        /// Smallest tile width, CSS pixels.
        tile_min_width: u32,
    }
}

api_type! {
    /// The effective live and clip limits of the capabilities document (`LiveCapabilityLimits`).
    LiveCapabilityLimits = "LiveCapabilityLimits" {
        /// Live streams, every transport together.
        live_streams: u32,
        /// Live streams of one principal.
        live_streams_per_principal: u32,
        /// Media streams (live, clip, recap, download) of one h2 connection.
        media_streams_per_connection: u32,
        /// The live share of that budget: how many HTTP tiles a page opens.
        live_streams_per_connection: u32,
        /// Live streams of remote clients.
        remote_streams: u32,
        /// Live streams of one remote principal.
        remote_streams_per_principal: u32,
        /// `max_concurrent_streams` of an h2 connection.
        h2_max_concurrent_streams: u32,
        /// The hard cap of one hub's retained window, bytes.
        live_window_bytes: u64,
        /// The longest requested clip range, seconds.
        clip_max_span_secs: u32,
        /// The largest clip, bytes.
        clip_max_bytes: u64,
        /// The longest recap, seconds.
        recap_max_secs: u32,
        /// A recap considers events that ended within this many seconds of now.
        recap_window_secs: u32,
    }
}

api_type! {
    /// What this connection may use for live video and what the server advises (`get_live_capabilities`). The names are
    /// read as text, never as enums: the server may add a transport (`transports` is an open list).
    LiveCapabilities = "LiveCapabilities" {
        /// `local` or `remote`.
        client_class: String,
        /// Whether the connection runs over TLS.
        tls: bool,
        /// `h2` or `http/1.1`.
        http_version: String,
        /// The transports this client may use.
        transports: Vec<String>,
        /// The advised transport: `http` or `ws`.
        recommended: String,
        /// The stream names.
        streams: Vec<String>,
        /// The mode names.
        modes: Vec<String>,
        /// The effective limits.
        limits: LiveCapabilityLimits,
    }
}

api_enum! {
    /// What the false-alarm filter of a camera does now (ADR 0017 section 8).
    MaskState {
        /// The server does not know yet what is stored.
        Loading = "loading",
        /// What is stored cannot be read.
        AreasUnreadable = "areas_unreadable",
        /// The video is not analysed.
        NotAnalysed = "not_analysed",
        /// Switched off.
        Off = "off",
        /// The ignored areas cover over a quarter of the picture.
        TooLarge = "too_large",
        /// No area is ignored yet.
        Learning = "learning",
        /// Usual movement is filtered.
        Active = "active",
    }
}

api_enum! {
    /// Why the video of a camera is not analysed (ADR 0017 section 9).
    NotAnalysed {
        /// The configuration says so.
        Disabled = "disabled",
        /// The camera has no sub stream.
        NoSubStream = "no_sub_stream",
        /// The sub stream has another codec.
        CodecUnsupported = "codec_unsupported",
        /// No video arrives.
        SourceDown = "source_down",
        /// The decoder is not installed.
        DecoderMissing = "decoder_missing",
        /// The decoder cannot be locked in.
        SandboxUnavailable = "sandbox_unavailable",
        /// The decoder has ended.
        DecoderFailed = "decoder_failed",
        /// It has just begun.
        WarmingUp = "warming_up",
    }
}

api_type! {
    /// The filtered events by reason.
    FilteredDto = "FilteredDto" {
        /// Movement that is usual there.
        usual_motion: u64,
        /// Something close to the lens.
        streak: u64,
        /// Only the light changed.
        light_change: u64,
        /// It moved only where the user does not watch.
        not_watched: u64,
    }
}

api_type! {
    /// The motion events of a camera that have ended, by verdict.
    CountsDto = "CountsDto" {
        /// When the counting began, in UTC Unix milliseconds.
        since: Option<i64>,
        /// No false alarm.
        real: u64,
        /// Shown without a judgement.
        none: u64,
        /// The filtered ones.
        filtered: FilteredDto,
    }
}

api_type! {
    /// What is learned by day or in infrared.
    ModeProgressDto = "ModeProgressDto" {
        /// The learned cells.
        learned_cells: u32,
        /// The others that have moved.
        moved_cells: u32,
        /// The most hours with movement of one of those.
        most_hours: u32,
    }
}

api_type! {
    /// How far the learning is, in analysed video.
    ProgressDto = "ProgressDto" {
        /// Whole blocks of 8 hours.
        blocks: u32,
        /// Whole hours of the running block.
        hours: u32,
        /// Whole slots of 5 minutes of the running hour.
        slots: u32,
        /// By day.
        day: ModeProgressDto,
        /// In infrared.
        infrared: ModeProgressDto,
    }
}

api_enum! {
    /// How the camera films.
    MaskMode {
        /// By day.
        Day = "day",
        /// In infrared, at night.
        Infrared = "infrared",
    }
}

api_type! {
    /// Connected learned cells.
    LearnedAreaDto = "LearnedAreaDto" {
        /// The cells.
        cells: Vec<Cell>,
        /// No administrator has seen all of them yet.
        new: bool,
    }
}

api_type! {
    /// What is learned.
    LearnedDto = "LearnedDto" {
        /// By day.
        day: Vec<LearnedAreaDto>,
        /// In infrared.
        infrared: Vec<LearnedAreaDto>,
    }
}

api_type! {
    /// The filter of a camera.
    MotionMaskDto = "MotionMaskDto" {
        /// The width of the grid in cells.
        columns: u32,
        /// Its height.
        rows: u32,
        /// What it does.
        state: MaskState,
        /// Only for [`MaskState::NotAnalysed`].
        cause: Option<NotAnalysed>,
        /// The mode in use; `None` before the first picture.
        mode: Option<MaskMode>,
        /// What is learned.
        learned: LearnedDto,
        /// What a change must send back.
        revision: Option<String>,
        /// The view of the camera for which the areas are.
        view: Option<String>,
        /// The same.
        read_in_block: Option<u32>,
        /// The switch.
        filter: Option<bool>,
        /// Areas of the user.
        added: Option<Vec<Cell>>,
        /// The same.
        removed: Option<Vec<Cell>>,
        /// The same.
        locked: Option<Vec<Cell>>,
        /// The same: nobody is reported there.
        not_watched: Option<Vec<Cell>>,
        /// The events so far.
        counts: CountsDto,
        /// How far the learning is.
        progress: Option<ProgressDto>,
    }
}

api_type! {
    /// The switch and the areas that replace those of a camera.
    MotionMaskRequest = "MotionMaskRequest" {
        /// As it was read.
        revision: String,
        /// As it was read.
        read_in_block: u32,
        /// The switch.
        filter: bool,
        /// Areas of the user.
        added: Vec<Cell>,
        /// The same.
        removed: Vec<Cell>,
        /// The same.
        locked: Vec<Cell>,
        /// The same: nobody is reported there.
        not_watched: Vec<Cell>,
    }
}

/// A type's schema description, for the registry below.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TypeInfo {
    /// The `OpenAPI` component schema name.
    pub schema: &'static str,
    /// The declared fields.
    pub fields: &'static [Field],
}

impl TypeInfo {
    /// The description of `T`.
    pub const fn of<T: ApiType>() -> Self {
        Self {
            schema: T::SCHEMA,
            fields: T::FIELDS,
        }
    }
}

/// Every declared type. The contract test checks each against the specification and checks that each operation's
/// `request` and `response` name is listed.
pub const TYPES: &[TypeInfo] = &[
    TypeInfo::of::<ModelDto>(),
    TypeInfo::of::<StreamsDto>(),
    TypeInfo::of::<LastFailureDto>(),
    TypeInfo::of::<ConnectionDto>(),
    TypeInfo::of::<CameraDto>(),
    TypeInfo::of::<CameraList>(),
    TypeInfo::of::<Health>(),
    TypeInfo::of::<TierDto>(),
    TypeInfo::of::<ArchiveDto>(),
    TypeInfo::of::<StorageDto>(),
    TypeInfo::of::<SegmentDto>(),
    TypeInfo::of::<SegmentList>(),
    TypeInfo::of::<EventDto>(),
    TypeInfo::of::<EventList>(),
    TypeInfo::of::<VerdictRequest>(),
    TypeInfo::of::<VerdictResponse>(),
    TypeInfo::of::<LoginRequest>(),
    TypeInfo::of::<BootstrapUser>(),
    TypeInfo::of::<Bootstrap>(),
    TypeInfo::of::<FreshCheck>(),
    TypeInfo::of::<OwnPasswordRequest>(),
    TypeInfo::of::<AccessItem>(),
    TypeInfo::of::<KeyList>(),
    TypeInfo::of::<VerifyRequest>(),
    TypeInfo::of::<UserDto>(),
    TypeInfo::of::<UserList>(),
    TypeInfo::of::<NewUserRequest>(),
    TypeInfo::of::<AddedUser>(),
    TypeInfo::of::<UserChangeRequest>(),
    TypeInfo::of::<ResetRequest>(),
    TypeInfo::of::<GeneratedPassword>(),
    TypeInfo::of::<UserAccess>(),
    TypeInfo::of::<PasskeyList>(),
    TypeInfo::of::<Preferences>(),
    TypeInfo::of::<LiveCapabilityLimits>(),
    TypeInfo::of::<LiveCapabilities>(),
    TypeInfo::of::<FilteredDto>(),
    TypeInfo::of::<CountsDto>(),
    TypeInfo::of::<ModeProgressDto>(),
    TypeInfo::of::<ProgressDto>(),
    TypeInfo::of::<LearnedAreaDto>(),
    TypeInfo::of::<LearnedDto>(),
    TypeInfo::of::<MotionMaskDto>(),
    TypeInfo::of::<MotionMaskRequest>(),
];

/// A string enum's name and values, for the registry below.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnumInfo {
    /// The `OpenAPI` component schema name.
    pub schema: &'static str,
    /// The values.
    pub values: &'static [&'static str],
}

/// Every declared enum, checked against the specification by name (a response enum must accept every value the
/// specification lists).
pub const ENUMS: &[EnumInfo] = &[
    EnumInfo {
        schema: "RoleDto",
        values: RoleDto::VALUES,
    },
    EnumInfo {
        schema: "UserVerdictDto",
        values: UserVerdict::VALUES,
    },
    EnumInfo {
        schema: "ArchiveStateDto",
        values: ArchiveState::VALUES,
    },
    EnumInfo {
        schema: "UnavailableCauseDto",
        values: UnavailableCause::VALUES,
    },
    EnumInfo {
        schema: "TickErrorDto",
        values: TickError::VALUES,
    },
    EnumInfo {
        schema: "ConnectionStateDto",
        values: ConnectionState::VALUES,
    },
    EnumInfo {
        schema: "EventSourceDto",
        values: EventSourceState::VALUES,
    },
    EnumInfo {
        schema: "FailureKindDto",
        values: FailureKind::VALUES,
    },
    EnumInfo {
        schema: "RemoteStateDto",
        values: RemoteState::VALUES,
    },
    EnumInfo {
        schema: "StorageTierDto",
        values: StorageTier::VALUES,
    },
    EnumInfo {
        schema: "MaskStateDto",
        values: MaskState::VALUES,
    },
    EnumInfo {
        schema: "NotAnalysedDto",
        values: NotAnalysed::VALUES,
    },
    EnumInfo {
        schema: "ModeDto",
        values: MaskMode::VALUES,
    },
];
