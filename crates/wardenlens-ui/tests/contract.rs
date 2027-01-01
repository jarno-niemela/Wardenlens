//! The R1 contract test (ADR 0010 section 7): every operation and every type of the UI client is checked against
//! `docs/openapi.json`. The checks fail closed: an unresolvable `$ref` or a schema keyword the resolver does not
//! understand is an error, never a pass. The fabricated-input tests at the end make every check fail on purpose
//! (TEST-8), so a check that silently stopped checking would be noticed.

#![cfg(not(target_arch = "wasm32"))]
#![expect(
    clippy::expect_used,
    clippy::panic,
    clippy::items_after_statements,
    clippy::arithmetic_side_effects,
    clippy::too_many_lines,
    reason = "test helper code: a failing helper must fail the test loudly"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Value, json};
use wardenlens_ui::api::ops::{Method, OPS, Op, OpKind, QueryKind, QueryParam};
use wardenlens_ui::api::spec as api_spec;
use wardenlens_ui::api::types::{ENUMS, Field, Kind, TYPES, TypeInfo};
use wardenlens_ui::recent::{KINDS, MAX_KIND_SPAN_MS};

type Res<T = ()> = Result<T, String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    Request,
    Response,
}

// ---------------------------------------------------------------------------------------------------------------
// Resolver
// ---------------------------------------------------------------------------------------------------------------

const KEYWORDS: &[&str] = &[
    "$ref",
    "type",
    "format",
    "minimum",
    "maximum",
    "minLength",
    "maxLength",
    "pattern",
    "description",
    "title",
    "properties",
    "required",
    "items",
    "minItems",
    "maxItems",
    "allOf",
    "oneOf",
    "anyOf",
    "enum",
    "additionalProperties",
    "example",
    "deprecated",
    "default",
];

#[derive(Debug, Default, Clone)]
struct Resolved {
    kinds: BTreeSet<String>,
    /// Response view: some part (own type and enum together, the `$ref` target, a branch) admits null, so the client must
    /// decode it. Request view is `admits_null`. See the comment where both are settled at the end of `resolve`.
    nullable: bool,
    /// Request view: null passes every constraint seen (`None`: none states anything about null).
    admits_null: Option<bool>,
    props: BTreeMap<String, Value>,
    required: BTreeSet<String>,
    enums: Option<BTreeSet<String>>,
    items: Option<Value>,
    minimum: Option<f64>,
    format: Option<String>,
    /// The schema bounds the number of array items (`minItems` or `maxItems`). A response array of any length decodes
    /// into a `Vec`; a request array the client builds could break the bound, which this test cannot prove.
    item_bounds: bool,
    /// The bounds themselves, `minItems` and `maxItems`, of the schema or its `$ref` target (not of a branch).
    item_count: [Option<u64>; 2],
}

fn load_spec() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/openapi.json");
    let text = std::fs::read_to_string(&path).expect("docs/openapi.json is committed");
    serde_json::from_str(&text).expect("docs/openapi.json is JSON")
}

fn schema_ref_name(value: &str) -> Res<&str> {
    value
        .strip_prefix("#/components/schemas/")
        .filter(|n| !n.is_empty() && !n.contains('/'))
        .ok_or_else(|| format!("unresolvable $ref {value:?}"))
}

fn resolve(spec: &Value, schema: &Value, depth: u32) -> Res<Resolved> {
    if depth > 16 {
        return Err("schema nesting too deep (a $ref cycle?)".into());
    }
    let obj = schema.as_object().ok_or("a schema is not an object")?;
    if let Some(k) = obj.keys().find(|k| !KEYWORDS.contains(&k.as_str())) {
        return Err(format!("unsupported schema keyword {k:?}"));
    }
    let mut out = Resolved::default();
    if let Some(r) = obj.get("$ref") {
        let name = schema_ref_name(r.as_str().ok_or("$ref is not a string")?)?;
        let target = spec
            .pointer(&format!("/components/schemas/{name}"))
            .ok_or_else(|| format!("unresolvable $ref to {name:?}"))?;
        out = resolve(spec, target, depth + 1)?;
    }
    if let Some(f) = obj.get("format") {
        out.format = Some(f.as_str().ok_or("`format` is not a string")?.to_owned());
    }
    if let Some(m) = obj.get("minimum") {
        out.minimum = Some(m.as_f64().ok_or("`minimum` is not a number")?);
    }
    if let Some(items) = obj.get("items") {
        out.items = Some(items.clone());
    }
    for (key, bound) in ["minItems", "maxItems"]
        .into_iter()
        .zip(&mut out.item_count)
    {
        if let Some(n) = obj.get(key) {
            let n = n
                .as_u64()
                .ok_or_else(|| format!("`{key}` is not a non-negative integer"))?;
            *bound = Some(n);
            out.item_bounds = true;
        }
    }
    // Whether each constraint this schema states itself admits null: `None` when it states none. The schema is nullable
    // only if EVERY constraint present admits null (`type: string` with `enum: [null, "a"]` accepts no null).
    let mut type_admits_null: Option<bool> = None;
    let mut enum_admits_null: Option<bool> = None;
    match obj.get("type") {
        None => {}
        Some(Value::String(t)) => {
            if t == "null" {
                type_admits_null = Some(true);
            } else {
                type_admits_null = Some(false);
                out.kinds.insert(t.clone());
            }
        }
        Some(Value::Array(ts)) => {
            type_admits_null = Some(false);
            for t in ts {
                match t.as_str() {
                    Some("null") => type_admits_null = Some(true),
                    Some(t) => {
                        out.kinds.insert(t.to_owned());
                    }
                    None => return Err("a `type` entry is not a string".into()),
                }
            }
        }
        Some(_) => return Err("`type` is neither a string nor an array".into()),
    }
    if let Some(props) = obj.get("properties") {
        for (k, v) in props.as_object().ok_or("`properties` is not an object")? {
            out.props.insert(k.clone(), v.clone());
        }
        out.kinds.insert("object".into());
    }
    if let Some(req) = obj.get("required") {
        for r in req.as_array().ok_or("`required` is not an array")? {
            out.required.insert(
                r.as_str()
                    .ok_or("a `required` entry is not a string")?
                    .to_owned(),
            );
        }
    }
    if let Some(e) = obj.get("enum") {
        let mut set = BTreeSet::new();
        enum_admits_null = Some(false);
        for v in e.as_array().ok_or("`enum` is not an array")? {
            // `null` among the values (the `end_reason` of an open event) is the enum admitting null, which makes the
            // field nullable only when the type admits it too (settled after both are read).
            if v.is_null() {
                enum_admits_null = Some(true);
                continue;
            }
            set.insert(
                v.as_str()
                    .ok_or("a non-string enum value is not supported")?
                    .to_owned(),
            );
        }
        out.enums = Some(set);
    }
    // The `$ref` target (already in `out`), the node's own type and its own enum all hold: AND them (request view).
    out.admits_null = and_null(
        out.admits_null,
        and_null(type_admits_null, enum_admits_null),
    );
    // Response view, within one node: type and enum together (`type: string` with `enum: [null, a]` accepts no null).
    out.nullable |= and_null(type_admits_null, enum_admits_null) == Some(true);
    if let Some(all) = obj.get("allOf") {
        for branch in all.as_array().ok_or("`allOf` is not an array")? {
            let b = resolve(spec, branch, depth + 1)?;
            out.kinds.extend(b.kinds);
            out.nullable |= b.nullable;
            out.admits_null = and_null(out.admits_null, b.admits_null);
            for (k, v) in b.props {
                // Two branches that both define a property: both constraints hold and this resolver keeps only one.
                if out.props.insert(k.clone(), v).is_some() {
                    return Err(format!(
                        "allOf branches both define property {k:?}; not supported"
                    ));
                }
            }
            out.required.extend(b.required);
            out.item_bounds |= b.item_bounds;
            absorb_scalars(&mut out, b.items, b.minimum, b.format);
            // allOf: every branch holds, so the allowed values are the INTERSECTION of the enums.
            out.enums = intersect_enums(out.enums.take(), b.enums);
        }
    }
    for key in ["oneOf", "anyOf"] {
        if let Some(any) = obj.get(key) {
            // Fail closed on a union: merging branches widens the accepted values in ways no single client type can
            // follow. The only shape allowed is ONE non-null branch plus an optional exact null branch.
            let branches: Vec<&Value> = any
                .as_array()
                .ok_or("`oneOf`/`anyOf` is not an array")?
                .iter()
                .collect();
            let non_null: Vec<&&Value> = branches.iter().filter(|b| !is_null_branch(b)).collect();
            // A union admits null when its null branch does; otherwise as its one branch does (ANDed with the node below).
            let mut union_null = (non_null.len() < branches.len()).then_some(true);
            if union_null.is_some() {
                out.nullable = true;
            }
            match non_null.as_slice() {
                [] => {}
                [only] => {
                    let b = resolve(spec, only, depth + 1)?;
                    out.nullable |= b.nullable;
                    if union_null.is_none() {
                        union_null = b.admits_null;
                    }
                    out.kinds.extend(b.kinds);
                    for (k, v) in b.props {
                        out.props.entry(k).or_insert(v);
                    }
                    out.required.extend(b.required);
                    out.item_bounds |= b.item_bounds;
                    absorb_scalars(&mut out, b.items, b.minimum, b.format);
                    // The branch and the outer schema both hold: intersect, never replace.
                    out.enums = intersect_enums(out.enums.take(), b.enums);
                }
                _ => {
                    return Err(format!(
                        "a {key} with {} non-null branches is not supported (only one non-null branch plus null)",
                        non_null.len()
                    ));
                }
            }
            out.admits_null = and_null(out.admits_null, union_null);
        }
    }
    Ok(out)
}

/// Both constraints hold, so null passes only if it passes each one that states something; `None` constrains nothing.
fn and_null(a: Option<bool>, b: Option<bool>) -> Option<bool> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a && b),
        (a, b) => a.or(b),
    }
}

/// Whether the client must treat the schema as nullable. The rule is direction-aware, and it is decided here for every
/// caller. A RESPONSE is decoded by the client: it must cope with null whenever ANY part of the schema admits it (how
/// utoipa writes a nullable `$ref`: the target plus a sibling `type`), so `nullable` is the OR over the parts. A REQUEST
/// is built by the client: it may send null only if EVERY constraining part admits it (own type and enum, the `$ref`
/// target, every `allOf` branch, the single non-null `oneOf`/`anyOf` branch), so `admits_null` is the AND.
fn is_nullable(r: &Resolved, dir: Direction) -> bool {
    match dir {
        Direction::Response => r.nullable,
        Direction::Request => r.admits_null == Some(true),
    }
}

/// Both sets must hold, so the allowed values are their intersection; a missing set does not constrain.
fn intersect_enums(
    a: Option<BTreeSet<String>>,
    b: Option<BTreeSet<String>>,
) -> Option<BTreeSet<String>> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.intersection(&b).cloned().collect()),
        (a, b) => a.or(b),
    }
}

/// Takes `items`, `minimum` and `format` from a nested schema when this one has none.
fn absorb_scalars(
    out: &mut Resolved,
    items: Option<Value>,
    minimum: Option<f64>,
    format: Option<String>,
) {
    if out.items.is_none() {
        out.items = items;
    }
    if out.minimum.is_none() {
        out.minimum = minimum;
    }
    if out.format.is_none() {
        out.format = format;
    }
}

/// A branch is the null branch ONLY if it is exactly `{"type": "null"}` or `{"enum": [null]}` (a description is
/// allowed). A branch with only an `enum`, only a `$ref` or no type at all is a non-null branch.
fn is_null_branch(branch: &Value) -> bool {
    let Some(obj) = branch.as_object() else {
        return false;
    };
    if !obj
        .keys()
        .all(|k| ["type", "enum", "description"].contains(&k.as_str()))
    {
        return false;
    }
    let type_null = obj.get("type") == Some(&json!("null"));
    let enum_null = obj.get("enum") == Some(&json!([null]));
    (type_null && !obj.contains_key("enum"))
        || (enum_null && (type_null || !obj.contains_key("type")))
}

// ---------------------------------------------------------------------------------------------------------------
// Checks
// ---------------------------------------------------------------------------------------------------------------

/// The spec kind that a client kind decodes (response) or may send (request). The principle is SUBSET: in a response
/// every non-null kind the spec allows must be decodable by the client kind; in a request the client kind must be one
/// the spec accepts.
fn kind_ok(kind: Kind, p: &Resolved, dir: Direction) -> Res {
    if let Kind::Nullable(_) = kind {
        return Err("Kind::Nullable is only valid as the item kind of an array".into());
    }
    if kind == Kind::PairOfUnsigned {
        return Err("Kind::PairOfUnsigned is only valid as the item kind of an array".into());
    }
    let decodes = |spec_kind: &str| match kind {
        Kind::String | Kind::Enum(_) => spec_kind == "string",
        Kind::Integer | Kind::Unsigned(_) => spec_kind == "integer",
        Kind::Number => spec_kind == "number" || spec_kind == "integer",
        Kind::Boolean => spec_kind == "boolean",
        Kind::Array => spec_kind == "array",
        Kind::Object => spec_kind == "object",
        Kind::Nullable(_) | Kind::PairOfUnsigned => false,
    };
    if let Kind::Unsigned(bits) = kind
        && !matches!(bits, 32 | 64)
    {
        return Err(format!(
            "u{bits} is not supported: only 32 and 64 bit unsigned integers can be proven"
        ));
    }
    let ok = match dir {
        Direction::Response => !p.kinds.is_empty() && p.kinds.iter().all(|k| decodes(k)),
        Direction::Request => {
            let sendable: &[&str] = match kind {
                Kind::String | Kind::Enum(_) => &["string"],
                Kind::Integer | Kind::Unsigned(_) => &["integer", "number"],
                Kind::Number => &["number"],
                Kind::Boolean => &["boolean"],
                Kind::Array => &["array"],
                Kind::Object => &["object"],
                Kind::Nullable(_) | Kind::PairOfUnsigned => &[],
            };
            sendable.iter().any(|k| p.kinds.contains(*k))
        }
    };
    if !ok {
        return Err(format!(
            "kind {kind:?} does not fit the spec kinds {:?} ({dir:?})",
            p.kinds
        ));
    }
    if kind == Kind::Integer && dir == Direction::Request && p.minimum.is_some_and(|m| m >= 0.0) {
        return Err(
            "a signed integer may send a negative value the spec's minimum of 0 or more refuses"
                .into(),
        );
    }
    if kind == Kind::Integer
        && dir == Direction::Response
        && !matches!(p.format.as_deref(), Some("int32" | "int64"))
    {
        return Err(format!(
            "i64 over the spec format {:?}: it must be int32 or int64",
            p.format
        ));
    }
    if let (Kind::Unsigned(bits), Direction::Response) = (kind, dir) {
        // The spec must not admit a value an unsigned type of this width cannot hold: a minimum of 0 or more, and an
        // `int32` (up to u32) or `int32`/`int64` (u64) format.
        if !p.minimum.is_some_and(|m| m >= 0.0) {
            return Err(format!(
                "u{bits} over a spec integer with no `minimum` of 0 or more"
            ));
        }
        let holds = matches!(
            (bits, p.format.as_deref()),
            (..=32, Some("int32")) | (64, Some("int32" | "int64"))
        );
        if !holds {
            return Err(format!("u{bits} over the spec format {:?}", p.format));
        }
    }
    match (kind, dir, &p.enums) {
        (Kind::Enum(values), Direction::Response, Some(spec)) => {
            let client: BTreeSet<String> = values.iter().map(|s| (*s).to_owned()).collect();
            if let Some(missing) = spec.difference(&client).next() {
                return Err(format!(
                    "the client enum does not accept the spec value {missing:?}"
                ));
            }
        }
        (Kind::Enum(values), Direction::Request, Some(spec)) => {
            if let Some(extra) = values.iter().find(|v| !spec.contains(**v)) {
                return Err(format!(
                    "the client enum may send {extra:?}, which the spec does not list"
                ));
            }
        }
        // A response enum over a free string: the spec admits any string, the client decodes only its values.
        (Kind::Enum(_), Direction::Response, None) => {
            return Err(
                "the client declares an enum but the spec property is a free string".into(),
            );
        }
        // (A request enum over a free string falls to the arm below: it only ever sends values the spec accepts.)
        // A free string can send values an enum spec rejects.
        (Kind::String, Direction::Request, Some(_)) => {
            return Err("the client sends free strings but the spec property is an enum".into());
        }
        _ => {}
    }
    Ok(())
}

/// Whether `pair` is exactly an array of two integers that a `u32` holds: the client decodes and sends nothing else.
fn pair_ok(spec: &Value, pair: &Resolved, dir: Direction) -> Res {
    if !pair.kinds.iter().eq(["array"]) || pair.nullable {
        return Err(format!("a pair over the spec kinds {:?}", pair.kinds));
    }
    if pair.item_count != [Some(2); 2] {
        return Err(format!(
            "a pair over an array of {:?} items",
            pair.item_count
        ));
    }
    let number = pair.items.as_ref().ok_or("the spec pair has no `items`")?;
    let number = resolve(spec, number, 0)?;
    if number.nullable {
        return Err("a number of the pair may be null".into());
    }
    kind_ok(Kind::Unsigned(32), &number, dir)
}

/// Checks the client type `name` (with `fields`) against the spec schema of the same name.
fn check_type(
    spec: &Value,
    types: &[TypeInfo],
    name: &str,
    fields: &[Field],
    dir: Direction,
) -> Res {
    let schema = spec
        .pointer(&format!("/components/schemas/{name}"))
        .ok_or_else(|| format!("schema {name} is not in the spec"))?;
    if dir == Direction::Request
        && let Some(branches) = one_key_union(schema)
    {
        return check_one_key_union(spec, types, name, fields, &branches);
    }
    let r = resolve(spec, schema, 0)?;
    check_fields(spec, types, name, fields, &r, dir, 0)?;
    // The body schema itself: it must be an object and nothing else (not null, not a string).
    kind_ok(Kind::Object, &r, dir).map_err(|e| format!("{name} body: {e}"))?;
    if r.nullable {
        return Err(format!(
            "{name} body may be null but the client decodes {name}"
        ));
    }
    if dir == Direction::Request && r.kinds.len() != 1 {
        return Err(format!(
            "{name} body must be exactly an object, the spec allows {:?}",
            r.kinds
        ));
    }
    Ok(())
}

/// The branches of a `oneOf` of objects with one required property each and nothing else, as utoipa writes a Rust enum whose
/// variants carry a value (`{"role": ..}` or `{"disabled": ..}`); `None` for any other schema.
fn one_key_union(schema: &Value) -> Option<Vec<(String, Value)>> {
    let obj = schema.as_object()?;
    if obj.keys().any(|k| k != "oneOf" && k != "description") {
        return None;
    }
    let branches = obj.get("oneOf")?.as_array()?;
    let one_key = |branch: &Value| {
        let b = branch.as_object()?;
        let known = ["type", "description", "properties", "required"];
        let (props, required) = (b.get("properties")?.as_object()?, b.get("required")?);
        let key = props.keys().next()?.clone();
        let exact = props.len() == 1
            && *required == json!([key])
            && b.get("type") == Some(&json!("object"))
            && b.keys().all(|k| known.contains(&k.as_str()));
        exact.then(|| (key, branch.clone()))
    };
    (branches.len() > 1).then_some(())?;
    branches.iter().map(one_key).collect()
}

/// The client's type for such a union has one optional field for each branch, no more and no fewer, and every field fits its
/// branch. That exactly one is set is up to the code that builds it (tested there: `users_tests.rs`).
fn check_one_key_union(
    spec: &Value,
    types: &[TypeInfo],
    name: &str,
    fields: &[Field],
    branches: &[(String, Value)],
) -> Res {
    let keys: BTreeSet<&str> = branches.iter().map(|(key, _)| key.as_str()).collect();
    let ours: BTreeSet<&str> = fields.iter().map(|f| f.name).collect();
    if keys.len() != branches.len() || keys != ours {
        return Err(format!(
            "{name}: the client has {ours:?}, the spec one of {keys:?}"
        ));
    }
    for (key, branch) in branches {
        for f in fields.iter().filter(|f| f.name == key) {
            if f.required {
                return Err(format!(
                    "{name}.{key} is always sent, but the spec takes only one of {keys:?}"
                ));
            }
            // Sent alone, the field is what the branch requires.
            let alone = Field {
                required: true,
                ..*f
            };
            let r = resolve(spec, branch, 0)?;
            check_fields(spec, types, name, &[alone], &r, Direction::Request, 0)?;
        }
    }
    Ok(())
}

/// Checks `fields` against an already resolved object schema, recursing into nested types and array items. A nested
/// type that is not in `types` is an error, so a type missing from the registry cannot escape the check.
fn check_fields(
    spec: &Value,
    types: &[TypeInfo],
    name: &str,
    fields: &[Field],
    r: &Resolved,
    dir: Direction,
    depth: u32,
) -> Res {
    if depth > 8 {
        return Err(format!("{name}: nested types are too deep"));
    }
    if !r.kinds.contains("object") {
        return Err(format!("schema {name} is not an object"));
    }
    for f in fields {
        let prop = r
            .props
            .get(f.name)
            .ok_or_else(|| format!("{name}.{} is not in the spec", f.name))?;
        let p = resolve(spec, prop, 0).map_err(|e| format!("{name}.{}: {e}", f.name))?;
        kind_ok(f.kind, &p, dir).map_err(|e| format!("{name}.{}: {e}", f.name))?;
        if dir == Direction::Response && f.required {
            if !r.required.contains(f.name) {
                return Err(format!(
                    "{name}.{} is required in the client but optional in the spec",
                    f.name
                ));
            }
            if p.nullable {
                return Err(format!(
                    "{name}.{} is non-optional in the client but nullable in the spec",
                    f.name
                ));
            }
        }
        if dir == Direction::Request && f.items.is_some() && p.item_bounds {
            return Err(format!(
                "{name}.{}: the spec bounds the number of items, which a request array cannot be proven to keep",
                f.name
            ));
        }
        // Nested: the item schema of an array, or the object schema itself.
        let (nested, nested_raw) = if let Some(item_kind) = f.items {
            let it = p
                .items
                .as_ref()
                .ok_or_else(|| format!("{name}.{}: the spec array has no `items`", f.name))?;
            let ir = resolve(spec, it, 0).map_err(|e| format!("{name}.{} items: {e}", f.name))?;
            let label = format!("{name}.{} items", f.name);
            // `Vec<Vec<T>>`: the inner item kind is not representable, so it cannot be checked: fail closed.
            if matches!(item_kind, Kind::Array | Kind::Nullable(Kind::Array)) {
                return Err(format!("{label}: nested arrays are not supported"));
            }
            match item_kind {
                Kind::PairOfUnsigned => {
                    pair_ok(spec, &ir, dir).map_err(|e| format!("{label}: {e}"))?;
                }
                // `Vec<Option<T>>`: a null item decodes, so the spec may or may not allow it.
                Kind::Nullable(inner) => {
                    kind_ok(*inner, &ir, dir).map_err(|e| format!("{label}: {e}"))?;
                    // A request may send `null` for an `Option` item: the spec items must admit it.
                    if dir == Direction::Request && !is_nullable(&ir, dir) {
                        return Err(format!(
                            "{label}: the client may send null items the spec does not admit"
                        ));
                    }
                }
                // `Vec<T>`: a null item cannot decode.
                plain => {
                    kind_ok(plain, &ir, dir).map_err(|e| format!("{label}: {e}"))?;
                    if dir == Direction::Response && is_nullable(&ir, dir) {
                        return Err(format!(
                            "{label} may be null but the client items are not optional"
                        ));
                    }
                }
            }
            (ir, it.clone())
        } else {
            (p.clone(), prop.clone())
        };
        // A `$ref` (direct, or the one non-null branch of a nullable oneOf/anyOf) must name the nested type.
        if let (Some(inner), Some(r)) = (f.reference, effective_ref(&nested_raw)) {
            let got = schema_ref_name(r)?;
            if got != inner {
                return Err(format!(
                    "{name}.{}: the spec names {got:?}, the client {inner:?}",
                    f.name
                ));
            }
        }
        if let Some(inner) = f.reference {
            let t = types
                .iter()
                .find(|t| t.schema == inner)
                .ok_or_else(|| format!("{name}.{}: no client type has SCHEMA {inner:?}", f.name))?;
            check_fields(spec, types, inner, t.fields, &nested, dir, depth + 1)?;
        }
    }
    if dir == Direction::Request {
        for req in &r.required {
            match fields.iter().find(|f| f.name == req) {
                None => {
                    return Err(format!(
                        "{name}: the spec requires {req:?}, which the client type lacks"
                    ));
                }
                // An `Option` field may be left out, which the spec refuses for a required property.
                Some(f) if !f.required => {
                    return Err(format!(
                        "{name}.{req}: the spec requires it, but the client field is optional"
                    ));
                }
                Some(_) => {}
            }
        }
    }
    Ok(())
}

/// The `$ref` of a schema, looking through the nullable shape: a direct `$ref`, or the single non-null branch of a
/// `oneOf`/`anyOf` that is a `$ref`.
fn effective_ref(raw: &Value) -> Option<&str> {
    if let Some(r) = raw.get("$ref").and_then(Value::as_str) {
        return Some(r);
    }
    // `allOf: [$ref]` (the 3.0 way to attach a description): the one `$ref` among the branches.
    if let Some(branches) = raw.get("allOf").and_then(Value::as_array) {
        let mut refs = branches
            .iter()
            .filter_map(|b| b.get("$ref").and_then(Value::as_str));
        if let (Some(only), None) = (refs.next(), refs.next()) {
            return Some(only);
        }
    }
    for key in ["oneOf", "anyOf"] {
        if let Some(branches) = raw.get(key).and_then(Value::as_array) {
            let mut non_null = branches.iter().filter(|b| !is_null_branch(b));
            if let (Some(only), None) = (non_null.next(), non_null.next()) {
                return only.get("$ref").and_then(Value::as_str);
            }
        }
    }
    None
}

fn exact_ref(schema: Option<&Value>, name: &str, what: &str) -> Res {
    let got = schema
        .and_then(|s| s.get("$ref"))
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{what}: the spec schema is not a $ref"))?;
    let got = schema_ref_name(got)?;
    if got == name {
        Ok(())
    } else {
        Err(format!(
            "{what}: the spec names {got:?}, the client {name:?}"
        ))
    }
}

fn template_names(path: &str) -> Vec<String> {
    path.split('{')
        .skip(1)
        .filter_map(|s| s.split_once('}'))
        .map(|(n, _)| n.to_owned())
        .collect()
}

fn declared_params(item: &Value, operation: &Value) -> Res<Vec<(String, String, Value)>> {
    let mut out: Vec<(String, String, Value)> = Vec::new();
    for list in [item.get("parameters"), operation.get("parameters")]
        .into_iter()
        .flatten()
    {
        for p in list.as_array().ok_or("`parameters` is not an array")? {
            if p.get("$ref").is_some() {
                return Err("a parameter $ref is not supported".into());
            }
            let name = p
                .get("name")
                .and_then(Value::as_str)
                .ok_or("a parameter has no name")?;
            let loc = p
                .get("in")
                .and_then(Value::as_str)
                .ok_or("a parameter has no `in`")?;
            out.retain(|(n, l, _)| !(n == name && l == loc));
            out.push((name.to_owned(), loc.to_owned(), p.clone()));
        }
    }
    Ok(out)
}

/// Checks a query parameter kind against the resolved spec schema: the client may only send what the spec accepts.
fn query_kind_ok(kind: QueryKind, r: &Resolved) -> Res {
    let has = |t: &str| r.kinds.contains(t);
    match kind {
        QueryKind::String if r.enums.is_some() => Err("a free string over a spec enum".into()),
        QueryKind::String => has("string")
            .then_some(())
            .ok_or_else(|| "not a string in the spec".into()),
        QueryKind::Boolean => has("boolean")
            .then_some(())
            .ok_or_else(|| "not a boolean in the spec".into()),
        QueryKind::Unsigned => has("integer")
            .then_some(())
            .ok_or_else(|| "not an integer in the spec".into()),
        // A signed integer may be negative: the spec must not forbid that with a non-negative minimum.
        QueryKind::Integer if r.minimum.is_some_and(|m| m >= 0.0) => {
            Err("a signed integer over a spec minimum of 0 or more".into())
        }
        QueryKind::Integer => has("integer")
            .then_some(())
            .ok_or_else(|| "not an integer in the spec".into()),
        QueryKind::Enum(values) => {
            let Some(spec) = &r.enums else {
                return Err("an enum over a spec property with no enum".into());
            };
            match values.iter().find(|v| !spec.contains(**v)) {
                Some(extra) => Err(format!(
                    "the client may send {extra:?}, which the spec does not list"
                )),
                None => Ok(()),
            }
        }
    }
}

fn check_op(spec: &Value, types: &[TypeInfo], op: &Op) -> Res {
    let method = match op.kind {
        OpKind::Http(m) => m,
        OpKind::Ws => Method::Get,
    };
    let item = spec
        .pointer("/paths")
        .and_then(|p| p.get(api_spec::path(op)))
        .ok_or_else(|| format!("{}: path {} is not in the spec", op.id, api_spec::path(op)))?;
    let operation = item.get(method.as_str().to_lowercase()).ok_or_else(|| {
        format!(
            "{}: {} {} is not in the spec",
            op.id,
            method.as_str(),
            api_spec::path(op)
        )
    })?;
    if matches!(op.kind, OpKind::Ws) {
        if !api_spec::path(op).starts_with("/api/v1/") {
            return Err(format!("{}: a Ws path must start with /api/v1/", op.id));
        }
        return Err(format!(
            "{}: Ws operations need a declared message schema file (check 7), not supported yet",
            op.id
        ));
    }

    let params = declared_params(item, operation)?;
    let template = template_names(api_spec::path(op));
    let ours: Vec<String> = op.path_params.iter().map(|s| (*s).to_owned()).collect();
    if template != ours {
        return Err(format!(
            "{}: path_params {ours:?} differ from the template names {template:?}",
            op.id
        ));
    }
    let spec_path: Vec<&str> = params
        .iter()
        .filter(|(_, l, _)| l == "path")
        .map(|(n, _, _)| n.as_str())
        .collect();
    for n in &ours {
        if !spec_path.contains(&n.as_str()) {
            return Err(format!(
                "{}: path parameter {n} is not declared `in: path`",
                op.id
            ));
        }
    }
    for q in op.query {
        let (_, _, p) = params
            .iter()
            .find(|(n, l, _)| n == q.name && l == "query")
            .ok_or_else(|| {
                format!(
                    "{}: query parameter {} is not declared `in: query`",
                    op.id, q.name
                )
            })?;
        let schema = p
            .get("schema")
            .ok_or_else(|| format!("{}: query {} has no schema", op.id, q.name))?;
        let r = resolve(spec, schema, 0)?;
        query_kind_ok(q.kind, &r).map_err(|e| {
            format!(
                "{}: query {} ({:?}) does not fit the spec {:?}: {e}",
                op.id, q.name, q.kind, r.kinds
            )
        })?;
        if p.get("required").and_then(Value::as_bool).unwrap_or(false) && !q.required {
            return Err(format!(
                "{}: query {} is required by the spec but optional in the client",
                op.id, q.name
            ));
        }
    }
    for (n, _, p) in params.iter().filter(|(_, l, _)| l == "query") {
        if p.get("required").and_then(Value::as_bool).unwrap_or(false)
            && !op.query.iter().any(|q| q.name == n)
        {
            return Err(format!(
                "{}: the spec requires query parameter {n}, which the op lacks",
                op.id
            ));
        }
    }

    match (op.request, operation.get("requestBody")) {
        (Some(name), Some(body)) => {
            let schema = body.pointer("/content/application~1json/schema");
            exact_ref(schema, name, &format!("{} request", op.id))?;
            let t = types
                .iter()
                .find(|t| t.schema == name)
                .ok_or_else(|| format!("{}: no client type has SCHEMA {name:?}", op.id))?;
            check_type(spec, types, name, t.fields, Direction::Request)?;
        }
        (Some(_), None) => return Err(format!("{}: the spec has no request body", op.id)),
        (None, Some(body))
            if body
                .get("required")
                .and_then(Value::as_bool)
                .unwrap_or(false) =>
        {
            return Err(format!(
                "{}: the spec requires a request body the client does not send",
                op.id
            ));
        }
        (None, _) => {}
    }

    let responses = operation
        .get("responses")
        .and_then(Value::as_object)
        .ok_or("no responses")?;
    // A WebSocket upgrade (`GET .../live/ws`, #305) has no `2xx`: its success is `101 Switching Protocols`.
    let success: Vec<&String> = responses
        .keys()
        .filter(|k| k.starts_with('2') || k.as_str() == "101")
        .collect();
    let code = if success.iter().any(|k| k.as_str() == "200") {
        "200"
    } else if let [only] = success.as_slice() {
        only.as_str()
    } else {
        return Err(format!("{}: no single success response in the spec", op.id));
    };
    if let Some(response_name) = op.response {
        // Every other documented 2xx must carry the same JSON body: a bodiless 204 beside the 200 would be answered
        // with a decode error.
        for other in success.iter().filter(|k| k.as_str() != code) {
            let body = responses[other.as_str()].pointer("/content/application~1json/schema");
            exact_ref(body, response_name, &format!("{} response {other}", op.id))?;
        }
    }
    let json = responses[code].pointer("/content/application~1json/schema");
    match op.response {
        Some(name) => {
            exact_ref(json, name, &format!("{} response", op.id))?;
            let t = types
                .iter()
                .find(|t| t.schema == name)
                .ok_or_else(|| format!("{}: no client type has SCHEMA {name:?}", op.id))?;
            check_type(spec, types, name, t.fields, Direction::Response)?;
        }
        None if json.is_some() => {
            return Err(format!(
                "{}: the spec returns JSON the client ignores",
                op.id
            ));
        }
        None => {}
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------
// The real contract
// ---------------------------------------------------------------------------------------------------------------

#[test]
fn every_operation_exists_in_openapi() {
    let spec = load_spec();
    let mut failures = Vec::new();
    for op in OPS {
        if let Err(e) = check_op(&spec, TYPES, op) {
            failures.push(e);
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn every_declared_type_matches_openapi_as_a_response() {
    let spec = load_spec();
    for t in TYPES {
        // A union of one-key objects is only ever sent; an operation that answers with one fails in `check_op`.
        let is_union = one_key_union(&spec["components"]["schemas"][t.schema]).is_some();
        let dir = if is_union {
            Direction::Request
        } else {
            Direction::Response
        };
        check_type(&spec, TYPES, t.schema, t.fields, dir).unwrap_or_else(|e| panic!("{e}"));
    }
}

#[test]
fn every_declared_enum_accepts_every_spec_value() {
    let spec = load_spec();
    for e in ENUMS {
        let schema = spec
            .pointer(&format!("/components/schemas/{}", e.schema))
            .expect("enum schema exists");
        let r = resolve(&spec, schema, 0).expect("resolves");
        let spec_values = r.enums.expect("is an enum");
        let ours: BTreeSet<String> = e.values.iter().map(|s| (*s).to_owned()).collect();
        assert_eq!(spec_values, ours, "{}", e.schema);
    }
}

#[test]
fn the_operation_table_is_not_trivially_small_or_duplicated() {
    assert!(OPS.len() >= 4);
    let ids: BTreeSet<&str> = OPS.iter().map(|o| o.id).collect();
    assert_eq!(ids.len(), OPS.len());
    let methods: BTreeSet<(&str, &str)> = OPS
        .iter()
        .map(|o| {
            (
                api_spec::path(o),
                if let OpKind::Http(m) = o.kind {
                    m.as_str()
                } else {
                    "WS"
                },
            )
        })
        .collect();
    assert_eq!(methods.len(), OPS.len());
}

// ---------------------------------------------------------------------------------------------------------------
// Fabricated inputs: each check must fail (TEST-8)
// ---------------------------------------------------------------------------------------------------------------

const THING_FIELDS: &[Field] = &[
    Field::new("id", Kind::String, true),
    Field::new("size", Kind::Integer, true),
    Field::new("note", Kind::String, false),
    Field::new("mode", Kind::Enum(&["a", "b"]), true),
];
const NEW_THING_FIELDS: &[Field] = &[
    Field::new("name", Kind::String, true),
    Field::new("mode", Kind::Enum(&["a"]), false),
];
const FAB_TYPES: &[TypeInfo] = &[
    TypeInfo {
        schema: "Thing",
        fields: THING_FIELDS,
    },
    TypeInfo {
        schema: "NewThing",
        fields: NEW_THING_FIELDS,
    },
];

fn fab_spec() -> Value {
    json!({
        "paths": {
            "/api/v1/things/{id}": {
                "get": {
                    "parameters": [
                        {"name": "id", "in": "path", "required": true, "schema": {"type": "string"}},
                        {"name": "q", "in": "query", "required": true, "schema": {"type": "string"}},
                        {"name": "n", "in": "query", "required": false, "schema": {"type": "integer"}}
                    ],
                    "responses": {"200": {"content": {"application/json": {"schema": {"$ref": "#/components/schemas/Thing"}}}}}
                },
                "post": {
                    "parameters": [{"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}],
                    "requestBody": {"content": {"application/json": {"schema": {"$ref": "#/components/schemas/NewThing"}}}},
                    "responses": {"204": {"description": "ok"}}
                }
            }
        },
        "components": {"schemas": {
            "Thing": {
                "type": "object",
                "required": ["id", "size", "mode"],
                "properties": {
                    "id": {"type": "string"},
                    "size": {"type": "integer", "format": "int64"},
                    "note": {"type": ["string", "null"]},
                    "mode": {"$ref": "#/components/schemas/Mode"}
                }
            },
            "Mode": {"type": "string", "enum": ["a", "b"]},
            "NewThing": {
                "type": "object",
                "required": ["name"],
                "properties": {"name": {"type": "string"}, "mode": {"type": "string", "enum": ["a", "b"]}}
            }
        }}
    })
}

const GOOD_GET: Op = Op {
    id: "get_thing",
    kind: OpKind::Http(Method::Get),
    path: api_spec::op_path("/api/v1/things/{id}"),
    path_params: &["id"],
    query: &[
        QueryParam {
            name: "q",
            kind: QueryKind::String,
            required: true,
        },
        QueryParam {
            name: "n",
            kind: QueryKind::Integer,
            required: false,
        },
    ],
    request: None,
    response: Some("Thing"),
};
const GOOD_POST: Op = Op {
    id: "post_thing",
    kind: OpKind::Http(Method::Post),
    path: api_spec::op_path("/api/v1/things/{id}"),
    path_params: &["id"],
    query: &[],
    request: Some("NewThing"),
    response: None,
};

fn expect_fail(spec: &Value, types: &[TypeInfo], op: &Op, needle: &str) {
    match check_op(spec, types, op) {
        Ok(()) => panic!("expected a failure mentioning {needle:?}"),
        Err(e) => assert!(e.contains(needle), "{e:?} does not mention {needle:?}"),
    }
}

fn with_types(replace: &str, fields: &'static [Field]) -> Vec<TypeInfo> {
    FAB_TYPES
        .iter()
        .map(|t| {
            if t.schema == replace {
                TypeInfo {
                    schema: t.schema,
                    fields,
                }
            } else {
                *t
            }
        })
        .collect()
}

#[test]
fn the_fabricated_baseline_passes() {
    let spec = fab_spec();
    check_op(&spec, FAB_TYPES, &GOOD_GET).expect("get passes");
    check_op(&spec, FAB_TYPES, &GOOD_POST).expect("post passes");
}

#[test]
fn a_made_up_path_fails() {
    let op = Op {
        path: api_spec::op_path("/api/v1/nope/{id}"),
        ..GOOD_GET
    };
    expect_fail(&fab_spec(), FAB_TYPES, &op, "is not in the spec");
}

#[test]
fn a_made_up_method_fails() {
    let op = Op {
        kind: OpKind::Http(Method::Delete),
        ..GOOD_GET
    };
    expect_fail(&fab_spec(), FAB_TYPES, &op, "DELETE");
}

#[test]
fn a_made_up_path_parameter_name_fails() {
    let op = Op {
        path_params: &["thing"],
        ..GOOD_GET
    };
    expect_fail(&fab_spec(), FAB_TYPES, &op, "differ from the template");
    // The template name matches but the spec never declares it `in: path`.
    let mut spec = fab_spec();
    spec["paths"]["/api/v1/things/{id}"]["get"]["parameters"][0]["in"] = json!("query");
    expect_fail(&spec, FAB_TYPES, &GOOD_GET, "not declared `in: path`");
}

#[test]
fn a_made_up_query_parameter_fails() {
    const Q: &[QueryParam] = &[
        QueryParam {
            name: "q",
            kind: QueryKind::String,
            required: true,
        },
        QueryParam {
            name: "zzz",
            kind: QueryKind::String,
            required: false,
        },
    ];
    expect_fail(
        &fab_spec(),
        FAB_TYPES,
        &Op {
            query: Q,
            ..GOOD_GET
        },
        "zzz",
    );
}

#[test]
fn a_query_of_the_wrong_kind_or_weaker_requirement_fails() {
    const WRONG: &[QueryParam] = &[
        QueryParam {
            name: "q",
            kind: QueryKind::Boolean,
            required: true,
        },
        QueryParam {
            name: "n",
            kind: QueryKind::Integer,
            required: false,
        },
    ];
    expect_fail(
        &fab_spec(),
        FAB_TYPES,
        &Op {
            query: WRONG,
            ..GOOD_GET
        },
        "query q",
    );
    const WEAK: &[QueryParam] = &[
        QueryParam {
            name: "q",
            kind: QueryKind::String,
            required: false,
        },
        QueryParam {
            name: "n",
            kind: QueryKind::Integer,
            required: false,
        },
    ];
    expect_fail(
        &fab_spec(),
        FAB_TYPES,
        &Op {
            query: WEAK,
            ..GOOD_GET
        },
        "required by the spec",
    );
}

#[test]
fn a_spec_required_query_the_op_lacks_fails() {
    const ONLY_N: &[QueryParam] = &[QueryParam {
        name: "n",
        kind: QueryKind::Integer,
        required: false,
    }];
    expect_fail(
        &fab_spec(),
        FAB_TYPES,
        &Op {
            query: ONLY_N,
            ..GOOD_GET
        },
        "requires query parameter q",
    );
}

#[test]
fn a_made_up_response_field_fails() {
    const F: &[Field] = &[Field::new("ghost", Kind::String, false)];
    expect_fail(
        &fab_spec(),
        &with_types("Thing", F),
        &GOOD_GET,
        "Thing.ghost",
    );
}

#[test]
fn a_made_up_request_field_fails() {
    const F: &[Field] = &[
        Field::new("name", Kind::String, true),
        Field::new("ghost", Kind::String, false),
    ];
    expect_fail(
        &fab_spec(),
        &with_types("NewThing", F),
        &GOOD_POST,
        "NewThing.ghost",
    );
}

#[test]
fn a_request_type_that_lacks_a_spec_required_property_fails() {
    const F: &[Field] = &[Field::new("mode", Kind::Enum(&["a"]), false)];
    expect_fail(
        &fab_spec(),
        &with_types("NewThing", F),
        &GOOD_POST,
        "the spec requires \"name\"",
    );
}

#[test]
fn a_field_of_the_wrong_kind_fails() {
    const F: &[Field] = &[Field::new("size", Kind::String, true)];
    expect_fail(
        &fab_spec(),
        &with_types("Thing", F),
        &GOOD_GET,
        "Thing.size",
    );
}

#[test]
fn a_non_nullable_field_over_a_nullable_spec_property_fails() {
    const F: &[Field] = &[Field::new("note", Kind::String, true)];
    // `note` is both optional and nullable in the spec; make it required there so only nullability is wrong.
    let mut spec = fab_spec();
    spec["components"]["schemas"]["Thing"]["required"] = json!(["id", "size", "mode", "note"]);
    expect_fail(
        &spec,
        &with_types("Thing", F),
        &GOOD_GET,
        "nullable in the spec",
    );
}

#[test]
fn a_non_optional_field_over_an_optional_spec_property_fails() {
    const F: &[Field] = &[Field::new("note", Kind::String, true)];
    expect_fail(
        &fab_spec(),
        &with_types("Thing", F),
        &GOOD_GET,
        "optional in the spec",
    );
}

#[test]
fn oneof_nullability_is_understood() {
    let mut spec = fab_spec();
    spec["components"]["schemas"]["Thing"]["properties"]["note"] =
        json!({"oneOf": [{"$ref": "#/components/schemas/Mode"}, {"type": "null"}]});
    spec["components"]["schemas"]["Thing"]["required"] = json!(["id", "size", "mode", "note"]);
    const F: &[Field] = &[Field::new("note", Kind::Enum(&["a", "b"]), true)];
    expect_fail(
        &spec,
        &with_types("Thing", F),
        &GOOD_GET,
        "nullable in the spec",
    );
    const OPT: &[Field] = &[Field::new("note", Kind::Enum(&["a", "b"]), false)];
    check_op(&spec, &with_types("Thing", OPT), &GOOD_GET)
        .expect("an Option over a nullable oneOf passes");
}

#[test]
fn allof_merges_properties_and_required() {
    let mut spec = fab_spec();
    spec["components"]["schemas"]["Thing"] = json!({"allOf": [
        {"type": "object", "required": ["id"], "properties": {"id": {"type": "string"}, "size": {"type": "integer", "format": "int64"}}},
        {"type": "object", "required": ["size", "mode"], "properties": {"note": {"type": ["string", "null"]}, "mode": {"$ref": "#/components/schemas/Mode"}}}
    ]});
    check_op(&spec, FAB_TYPES, &GOOD_GET).expect("allOf merged");
}

#[test]
fn a_response_type_name_that_differs_from_the_ref_fails() {
    let op = Op {
        response: Some("NewThing"),
        ..GOOD_GET
    };
    expect_fail(&fab_spec(), FAB_TYPES, &op, "the spec names \"Thing\"");
    let op = Op {
        request: Some("Thing"),
        ..GOOD_POST
    };
    expect_fail(&fab_spec(), FAB_TYPES, &op, "the spec names \"NewThing\"");
}

#[test]
fn a_type_with_no_matching_schema_name_fails() {
    let types = [TypeInfo {
        schema: "Other",
        fields: THING_FIELDS,
    }];
    expect_fail(&fab_spec(), &types, &GOOD_GET, "no client type has SCHEMA");
}

#[test]
fn enum_directions_are_checked() {
    // Response: the spec lists "b" which the client does not accept.
    const NARROW: &[Field] = &[Field::new("mode", Kind::Enum(&["a"]), true)];
    expect_fail(
        &fab_spec(),
        &with_types("Thing", NARROW),
        &GOOD_GET,
        "does not accept the spec value",
    );
    // Request: the client may send "z", which the spec does not list.
    const WIDE: &[Field] = &[
        Field::new("name", Kind::String, true),
        Field::new("mode", Kind::Enum(&["a", "z"]), false),
    ];
    expect_fail(
        &fab_spec(),
        &with_types("NewThing", WIDE),
        &GOOD_POST,
        "which the spec does not list",
    );
    // A response enum may be a subset in the spec's favour only if it covers all: a superset passes.
    const SUPER: &[Field] = &[Field::new("mode", Kind::Enum(&["a", "b", "c"]), true)];
    check_op(&fab_spec(), &with_types("Thing", SUPER), &GOOD_GET)
        .expect("a superset accepts every spec value");
}

#[test]
fn an_unresolvable_ref_fails_closed() {
    let mut spec = fab_spec();
    spec["components"]["schemas"]["Thing"]["properties"]["mode"] =
        json!({"$ref": "#/components/schemas/Missing"});
    expect_fail(&spec, FAB_TYPES, &GOOD_GET, "unresolvable");
    spec["components"]["schemas"]["Thing"]["properties"]["mode"] =
        json!({"$ref": "http://elsewhere/x"});
    expect_fail(&spec, FAB_TYPES, &GOOD_GET, "unresolvable");
}

#[test]
fn an_unsupported_keyword_fails_closed() {
    let mut spec = fab_spec();
    spec["components"]["schemas"]["Thing"]["properties"]["size"] =
        json!({"type": "integer", "not": {"minimum": 3}});
    expect_fail(&spec, FAB_TYPES, &GOOD_GET, "unsupported schema keyword");
}

#[test]
fn item_count_bounds_are_read_for_a_response_and_refused_for_a_request() {
    let mut spec = fab_spec();
    spec["components"]["schemas"]["Thing"]["properties"]["tags"] =
        json!({"type": "array", "items": {"type": "string"}, "minItems": 1, "maxItems": 3});
    const TAGS: &[Field] = &[Field {
        name: "tags",
        kind: Kind::Array,
        required: false,
        reference: None,
        items: Some(Kind::String),
    }];
    // A response array of any length decodes into a `Vec`, so the bounds do not matter.
    check_type(&spec, &[], "Thing", TAGS, Direction::Response).expect("a bounded array decodes");
    // A request array could break them: not provable here, so it fails closed.
    assert!(check_type(&spec, &[], "Thing", TAGS, Direction::Request).is_err());
    // A bound that is not a count is not a schema this test understands.
    spec["components"]["schemas"]["Thing"]["properties"]["tags"]["maxItems"] = json!("3");
    assert!(check_type(&spec, &[], "Thing", TAGS, Direction::Response).is_err());
}

#[test]
fn null_among_the_enum_values_makes_the_property_nullable() {
    let mut spec = fab_spec();
    spec["components"]["schemas"]["Thing"]["properties"]["why"] =
        json!({"type": ["string", "null"], "enum": [null, "a", "b"]});
    spec["components"]["schemas"]["Thing"]["required"] = json!(["id", "size", "mode", "why"]);
    let optional = [Field::new("why", Kind::String, false)];
    check_type(&spec, &[], "Thing", &optional, Direction::Response)
        .expect("an optional field decodes null");
    // A client field that cannot be absent would fail on a null: refused.
    let required = [Field::new("why", Kind::String, true)];
    assert!(check_type(&spec, &[], "Thing", &required, Direction::Response).is_err());
    // The other values are still read.
    let narrow = [Field::new("why", Kind::Enum(&["a"]), false)];
    assert!(check_type(&spec, &[], "Thing", &narrow, Direction::Response).is_err());
}

#[test]
fn a_ref_cycle_fails_closed() {
    let mut spec = fab_spec();
    spec["components"]["schemas"]["Mode"] = json!({"$ref": "#/components/schemas/Mode"});
    expect_fail(&spec, FAB_TYPES, &GOOD_GET, "too deep");
}

#[test]
fn a_ws_operation_cannot_be_added_yet() {
    let mut spec = fab_spec();
    spec["paths"]["/api/v1/things/{id}"]["get"]["responses"] = json!({"200": {"description": "x"}});
    let op = Op {
        kind: OpKind::Ws,
        ..GOOD_GET
    };
    expect_fail(&spec, FAB_TYPES, &op, "message schema");
    let op = Op {
        kind: OpKind::Ws,
        path: api_spec::op_path("/other"),
        ..GOOD_GET
    };
    expect_fail(&spec, FAB_TYPES, &op, "not in the spec");
}

#[test]
fn a_success_response_that_is_not_the_documented_ref_fails() {
    let mut spec = fab_spec();
    spec["paths"]["/api/v1/things/{id}"]["get"]["responses"]["200"]["content"]["application/json"]
        ["schema"] = json!({"type": "object"});
    expect_fail(&spec, FAB_TYPES, &GOOD_GET, "not a $ref");
    let op = Op {
        response: None,
        ..GOOD_GET
    };
    expect_fail(&fab_spec(), FAB_TYPES, &op, "ignores");
}

#[test]
fn a_fabricated_path_fails_against_the_real_spec() {
    let spec = load_spec();
    let fake = Op {
        id: "fabricated",
        path: api_spec::op_path("/api/v1/fabricated"),
        ..wardenlens_ui::api::ops::HEALTH
    };
    expect_fail(&spec, TYPES, &fake, "is not in the spec");
    let wrong_method = Op {
        id: "fabricated",
        kind: OpKind::Http(Method::Delete),
        ..wardenlens_ui::api::ops::HEALTH
    };
    expect_fail(&spec, TYPES, &wrong_method, "DELETE");
}

// ---------------------------------------------------------------------------------------------------------------
// Round 2 (#283): one fabricated test per branch of the checker that no earlier test reached, and nested types.
// ---------------------------------------------------------------------------------------------------------------

fn one_prop_spec(spec_type: &str) -> Value {
    json!({"components": {"schemas": {"T": {
        "type": "object", "required": ["x"], "properties": {"x": {"type": spec_type, "format": "int64"}}
    }}}})
}

#[test]
fn every_kind_is_checked_against_the_spec_type() {
    // (client kind, spec type, fits)
    let table = [
        (Kind::String, "string", true),
        (Kind::String, "integer", false),
        (Kind::Integer, "integer", true),
        (Kind::Integer, "string", false),
        (Kind::Integer, "number", false),
        (Kind::Number, "number", true),
        (Kind::Number, "integer", true),
        (Kind::Number, "string", false),
        (Kind::Boolean, "boolean", true),
        (Kind::Boolean, "string", false),
        (Kind::Array, "array", true),
        (Kind::Array, "object", false),
        (Kind::Array, "integer", false),
        (Kind::Object, "object", true),
        (Kind::Object, "array", false),
        (Kind::Object, "string", false),
    ];
    for (kind, spec_type, fits) in table {
        let fields = [Field::new("x", kind, true)];
        let r = check_type(
            &one_prop_spec(spec_type),
            &[],
            "T",
            &fields,
            Direction::Response,
        );
        assert_eq!(r.is_ok(), fits, "{kind:?} over {spec_type}: {r:?}");
    }
}

#[test]
fn a_oneof_with_two_object_branches_is_refused_and_one_branch_keeps_its_required() {
    // RULED CHANGE (r4): oneOf/anyOf branches are no longer merged (so `required` is no longer intersected); more than
    // one non-null branch fails closed, and a single non-null branch is resolved on its own.
    let branch = |required: Value| {
        json!({"type": "object", "required": required, "properties": {
            "id": {"type": "string"}, "size": {"type": "integer", "format": "int64"},
            "note": {"type": ["string", "null"]}, "mode": {"$ref": "#/components/schemas/Mode"}}})
    };
    let mut spec = fab_spec();
    for key in ["oneOf", "anyOf"] {
        spec["components"]["schemas"]["Thing"] =
            json!({key: [branch(json!(["id", "size", "mode"])), branch(json!(["size", "mode"]))]});
        expect_fail(&spec, FAB_TYPES, &GOOD_GET, "non-null branches");
        spec["components"]["schemas"]["Thing"] = json!({key: [branch(json!(["id", "size", "mode"])), branch(json!(["id", "size", "mode"]))]});
        expect_fail(&spec, FAB_TYPES, &GOOD_GET, "non-null branches");
    }
    // One branch alone (a body may not be null, see the top-level body check): its own `required` decides.
    spec["components"]["schemas"]["Thing"] =
        json!({"oneOf": [branch(json!(["id", "size", "mode"]))] });
    check_op(&spec, FAB_TYPES, &GOOD_GET).expect("one branch with id required");
    spec["components"]["schemas"]["Thing"] = json!({"oneOf": [branch(json!(["size", "mode"]))] });
    expect_fail(
        &spec,
        FAB_TYPES,
        &GOOD_GET,
        "Thing.id is required in the client but optional",
    );
}

#[test]
fn a_required_request_body_the_client_does_not_send_fails() {
    let mut spec = fab_spec();
    let op = Op {
        request: None,
        ..GOOD_POST
    };
    check_op(&spec, FAB_TYPES, &op).expect("an optional body may be omitted");
    spec["paths"]["/api/v1/things/{id}"]["post"]["requestBody"]["required"] = json!(true);
    expect_fail(&spec, FAB_TYPES, &op, "requires a request body");
    // A request type for a spec without a body is also refused.
    let mut spec = fab_spec();
    spec["paths"]["/api/v1/things/{id}"]["post"]["requestBody"] = Value::Null;
    spec["paths"]["/api/v1/things/{id}"]["post"]
        .as_object_mut()
        .expect("object")
        .remove("requestBody");
    expect_fail(&spec, FAB_TYPES, &GOOD_POST, "the spec has no request body");
}

#[test]
fn a_string_request_field_over_an_enum_property_fails_but_not_a_response_field() {
    const AS_STRING: &[Field] = &[
        Field::new("name", Kind::String, true),
        Field::new("mode", Kind::String, false),
    ];
    expect_fail(
        &fab_spec(),
        &with_types("NewThing", AS_STRING),
        &GOOD_POST,
        "NewThing.mode",
    );
    const RESP: &[Field] = &[Field::new("mode", Kind::String, true)];
    check_op(&fab_spec(), &with_types("Thing", RESP), &GOOD_GET)
        .expect("a string accepts every enum value");
}

#[test]
fn the_success_response_must_be_one_documented_2xx_or_a_200() {
    let ok_body = json!({"content": {"application/json": {"schema": {"$ref": "#/components/schemas/Thing"}}}});
    let mut spec = fab_spec();
    spec["paths"]["/api/v1/things/{id}"]["get"]["responses"] = json!({"201": ok_body.clone()});
    check_op(&spec, FAB_TYPES, &GOOD_GET).expect("one documented 2xx");
    spec["paths"]["/api/v1/things/{id}"]["get"]["responses"] =
        json!({"201": ok_body.clone(), "202": ok_body.clone()});
    expect_fail(&spec, FAB_TYPES, &GOOD_GET, "no single success response");
    spec["paths"]["/api/v1/things/{id}"]["get"]["responses"] =
        json!({"201": ok_body.clone(), "200": ok_body});
    check_op(&spec, FAB_TYPES, &GOOD_GET).expect("a 200 wins");
    spec["paths"]["/api/v1/things/{id}"]["get"]["responses"] = json!({"404": {"description": "x"}});
    expect_fail(&spec, FAB_TYPES, &GOOD_GET, "no single success response");
}

const SUB_FIELDS: &[Field] = &[Field::new("n", Kind::Integer, true)];
const PARENT_FIELDS: &[Field] = &[
    Field {
        name: "sub",
        kind: Kind::Object,
        required: true,
        reference: Some("Sub"),
        items: None,
    },
    Field {
        name: "subs",
        kind: Kind::Array,
        required: true,
        reference: Some("Sub"),
        items: Some(Kind::Object),
    },
    Field {
        name: "tags",
        kind: Kind::Array,
        required: false,
        reference: None,
        items: Some(Kind::String),
    },
];
const NESTED_TYPES: &[TypeInfo] = &[
    TypeInfo {
        schema: "Parent",
        fields: PARENT_FIELDS,
    },
    TypeInfo {
        schema: "Sub",
        fields: SUB_FIELDS,
    },
];

fn nested_spec() -> Value {
    json!({"components": {"schemas": {
        "Parent": {"type": "object", "required": ["sub", "subs"], "properties": {
            "sub": {"$ref": "#/components/schemas/Sub"},
            "subs": {"type": "array", "items": {"$ref": "#/components/schemas/Sub"}},
            "tags": {"type": "array", "items": {"type": "string"}}}},
        "Sub": {"type": "object", "required": ["n"], "properties": {"n": {"type": "integer", "format": "int64"}}}
    }}})
}

fn nested(spec: &Value, types: &[TypeInfo]) -> Res {
    check_type(spec, types, "Parent", PARENT_FIELDS, Direction::Response)
}

#[test]
fn nested_types_and_array_items_are_checked_recursively() {
    nested(&nested_spec(), NESTED_TYPES).expect("baseline");
    // The nested object drifts: reached through the object field and through the array items.
    let mut spec = nested_spec();
    spec["components"]["schemas"]["Sub"]["properties"]["n"] = json!({"type": "string"});
    assert!(
        nested(&spec, NESTED_TYPES)
            .expect_err("drift")
            .contains("Sub.n")
    );
    // Only the items drift.
    let mut spec = nested_spec();
    spec["components"]["schemas"]["Parent"]["properties"]["subs"]["items"] =
        json!({"type": "string"});
    assert!(
        nested(&spec, NESTED_TYPES)
            .expect_err("items")
            .contains("items")
    );
    // Scalar items of the wrong kind.
    let mut spec = nested_spec();
    spec["components"]["schemas"]["Parent"]["properties"]["tags"]["items"] =
        json!({"type": "integer"});
    assert!(
        nested(&spec, NESTED_TYPES)
            .expect_err("tags")
            .contains("tags items")
    );
    // An array without `items`.
    let mut spec = nested_spec();
    spec["components"]["schemas"]["Parent"]["properties"]["tags"]
        .as_object_mut()
        .expect("object")
        .remove("items");
    assert!(
        nested(&spec, NESTED_TYPES)
            .expect_err("no items")
            .contains("no `items`")
    );
    // A nested field the spec lacks, and a nested required-but-nullable field.
    let mut spec = nested_spec();
    spec["components"]["schemas"]["Sub"]["properties"]
        .as_object_mut()
        .expect("object")
        .remove("n");
    assert!(
        nested(&spec, NESTED_TYPES)
            .expect_err("missing")
            .contains("Sub.n is not in the spec")
    );
    let mut spec = nested_spec();
    spec["components"]["schemas"]["Sub"]["properties"]["n"] =
        json!({"type": ["integer", "null"], "format": "int64"});
    assert!(
        nested(&spec, NESTED_TYPES)
            .expect_err("nullable")
            .contains("nullable")
    );
}

#[test]
fn a_nested_type_missing_from_the_registry_fails() {
    let only_parent = &NESTED_TYPES[..1];
    assert!(
        nested(&nested_spec(), only_parent)
            .expect_err("unregistered")
            .contains("no client type has SCHEMA")
    );
}

#[test]
fn nesting_is_bounded() {
    // A type that names itself: the recursion must stop with an error, not overflow the stack.
    const LOOP: &[Field] = &[Field {
        name: "me",
        kind: Kind::Object,
        required: true,
        reference: Some("Loop"),
        items: None,
    }];
    let types = [TypeInfo {
        schema: "Loop",
        fields: LOOP,
    }];
    let spec = json!({"components": {"schemas": {"Loop": {
        "type": "object", "required": ["me"], "properties": {"me": {"$ref": "#/components/schemas/Loop"}}}}}});
    assert!(
        check_type(&spec, &types, "Loop", LOOP, Direction::Response)
            .expect_err("deep")
            .contains("too deep")
    );
}

#[test]
fn every_nested_type_of_the_real_registry_is_registered() {
    for t in TYPES {
        for f in t.fields {
            if let Some(n) = f.reference {
                assert!(
                    TYPES.iter().any(|x| x.schema == n),
                    "{}.{} names unregistered {n}",
                    t.schema,
                    f.name
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Adversary r1 (#283): nested types. ADR 0010 section 7 check 5 says a `Vec` field "is checked against `items`", and
// the resolver claims an unresolvable `$ref` fails closed. Each test drifts only a nested reference in the real spec.
// ---------------------------------------------------------------------------------------------------------------

fn list_cameras_op() -> Op {
    *OPS.iter()
        .find(|o| o.id == "list_cameras")
        .expect("list_cameras row")
}

#[test]
fn adv_a_vec_field_whose_items_name_another_schema_fails() {
    let mut spec = load_spec();
    spec["components"]["schemas"]["CameraList"]["properties"]["cameras"]["items"] =
        json!({"$ref": "#/components/schemas/ModelDto"});
    assert!(
        check_op(&spec, TYPES, &list_cameras_op()).is_err(),
        "CameraList.cameras now holds ModelDto items, but the client decodes Vec<CameraDto>"
    );
}

#[test]
fn adv_a_vec_field_whose_items_are_strings_fails() {
    let mut spec = load_spec();
    spec["components"]["schemas"]["CameraList"]["properties"]["cameras"]["items"] =
        json!({"type": "string"});
    assert!(
        check_op(&spec, TYPES, &list_cameras_op()).is_err(),
        "CameraList.cameras is now an array of strings, but the client decodes Vec<CameraDto>"
    );
}

#[test]
fn adv_an_unresolvable_ref_inside_items_fails_closed() {
    let mut spec = load_spec();
    spec["components"]["schemas"]["CameraList"]["properties"]["cameras"]["items"] =
        json!({"$ref": "#/components/schemas/DoesNotExist"});
    assert!(
        check_op(&spec, TYPES, &list_cameras_op()).is_err(),
        "an unresolvable $ref under `items` must fail closed"
    );
}

#[test]
fn adv_an_unsupported_keyword_inside_items_fails_closed() {
    let mut spec = load_spec();
    spec["components"]["schemas"]["CameraList"]["properties"]["cameras"]["items"] =
        json!({"not": {"type": "string"}});
    assert!(
        check_op(&spec, TYPES, &list_cameras_op()).is_err(),
        "an unsupported keyword under `items` must fail closed"
    );
}

#[test]
fn adv_an_object_field_that_refs_another_schema_fails() {
    let mut spec = load_spec();
    // CameraDto.model is ModelDto { vendor, model } in the client; point the spec at StreamsDto { main, sub }.
    spec["components"]["schemas"]["CameraDto"]["properties"]["model"] =
        json!({"$ref": "#/components/schemas/StreamsDto"});
    let get_camera = *OPS
        .iter()
        .find(|o| o.id == "get_camera")
        .expect("get_camera row");
    assert!(
        check_op(&spec, TYPES, &get_camera).is_err(),
        "CameraDto.model now names StreamsDto, but the client decodes ModelDto"
    );
}

#[test]
fn adv_the_drift_above_is_a_real_runtime_failure() {
    // A body that is valid under the drifted spec of the first test does not decode: the gap is not cosmetic.
    let body = r#"{"cameras":[{"vendor":"v","model":"m"}]}"#;
    let decoded: Result<wardenlens_ui::api::types::CameraList, _> = serde_json::from_str(body);
    assert!(decoded.is_err());
}

// ---------------------------------------------------------------------------------------------------------------
// Round 3 (#283): the spec must not admit any value the client type cannot decode (SUBSET, not overlap).
// ---------------------------------------------------------------------------------------------------------------

fn prop_spec(schema: &Value) -> Value {
    json!({"components": {"schemas": {"T": {
        "type": "object", "required": ["x"], "properties": {"x": schema}
    }}}})
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "called with json! temporaries; passing by value keeps the call sites short"
)]
fn field_check(kind: Kind, required: bool, schema: Value, dir: Direction) -> Res {
    let fields = [Field::new("x", kind, required)];
    check_type(&prop_spec(&schema), &[], "T", &fields, dir)
}

#[test]
fn a_response_kind_must_decode_every_kind_the_spec_allows() {
    for schema in [
        json!({"type": ["integer", "string"]}),
        json!({"oneOf": [{"type": "integer"}, {"type": "string"}]}),
        json!({"anyOf": [{"type": "integer"}, {"type": "string"}]}),
        json!({"type": ["integer", "string", "null"]}),
    ] {
        assert!(
            field_check(Kind::Integer, true, schema.clone(), Direction::Response).is_err(),
            "{schema}"
        );
        assert!(
            field_check(Kind::String, true, schema.clone(), Direction::Response).is_err(),
            "{schema}"
        );
    }
    // A spec that allows only what the client decodes passes, with or without null for an Option.
    field_check(
        Kind::Integer,
        true,
        json!({"type": "integer", "format": "int64"}),
        Direction::Response,
    )
    .expect("integer");
    field_check(
        Kind::Integer,
        false,
        json!({"type": ["integer", "null"], "format": "int32"}),
        Direction::Response,
    )
    .expect("opt");
    // A number client decodes integers and numbers; an integer client does not decode a number.
    // RULED CHANGE (r4): a union of two non-null branches is refused, even when the client could decode both.
    assert!(
        field_check(
            Kind::Number,
            true,
            json!({"oneOf": [{"type": "integer"}, {"type": "number"}]}),
            Direction::Response,
        )
        .expect_err("union")
        .contains("non-null branches")
    );
    field_check(
        Kind::Number,
        true,
        json!({"type": ["integer", "number"]}),
        Direction::Response,
    )
    .expect("number");
    assert!(
        field_check(
            Kind::Integer,
            true,
            json!({"type": "number"}),
            Direction::Response
        )
        .is_err()
    );
    // A schema with no kind at all admits anything: refused.
    assert!(field_check(Kind::String, true, json!({}), Direction::Response).is_err());
}

#[test]
fn a_request_kind_must_be_one_the_spec_accepts() {
    // (client kind, spec schema, accepted)
    let table = [
        (Kind::String, json!({"type": "string"}), true),
        (Kind::String, json!({"type": ["string", "integer"]}), true),
        (Kind::String, json!({"type": "integer"}), false),
        (Kind::Integer, json!({"type": "integer"}), true),
        (Kind::Integer, json!({"type": "number"}), true),
        (Kind::Integer, json!({"type": "string"}), false),
        (Kind::Number, json!({"type": "number"}), true),
        (Kind::Number, json!({"type": "integer"}), false),
        (Kind::Boolean, json!({"type": "boolean"}), true),
        (Kind::Boolean, json!({"type": "string"}), false),
        (
            Kind::Array,
            json!({"type": "array", "items": {"type": "string"}}),
            true,
        ),
        (Kind::Array, json!({"type": "object"}), false),
        (Kind::Object, json!({"type": "object"}), true),
        (Kind::Object, json!({"type": "array"}), false),
    ];
    for (kind, schema, accepted) in table {
        let r = field_check(kind, true, schema.clone(), Direction::Request);
        assert_eq!(r.is_ok(), accepted, "{kind:?} over {schema}: {r:?}");
    }
}

#[test]
fn a_client_enum_over_a_free_string_is_refused_for_a_response_and_fine_for_a_request() {
    const E: Kind = Kind::Enum(&["a", "b"]);
    let free = json!({"type": "string"});
    // The spec admits any string, the client decodes only "a" and "b".
    let r = field_check(E, true, free.clone(), Direction::Response);
    assert!(r.expect_err("response").contains("free string"));
    // The client sends only "a" or "b", which a free string accepts.
    field_check(E, true, free.clone(), Direction::Request).expect("request");
    // The reverse: a free-string client over a spec enum cannot be sent, but any enum value decodes as a string.
    let spec_enum = json!({"type": "string", "enum": ["a", "b"]});
    assert!(field_check(Kind::String, true, spec_enum.clone(), Direction::Request).is_err());
    field_check(Kind::String, true, spec_enum, Direction::Response).expect("decodes");
}

#[test]
fn nullable_array_items_are_checked_for_objects_and_strings() {
    let items_spec = |items: Value| {
        json!({"components": {"schemas": {
            "T": {"type": "object", "required": ["x"], "properties": {"x": {"type": "array", "items": items}}},
            "Sub": {"type": "object", "required": ["n"], "properties": {"n": {"type": "integer", "format": "int64"}}}
        }}})
    };
    let sub = [TypeInfo {
        schema: "Sub",
        fields: SUB_FIELDS,
    }];
    let non_null_obj = Field {
        name: "x",
        kind: Kind::Array,
        required: true,
        reference: Some("Sub"),
        items: Some(Kind::Object),
    };
    let null_obj = Field {
        items: Some(Kind::Nullable(&Kind::Object)),
        ..non_null_obj
    };
    let non_null_str = Field {
        reference: None,
        items: Some(Kind::String),
        ..non_null_obj
    };
    let null_str = Field {
        items: Some(Kind::Nullable(&Kind::String)),
        ..non_null_str
    };
    let nullable_obj = json!({"oneOf": [{"$ref": "#/components/schemas/Sub"}, {"type": "null"}]});
    let plain_obj = json!({"$ref": "#/components/schemas/Sub"});
    let nullable_str = json!({"type": ["string", "null"]});
    let plain_str = json!({"type": "string"});
    let run = |f: Field, items: Value| {
        check_type(&items_spec(items), &sub, "T", &[f], Direction::Response)
    };
    // Vec<T> over nullable items fails; Vec<Option<T>> passes over either.
    assert!(
        run(non_null_obj, nullable_obj.clone())
            .expect_err("obj")
            .contains("may be null")
    );
    assert!(
        run(non_null_str, nullable_str.clone())
            .expect_err("str")
            .contains("may be null")
    );
    run(null_obj, nullable_obj).expect("Vec<Option<obj>> over nullable");
    run(null_obj, plain_obj.clone()).expect("Vec<Option<obj>> over plain");
    run(null_str, nullable_str).expect("Vec<Option<str>> over nullable");
    run(null_str, plain_str.clone()).expect("Vec<Option<str>> over plain");
    run(non_null_obj, plain_obj).expect("Vec<obj> over plain");
    run(non_null_str, plain_str).expect("Vec<str> over plain");
    // The wrapped kind is still checked.
    assert!(run(null_str, json!({"type": ["integer", "null"]})).is_err());
}

#[test]
fn the_types_declare_nullable_items_for_vec_of_option() {
    use wardenlens_ui::api::types::ApiField;
    assert_eq!(
        <Vec<Option<String>> as ApiField>::ITEMS,
        Some(Kind::Nullable(&Kind::String))
    );
    assert_eq!(<Vec<String> as ApiField>::ITEMS, Some(Kind::String));
    assert_eq!(<Option<Vec<String>> as ApiField>::ITEMS, Some(Kind::String));
}

#[test]
fn only_an_exact_null_branch_counts_as_null() {
    // RULED CHANGE (r4): the old guard "a branch without a type accepts any value" is replaced by the union rule:
    // `{}` is a non-null branch, so two of them (or one beside a typed branch) are refused.
    let two = prop_spec(&json!({"oneOf": [{"type": "integer"}, {}]}));
    let fields = [Field::new("x", Kind::Integer, true)];
    assert!(
        check_type(&two, &[], "T", &fields, Direction::Response)
            .expect_err("two")
            .contains("non-null branches")
    );
    // A lone `{}` plus null: no kind at all, so no client kind fits.
    assert!(
        field_check(
            Kind::Integer,
            false,
            json!({"oneOf": [{}, {"type": "null"}]}),
            Direction::Response
        )
        .is_err()
    );
    // Branches that are only an enum, only a $ref or only a description are NOT null branches.
    for not_null in [
        json!({"enum": ["unknown"]}),
        json!({"$ref": "#/components/schemas/Mode"}),
        json!({"description": "x"}),
    ] {
        assert!(!is_null_branch(&not_null), "{not_null}");
    }
    // Exactly `{type: null}`, with or without a description, or `{enum: [null]}`, is null.
    for null in [
        json!({"type": "null"}),
        json!({"type": "null", "description": "d"}),
        json!({"enum": [null]}),
    ] {
        assert!(is_null_branch(&null), "{null}");
    }
    assert!(!is_null_branch(&json!({"type": "null", "enum": ["a"]})));
    assert!(!is_null_branch(&json!({"type": "null", "minimum": 1})));
    field_check(
        Kind::Integer,
        false,
        json!({"oneOf": [{"type": "integer", "format": "int64"}, {"type": "null"}]}),
        Direction::Response,
    )
    .expect("null branch");
    field_check(
        Kind::Integer,
        false,
        json!({"anyOf": [{"enum": [null]}, {"type": "integer", "format": "int64"}]}),
        Direction::Response,
    )
    .expect("enum null branch, either order");
}

#[test]
fn query_kinds_are_checked_against_the_spec() {
    let q = |kind: QueryKind, schema: Value| {
        let mut spec = fab_spec();
        spec["paths"]["/api/v1/things/{id}"]["get"]["parameters"][2]["schema"] = schema;
        let query: &'static [QueryParam] = Box::leak(Box::new([
            QueryParam {
                name: "q",
                kind: QueryKind::String,
                required: true,
            },
            QueryParam {
                name: "n",
                kind,
                required: false,
            },
        ]));
        let op = Op { query, ..GOOD_GET };
        check_op(&spec, FAB_TYPES, &op)
    };
    q(
        QueryKind::Unsigned,
        json!({"type": "integer", "minimum": 0}),
    )
    .expect("unsigned over minimum 0");
    q(QueryKind::Unsigned, json!({"type": "integer"})).expect("unsigned over any integer");
    assert!(q(QueryKind::Unsigned, json!({"type": "string"})).is_err());
    assert!(
        q(QueryKind::Integer, json!({"type": "integer", "minimum": 0}))
            .expect_err("min")
            .contains("minimum")
    );
    assert!(q(QueryKind::Integer, json!({"type": "integer", "minimum": 5})).is_err());
    q(QueryKind::Integer, json!({"type": "integer"})).expect("signed over any integer");
    q(
        QueryKind::Integer,
        json!({"type": "integer", "minimum": -5}),
    )
    .expect("signed over a negative minimum");
    // Enums: a subset passes; an extra value, no enum and a free string over an enum all fail.
    let spec_enum = json!({"type": "string", "enum": ["x", "y"]});
    q(QueryKind::Enum(&["x"]), spec_enum.clone()).expect("subset");
    q(QueryKind::Enum(&["x", "y"]), spec_enum.clone()).expect("equal");
    assert!(
        q(QueryKind::Enum(&["x", "z"]), spec_enum.clone())
            .expect_err("extra")
            .contains("\"z\"")
    );
    assert!(q(QueryKind::Enum(&["x"]), json!({"type": "string"})).is_err());
    assert!(q(QueryKind::String, spec_enum).is_err());
    q(QueryKind::Boolean, json!({"type": "boolean"})).expect("boolean");
    assert!(q(QueryKind::Boolean, json!({"type": "integer"})).is_err());
}

#[test]
fn a_nested_schema_that_is_not_an_object_is_refused() {
    let spec = json!({"components": {"schemas": {"T": {"type": "string"}}}});
    assert!(
        check_type(&spec, &[], "T", &[], Direction::Response)
            .expect_err("string")
            .contains("is not an object")
    );
    // Nested, `kind_ok` already refuses a non-object (see the kind tables), so this guard is reached through the
    // top-level call only; it stays because a type may be checked against a schema that resolves to no object.
}

#[test]
fn a_direct_ref_must_name_the_nested_type() {
    // `Other` has exactly the fields of `Sub`, so a structural check alone would pass.
    let mut spec = nested_spec();
    spec["components"]["schemas"]["Other"] = spec["components"]["schemas"]["Sub"].clone();
    spec["components"]["schemas"]["Parent"]["properties"]["sub"] =
        json!({"$ref": "#/components/schemas/Other"});
    assert!(
        nested(&spec, NESTED_TYPES)
            .expect_err("object")
            .contains("the spec names \"Other\"")
    );
    let mut spec = nested_spec();
    spec["components"]["schemas"]["Other"] = spec["components"]["schemas"]["Sub"].clone();
    spec["components"]["schemas"]["Parent"]["properties"]["subs"]["items"] =
        json!({"$ref": "#/components/schemas/Other"});
    assert!(
        nested(&spec, NESTED_TYPES)
            .expect_err("items")
            .contains("the spec names \"Other\"")
    );
}

// ---------------------------------------------------------------------------------------------------------------
// Adversary r2 (#283): kinds and nullability the checker must not widen. Each test drifts the real spec in a way that
// makes a body valid under the spec undecodable by the client, and asserts the contract check notices.
// ---------------------------------------------------------------------------------------------------------------

fn op_by_id(id: &str) -> Op {
    *OPS.iter().find(|o| o.id == id).expect("op row")
}

#[test]
fn adv2_a_response_integer_over_an_integer_or_string_property_fails() {
    // SegmentDto.bytes is u64 in the client. The spec now also allows a string: a server that sends "12" breaks it.
    let mut spec = load_spec();
    spec["components"]["schemas"]["SegmentDto"]["properties"]["bytes"]["type"] =
        json!(["integer", "string"]);
    assert!(
        check_op(&spec, TYPES, &op_by_id("list_recordings")).is_err(),
        "SegmentDto.bytes may now be a string, but the client decodes u64"
    );
}

#[test]
fn adv2_a_response_string_over_a_oneof_string_or_integer_property_fails() {
    let mut spec = load_spec();
    spec["components"]["schemas"]["Health"]["properties"]["status"] =
        json!({"oneOf": [{"type": "string"}, {"type": "integer"}]});
    assert!(
        check_op(&spec, TYPES, &op_by_id("health")).is_err(),
        "Health.status may now be an integer, but the client decodes String"
    );
}

#[test]
fn adv2_the_multi_kind_drift_is_a_real_runtime_failure() {
    let body = r#"{"status":7}"#;
    let decoded: Result<wardenlens_ui::api::types::Health, _> = serde_json::from_str(body);
    assert!(decoded.is_err());
}

#[test]
fn adv2_a_vec_of_objects_over_nullable_items_fails() {
    // CameraList.cameras is Vec<CameraDto>: a `null` item cannot decode.
    let mut spec = load_spec();
    spec["components"]["schemas"]["CameraList"]["properties"]["cameras"]["items"] =
        json!({"oneOf": [{"$ref": "#/components/schemas/CameraDto"}, {"type": "null"}]});
    assert!(
        check_op(&spec, TYPES, &op_by_id("list_cameras")).is_err(),
        "CameraList.cameras items are now nullable, but the client decodes Vec<CameraDto>"
    );
}

#[test]
fn adv2_a_vec_of_strings_over_nullable_items_fails() {
    const F: &[Field] = &[Field {
        name: "tags",
        kind: Kind::Array,
        required: true,
        reference: None,
        items: Some(Kind::String),
    }];
    let mut spec = fab_spec();
    spec["components"]["schemas"]["Thing"]["properties"]["tags"] =
        json!({"type": "array", "items": {"type": ["string", "null"]}});
    spec["components"]["schemas"]["Thing"]["required"] = json!(["id", "size", "mode", "tags"]);
    expect_fail(&spec, &with_types("Thing", F), &GOOD_GET, "Thing.tags");
}

#[test]
fn adv2_the_nullable_items_drift_is_a_real_runtime_failure() {
    let decoded: Result<wardenlens_ui::api::types::CameraList, _> =
        serde_json::from_str(r#"{"cameras":[null]}"#);
    assert!(decoded.is_err());
}

#[test]
fn adv2_an_empty_oneof_branch_is_not_taken_for_null() {
    // `{}` accepts any JSON value; it is not the `null` branch, so the property is no longer an integer.
    let mut spec = fab_spec();
    spec["components"]["schemas"]["Thing"]["properties"]["size"] =
        json!({"oneOf": [{"type": "integer"}, {}]});
    expect_fail(&spec, FAB_TYPES, &GOOD_GET, "Thing.size");
}

#[test]
fn adv2_a_string_query_over_a_spec_enum_query_fails() {
    // Check 6: a request may send only values the spec lists. A free-string query parameter can send any value.
    let mut spec = fab_spec();
    spec["paths"]["/api/v1/things/{id}"]["get"]["parameters"][1]["schema"] =
        json!({"type": "string", "enum": ["x", "y"]});
    expect_fail(&spec, FAB_TYPES, &GOOD_GET, "query q");
}

// ---------------------------------------------------------------------------------------------------------------
// Round 4 (#283): union rule, unsigned width and sign, required request fields, allOf enums, bodiless 2xx.
// ---------------------------------------------------------------------------------------------------------------

#[test]
fn unsigned_response_fields_need_a_nonnegative_minimum_and_a_format_that_fits() {
    let int = |extra: Value| {
        let mut v = json!({"type": "integer"});
        for (k, x) in extra.as_object().expect("object") {
            v[k] = x.clone();
        }
        v
    };
    // (bits, spec, fits)
    let table = [
        (32, int(json!({"format": "int32", "minimum": 0})), true),
        (64, int(json!({"format": "int64", "minimum": 0})), true),
        (64, int(json!({"format": "int32", "minimum": 0})), true),
        (32, int(json!({"format": "int64", "minimum": 0})), false),
        (32, int(json!({"format": "int32"})), false),
        (32, int(json!({"format": "int32", "minimum": -1})), false),
        (64, int(json!({"format": "int64"})), false),
        (64, int(json!({"minimum": 0})), false),
        (32, int(json!({"minimum": 0})), false),
        (
            64,
            json!({"type": ["integer", "null"], "format": "int64", "minimum": 0}),
            false,
        ),
    ];
    for (bits, schema, fits) in table {
        // the last row is nullable, so a non-Option field fails for nullability too
        let r = field_check(
            Kind::Unsigned(bits),
            true,
            schema.clone(),
            Direction::Response,
        );
        assert_eq!(r.is_ok(), fits, "u{bits} over {schema}: {r:?}");
    }
    // A nullable property is fine for an Option and still needs the bounds.
    field_check(
        Kind::Unsigned(64),
        false,
        json!({"type": ["integer", "null"], "format": "int64", "minimum": 0}),
        Direction::Response,
    )
    .expect("option");
}

#[test]
fn a_request_unsigned_can_be_sent_to_any_integer_property() {
    for schema in [
        json!({"type": "integer"}),
        json!({"type": "integer", "format": "int64"}),
        json!({"type": "number"}),
    ] {
        field_check(Kind::Unsigned(32), true, schema.clone(), Direction::Request)
            .expect("sendable");
    }
    assert!(
        field_check(
            Kind::Unsigned(32),
            true,
            json!({"type": "string"}),
            Direction::Request
        )
        .is_err()
    );
}

#[test]
fn every_spec_required_request_property_must_be_a_required_client_field() {
    let spec = prop_spec(&json!({"type": "string"}));
    let fields = [Field::new("x", Kind::String, true)];
    check_type(&spec, &[], "T", &fields, Direction::Request).expect("required field");
    let fields = [Field::new("x", Kind::String, false)];
    assert!(
        check_type(&spec, &[], "T", &fields, Direction::Request)
            .expect_err("optional")
            .contains("optional")
    );
    // An optional field over an optional spec property is fine.
    let mut spec = prop_spec(&json!({"type": "string"}));
    spec["components"]["schemas"]["T"]["required"] = json!([]);
    check_type(&spec, &[], "T", &fields, Direction::Request).expect("optional over optional");
}

#[test]
fn optional_fields_are_omitted_when_serialised_never_sent_as_null() {
    use wardenlens_ui::api::types::{StreamsDto, TierDto};
    let streams = serde_json::to_value(StreamsDto {
        main: "m".into(),
        sub: None,
    })
    .expect("serialises");
    assert_eq!(streams, json!({"main": "m"}));
    let tier = serde_json::to_value(TierDto {
        segments: 1,
        free_bytes: None,
        free_percent: Some(5),
        total_bytes: None,
        min_free_percent: None,
        below_floor: None,
        newest_segment: None,
        oldest_segment: None,
    })
    .expect("serialises");
    assert_eq!(tier, json!({"segments": 1, "free_percent": 5}));
}

#[test]
fn allof_enums_intersect_for_a_response_too() {
    let schema = json!({"allOf": [
        {"type": "string", "enum": ["a", "b"]},
        {"type": "string", "enum": ["b", "c"]}
    ]});
    // Only "b" is valid, so a client enum that decodes "b" suffices for a response and one that may send "a" fails.
    field_check(
        Kind::Enum(&["b"]),
        true,
        schema.clone(),
        Direction::Response,
    )
    .expect("covers the intersection");
    assert!(
        field_check(
            Kind::Enum(&["a"]),
            true,
            schema.clone(),
            Direction::Response
        )
        .is_err()
    );
    field_check(Kind::Enum(&["b"]), true, schema.clone(), Direction::Request)
        .expect("sends only b");
    assert!(field_check(Kind::Enum(&["a", "b"]), true, schema, Direction::Request).is_err());
}

#[test]
fn a_bodiless_or_differently_typed_2xx_beside_the_200_fails_when_the_op_needs_a_body() {
    let ok_body = json!({"content": {"application/json": {"schema": {"$ref": "#/components/schemas/Thing"}}}});
    let other = json!({"content": {"application/json": {"schema": {"$ref": "#/components/schemas/NewThing"}}}});
    let mut spec = fab_spec();
    for (extra, fails) in [
        (json!({"description": "no content"}), true),
        (other, true),
        (ok_body, false),
    ] {
        spec["paths"]["/api/v1/things/{id}"]["get"]["responses"] = json!({
            "200": {"content": {"application/json": {"schema": {"$ref": "#/components/schemas/Thing"}}}},
            "204": extra
        });
        assert_eq!(check_op(&spec, FAB_TYPES, &GOOD_GET).is_err(), fails);
    }
    // An op with no response type does not care.
    let mut spec = fab_spec();
    spec["paths"]["/api/v1/things/{id}"]["post"]["responses"] =
        json!({"200": {"description": "x"}, "204": {"description": "y"}});
    check_op(&spec, FAB_TYPES, &GOOD_POST).expect("no response type");
}

#[test]
fn a_nullable_oneof_ref_is_compared_by_name_for_array_items_too() {
    let mut spec = nested_spec();
    spec["components"]["schemas"]["Other"] = spec["components"]["schemas"]["Sub"].clone();
    spec["components"]["schemas"]["Parent"]["properties"]["subs"]["items"] =
        json!({"anyOf": [{"$ref": "#/components/schemas/Other"}]});
    assert!(
        nested(&spec, NESTED_TYPES)
            .expect_err("name")
            .contains("the spec names \"Other\"")
    );
}

// ---------------------------------------------------------------------------------------------------------------
// Adversary r3 (#283): branch shapes the round-3 SUBSET check still widens. Each spec below admits a body the client
// type cannot decode, so the contract check must fail.
// ---------------------------------------------------------------------------------------------------------------

#[test]
fn adv3_a_oneof_branch_that_is_only_an_enum_is_not_a_null_branch() {
    // `{"enum": [...]}` without `type` is a string branch in OpenAPI 3.1, not the null branch: "unknown" is valid.
    let mut spec = load_spec();
    spec["components"]["schemas"]["SegmentDto"]["properties"]["bytes"] = json!({
        "oneOf": [{"type": "integer", "minimum": 0}, {"enum": ["unknown"]}]
    });
    assert!(
        check_op(&spec, TYPES, &op_by_id("list_recordings")).is_err(),
        "SegmentDto.bytes may now be the string \"unknown\", but the client decodes u64"
    );
}

#[test]
fn adv3_a_free_string_branch_beside_an_enum_branch_fails_for_a_response_enum() {
    // ConnectionDto.error_kind is Option<FailureKind>; the spec now also admits any string.
    let mut spec = load_spec();
    spec["components"]["schemas"]["ConnectionDto"]["properties"]["error_kind"] = json!({
        "oneOf": [
            {"$ref": "#/components/schemas/FailureKindDto"},
            {"type": "string"},
            {"type": "null"}
        ]
    });
    assert!(
        check_op(&spec, TYPES, &op_by_id("get_camera")).is_err(),
        "error_kind may now be any string, but the client decodes only the FailureKind values"
    );
}

#[test]
fn adv3_the_free_string_drift_is_a_real_runtime_failure() {
    let body = json!({"state": "streaming", "since": 1, "attempts": 0, "error_kind": "brand-new"});
    assert!(serde_json::from_value::<wardenlens_ui::api::types::ConnectionDto>(body).is_err());
}

#[test]
fn adv3_oneof_object_branches_that_type_a_property_differently_fail() {
    // Both branches require `x`, but the second makes it a string: {"x": "s"} is valid, an i64 cannot decode it.
    let spec = json!({"components": {"schemas": {"T": {"oneOf": [
        {"type": "object", "required": ["x"], "properties": {"x": {"type": "integer"}}},
        {"type": "object", "required": ["x"], "properties": {"x": {"type": "string"}}}
    ]}}}});
    let fields = [Field::new("x", Kind::Integer, true)];
    assert!(check_type(&spec, &[], "T", &fields, Direction::Response).is_err());
}

#[test]
fn adv3_oneof_array_branches_with_different_items_fail() {
    let fields = [Field {
        name: "x",
        kind: Kind::Array,
        required: true,
        reference: None,
        items: Some(Kind::Integer),
    }];
    let spec = prop_spec(&json!({"oneOf": [
        {"type": "array", "items": {"type": "integer"}},
        {"type": "array", "items": {"type": "string"}}
    ]}));
    assert!(check_type(&spec, &[], "T", &fields, Direction::Response).is_err());
}

#[test]
fn adv3_allof_enums_intersect_for_a_request() {
    // allOf means BOTH constraints hold: only "b" is valid, so a client that may send "a" must fail.
    let schema = json!({"allOf": [
        {"type": "string", "enum": ["a", "b"]},
        {"type": "string", "enum": ["b"]}
    ]});
    assert!(field_check(Kind::Enum(&["a", "b"]), true, schema, Direction::Request).is_err());
}

#[test]
fn adv3_an_optional_request_field_over_a_spec_required_property_fails() {
    // `x` is required by the spec; the client field is an Option and may leave it out (None), which the spec refuses.
    assert!(
        field_check(
            Kind::String,
            false,
            json!({"type": "string"}),
            Direction::Request
        )
        .is_err()
    );
}

#[test]
fn adv3_a_u32_field_over_an_unbounded_int64_property_fails() {
    // ConnectionDto.attempts is u32 in the client. The spec retypes it to an int64 with no minimum: -1 and 2^32 are
    // valid bodies the client cannot decode (ADR 0010 section 7: a retype of something the UI uses must fail).
    let mut spec = load_spec();
    spec["components"]["schemas"]["ConnectionDto"]["properties"]["attempts"] =
        json!({"type": "integer", "format": "int64"});
    assert!(check_op(&spec, TYPES, &op_by_id("get_camera")).is_err());
    let body = json!({"state": "streaming", "since": 1, "attempts": -1});
    assert!(serde_json::from_value::<wardenlens_ui::api::types::ConnectionDto>(body).is_err());
}

#[test]
fn adv3_a_documented_204_beside_the_200_fails_for_an_op_that_needs_a_body() {
    // The client decodes the 200 body; a 204 the spec also documents is an empty body it answers with Decode.
    let mut spec = load_spec();
    spec["paths"]["/api/v1/health"]["get"]["responses"]["204"] =
        json!({"description": "no content"});
    assert!(check_op(&spec, TYPES, &op_by_id("health")).is_err());
}

#[test]
fn adv3_a_ref_inside_a_nullable_oneof_must_name_the_nested_type() {
    // As a_direct_ref_must_name_the_nested_type, but through the `oneOf [$ref, null]` shape the real spec uses.
    let mut spec = load_spec();
    spec["components"]["schemas"]["OtherFailure"] =
        spec["components"]["schemas"]["LastFailureDto"].clone();
    spec["components"]["schemas"]["ConnectionDto"]["properties"]["last_failure"]["oneOf"][0]["$ref"] =
        json!("#/components/schemas/OtherFailure");
    assert!(check_op(&spec, TYPES, &op_by_id("get_camera")).is_err());
}

// ---------------------------------------------------------------------------------------------------------------
// Round 5 (#283): body schema, unsigned widths, i64 format, nested arrays, allOf, enum intersection, macro attributes.
// ---------------------------------------------------------------------------------------------------------------

fn body_spec(schema: &Value) -> Value {
    json!({"components": {"schemas": {"B": schema}}})
}

#[test]
fn the_body_schema_must_be_exactly_an_object_in_both_directions() {
    let fields = [Field::new("x", Kind::String, true)];
    let obj = json!({"type": "object", "required": ["x"], "properties": {"x": {"type": "string"}}});
    for dir in [Direction::Response, Direction::Request] {
        check_type(&body_spec(&obj), &[], "B", &fields, dir).expect("plain object");
        for kinds in [json!(["object", "null"]), json!(["object", "string"])] {
            let mut schema = obj.clone();
            schema["type"] = kinds.clone();
            let r = check_type(&body_spec(&schema), &[], "B", &fields, dir);
            assert!(r.is_err(), "{dir:?} {kinds}: {r:?}");
        }
        let wrapped = json!({"oneOf": [obj.clone(), {"type": "null"}]});
        assert!(
            check_type(&body_spec(&wrapped), &[], "B", &fields, dir).is_err(),
            "{dir:?} nullable oneOf"
        );
    }
}

#[test]
fn unsigned_widths_other_than_32_and_64_are_refused() {
    let schema = json!({"type": "integer", "format": "int64", "minimum": 0});
    for bits in [0_u8, 1, 8, 16, 31, 33, 63, 65, 128] {
        for dir in [Direction::Response, Direction::Request] {
            let r = field_check(Kind::Unsigned(bits), true, schema.clone(), dir);
            assert!(
                r.expect_err("width").contains("not supported"),
                "u{bits} {dir:?}"
            );
        }
    }
    for bits in [32_u8, 64] {
        field_check(
            Kind::Unsigned(bits),
            true,
            json!({"type": "integer", "format": "int64", "minimum": 0}),
            Direction::Request,
        )
        .expect("32 and 64 are sendable");
    }
}

#[test]
fn a_signed_integer_response_needs_an_int32_or_int64_format() {
    for (format, ok) in [
        (Some("int32"), true),
        (Some("int64"), true),
        (Some("double"), false),
        (Some("uint64"), false),
        (None, false),
    ] {
        let mut schema = json!({"type": "integer"});
        if let Some(f) = format {
            schema["format"] = json!(f);
        }
        let r = field_check(Kind::Integer, true, schema, Direction::Response);
        assert_eq!(r.is_ok(), ok, "{format:?}: {r:?}");
    }
    // A request needs no format (a signed integer is sent to any integer property without a non-negative minimum).
    field_check(
        Kind::Integer,
        true,
        json!({"type": "integer"}),
        Direction::Request,
    )
    .expect("request");
}

#[test]
fn nested_arrays_are_refused_even_when_nullable() {
    for items in [Kind::Array, Kind::Nullable(&Kind::Array)] {
        let fields = [Field {
            name: "x",
            kind: Kind::Array,
            required: true,
            reference: None,
            items: Some(items),
        }];
        let spec = prop_spec(
            &json!({"type": "array", "items": {"type": "array", "items": {"type": "string"}}}),
        );
        for dir in [Direction::Response, Direction::Request] {
            let r = check_type(&spec, &[], "T", &fields, dir);
            assert!(
                r.expect_err("nested").contains("nested arrays"),
                "{items:?} {dir:?}"
            );
        }
    }
}

#[test]
fn two_allof_branches_defining_one_property_are_refused_in_both_directions() {
    let spec = json!({"components": {"schemas": {"T": {"allOf": [
        {"type": "object", "required": ["x"], "properties": {"x": {"type": "string"}}},
        {"type": "object", "properties": {"x": {"type": "string"}}}
    ]}}}});
    let fields = [Field::new("x", Kind::String, true)];
    for dir in [Direction::Response, Direction::Request] {
        assert!(
            check_type(&spec, &[], "T", &fields, dir)
                .expect_err("dup")
                .contains("both define property")
        );
    }
}

#[test]
fn a_single_oneof_branch_enum_intersects_with_the_outer_enum_in_both_directions() {
    let schema = json!({"enum": ["a", "b"], "type": "string", "oneOf": [{"type": "string", "enum": ["b", "c"]}]});
    // Only "b" is valid.
    field_check(
        Kind::Enum(&["b"]),
        true,
        schema.clone(),
        Direction::Response,
    )
    .expect("covers b");
    assert!(
        field_check(
            Kind::Enum(&["a"]),
            true,
            schema.clone(),
            Direction::Response
        )
        .is_err()
    );
    field_check(Kind::Enum(&["b"]), true, schema.clone(), Direction::Request).expect("sends b");
    assert!(field_check(Kind::Enum(&["b", "c"]), true, schema, Direction::Request).is_err());
}

#[test]
fn api_type_macros_accept_only_doc_attributes() {
    let src =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/api/types.rs"))
            .expect("types.rs");
    for forbidden in ["$meta:meta", "$fmeta:meta", "$vmeta:meta", "$(#[$"] {
        assert!(
            !src.contains(forbidden),
            "a macro pattern accepts arbitrary attributes: {forbidden}"
        );
    }
    // The macros emit their own serde attributes inline; a standalone `#[serde(` line would rename a wire field behind
    // FIELDS' back.
    let outside: Vec<&str> = src
        .lines()
        .filter(|l| l.trim_start().starts_with("#[serde("))
        .collect();
    assert_eq!(
        outside.len(),
        0,
        "unexpected #[serde(...)] attributes: {outside:?}"
    );
}

// ---------------------------------------------------------------------------------------------------------------
// Adversary r4 (#283): the SUBSET principle at the places round 4 did not reach: the response body schema itself,
// widths below 32 bits, nested arrays, and the request direction of items, signs, allOf properties and enums.
// ---------------------------------------------------------------------------------------------------------------

#[test]
fn adv4_a_nullable_top_level_response_schema_fails() {
    // The 200 body is `$ref: Health`, and Health itself now admits `null`: the client decodes `Health`, not
    // `Option<Health>`. Every field-level schema is checked for nullability; the body schema is not.
    let mut spec = load_spec();
    spec["components"]["schemas"]["Health"]["type"] = json!(["object", "null"]);
    assert!(
        check_op(&spec, TYPES, &op_by_id("health")).is_err(),
        "the Health body may now be null, but the client decodes Health"
    );
}

#[test]
fn adv4_a_top_level_response_schema_that_may_be_a_string_fails() {
    let mut spec = load_spec();
    spec["components"]["schemas"]["Health"]["type"] = json!(["object", "string"]);
    assert!(
        check_op(&spec, TYPES, &op_by_id("health")).is_err(),
        "the Health body may now be a string, but the client decodes an object"
    );
}

#[test]
fn adv4_a_top_level_response_schema_wrapped_in_a_nullable_oneof_fails() {
    // The same drift in the `oneOf [T, null]` shape the real spec uses for nullable fields.
    let mut spec = load_spec();
    let camera = spec["components"]["schemas"]["CameraDto"].clone();
    spec["components"]["schemas"]["CameraDto"] = json!({"oneOf": [camera, {"type": "null"}]});
    assert!(
        check_op(&spec, TYPES, &op_by_id("get_camera")).is_err(),
        "the CameraDto body may now be null, but the client decodes CameraDto"
    );
}

#[test]
fn adv4_the_top_level_drift_is_a_real_runtime_failure() {
    use wardenlens_ui::api::types::Health;
    assert!(serde_json::from_str::<Health>("null").is_err());
    assert!(serde_json::from_str::<Health>(r#""ok""#).is_err());
}

#[test]
fn adv4_a_u8_or_u16_field_over_an_unbounded_int32_property_fails() {
    // The round-4 comment: "the spec must not admit a value an unsigned type of this width cannot hold". int32 with a
    // minimum of 0 admits 300 and 70000; a u8 or u16 cannot decode them. Only a `maximum` that fits could prove it.
    for bits in [8, 16] {
        let r = field_check(
            Kind::Unsigned(bits),
            true,
            json!({"type": "integer", "format": "int32", "minimum": 0}),
            Direction::Response,
        );
        assert!(r.is_err(), "u{bits} over an unbounded int32: {r:?}");
    }
}

#[test]
fn adv4_the_u8_width_drift_is_a_real_runtime_failure() {
    assert!(serde_json::from_str::<u8>("300").is_err());
    assert!(serde_json::from_str::<u16>("70000").is_err());
}

#[test]
fn adv4_a_nested_array_with_a_drifted_inner_item_kind_fails_closed() {
    // `Vec<Vec<String>>` declares `items: Some(Kind::Array)`; the inner item kind is not representable, so the check
    // must refuse rather than pass a spec whose inner items are integers.
    let fields = [Field {
        name: "x",
        kind: Kind::Array,
        required: true,
        reference: None,
        items: Some(Kind::Array),
    }];
    let spec = prop_spec(
        &json!({"type": "array", "items": {"type": "array", "items": {"type": "integer"}}}),
    );
    assert!(check_type(&spec, &[], "T", &fields, Direction::Response).is_err());
    assert!(serde_json::from_str::<Vec<Vec<String>>>("[[1]]").is_err());
}

#[test]
fn adv4_a_request_vec_of_option_over_non_nullable_items_fails() {
    // `Vec<Option<String>>` may send `[null]`; the spec items do not admit null.
    let fields = [Field {
        name: "x",
        kind: Kind::Array,
        required: true,
        reference: None,
        items: Some(Kind::Nullable(&Kind::String)),
    }];
    let spec = prop_spec(&json!({"type": "array", "items": {"type": "string"}}));
    assert!(check_type(&spec, &[], "T", &fields, Direction::Request).is_err());
}

#[test]
fn adv4_a_request_signed_integer_over_a_nonnegative_property_fails() {
    // The query check already refuses this (QueryKind::Integer over a minimum of 0); a body field may send -1 too.
    assert!(
        field_check(
            Kind::Integer,
            true,
            json!({"type": "integer", "format": "int64", "minimum": 0}),
            Direction::Request
        )
        .is_err()
    );
}

#[test]
fn adv4_a_request_free_string_over_an_allof_property_that_a_later_branch_restricts_fails() {
    // allOf: both branches hold, so `x` must be "a". The first branch's free string wins the merge.
    let spec = json!({"components": {"schemas": {"T": {"allOf": [
        {"type": "object", "required": ["x"], "properties": {"x": {"type": "string"}}},
        {"type": "object", "properties": {"x": {"type": "string", "enum": ["a"]}}}
    ]}}}});
    let fields = [Field::new("x", Kind::String, true)];
    assert!(check_type(&spec, &[], "T", &fields, Direction::Request).is_err());
}

#[test]
fn adv4_a_request_enum_beside_a_narrower_outer_enum_fails() {
    // The outer `enum` and the single oneOf branch both hold: only "a" is valid. The branch's enum replaces the outer.
    let schema = json!({"enum": ["a"], "oneOf": [{"type": "string", "enum": ["a", "b"]}]});
    assert!(field_check(Kind::Enum(&["b"]), true, schema, Direction::Request).is_err());
}

#[test]
fn adv4_an_allof_wrapped_ref_must_name_the_nested_type() {
    // As a_direct_ref_must_name_the_nested_type, through `allOf: [$ref]` (the 3.0 way to attach a description).
    let mut spec = nested_spec();
    spec["components"]["schemas"]["Other"] = spec["components"]["schemas"]["Sub"].clone();
    spec["components"]["schemas"]["Parent"]["properties"]["sub"] =
        json!({"allOf": [{"$ref": "#/components/schemas/Other"}]});
    assert!(nested(&spec, NESTED_TYPES).is_err());
}

#[test]
fn adv4_every_api_type_is_registered_once() {
    // The registry is hand-kept; a type missing from it is checked only if something references it.
    let src =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/api/types.rs"))
            .expect("types.rs");
    let declared = src.matches("\napi_type! {").count();
    let names: BTreeSet<&str> = TYPES.iter().map(|t| t.schema).collect();
    assert_eq!(
        names.len(),
        TYPES.len(),
        "a SCHEMA name is registered twice"
    );
    assert_eq!(declared, TYPES.len(), "an api_type! is not in TYPES");
    let enums = src.matches("\napi_enum! {").count();
    assert_eq!(enums, ENUMS.len(), "an api_enum! is not in ENUMS");
}

// ---------------------------------------------------------------------------------------------------------------
// Adversary r5 (#283): real-spec response drifts that must keep failing.
// ---------------------------------------------------------------------------------------------------------------

#[test]
fn adv5_a_u32_over_an_int64_usage_property_fails() {
    // The former `list_recordings` row, which reached `TierDto` only through the name clash fixed in #580: the
    // usage struct is now checked directly.
    let tier = TYPES
        .iter()
        .find(|t| t.schema == "TierDto")
        .expect("TierDto");
    check_type(
        &load_spec(),
        TYPES,
        tier.schema,
        tier.fields,
        Direction::Response,
    )
    .expect("the committed spec passes");
    let mut spec = load_spec();
    spec["components"]["schemas"]["TierDto"]["properties"]["free_percent"]["format"] =
        json!("int64");
    assert!(check_type(&spec, TYPES, tier.schema, tier.fields, Direction::Response).is_err());
}

#[test]
fn adv5_real_spec_response_drifts_all_fail() {
    // Each drift is one edit of the committed spec that makes a real server answer undecodable by the client.
    type Edit = fn(&mut Value);
    let drifts: [(&str, &str, Edit); 9] = [
        ("list_cameras", "items may be null", |s| {
            s["components"]["schemas"]["CameraList"]["properties"]["cameras"]["items"] =
                json!({"oneOf": [{"$ref": "#/components/schemas/CameraDto"}, {"type": "null"}]});
        }),
        ("list_cameras", "the array may be null", |s| {
            s["components"]["schemas"]["CameraList"]["properties"]["cameras"]["type"] =
                json!(["array", "null"]);
        }),
        // #580: the tier of a segment is the `StorageTierDto` enum; a value the client lacks must fail.
        ("list_recordings", "a new storage tier value", |s| {
            s["components"]["schemas"]["StorageTierDto"]["enum"]
                .as_array_mut()
                .expect("array")
                .push(json!("frozen"));
        }),
        (
            "list_recordings",
            "nested $ref with a null sibling type",
            |s| {
                s["components"]["schemas"]["SegmentDto"]["properties"]["tier"]["type"] =
                    json!(["object", "null"]);
            },
        ),
        ("list_recordings", "u64 that may be negative", |s| {
            let p = &mut s["components"]["schemas"]["SegmentDto"]["properties"]["bytes"];
            p.as_object_mut().expect("object").remove("minimum");
        }),
        ("get_camera", "nested required field dropped", |s| {
            s["components"]["schemas"]["ModelDto"]["required"] = json!(["vendor"]);
        }),
        ("get_camera", "a new enum value", |s| {
            s["components"]["schemas"]["ConnectionStateDto"]["enum"]
                .as_array_mut()
                .expect("array")
                .push(json!("paused"));
        }),
        ("health", "a bodiless 204 beside the 200", |s| {
            s["paths"]["/api/v1/health"]["get"]["responses"]["204"] = json!({"description": "x"});
        }),
        (
            "get_camera",
            "a field moved under an unknown keyword",
            |s| {
                s["components"]["schemas"]["StreamsDto"]["properties"]["main"]["const"] =
                    json!("x");
            },
        ),
    ];
    let clean = load_spec();
    for (op, what, edit) in drifts {
        check_op(&clean, TYPES, &op_by_id(op)).expect("the committed spec passes");
        let mut spec = clean.clone();
        edit(&mut spec);
        assert!(check_op(&spec, TYPES, &op_by_id(op)).is_err(), "{what}");
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Adversary r1 (#580): the segment tier is the `StorageTierDto` string enum; the spec drifts of #580 must fail.
// ---------------------------------------------------------------------------------------------------------------

#[test]
fn adv580_segment_tier_drifts_fail() {
    type Edit = fn(&mut Value);
    let drifts: [(&str, Edit); 4] = [
        // The pre-#580 document: the segment tier refers to the usage struct.
        ("tier refers to the usage struct again", |s| {
            s["components"]["schemas"]["SegmentDto"]["properties"]["tier"]["$ref"] =
                json!("#/components/schemas/TierDto");
        }),
        ("the tier may be null", |s| {
            s["components"]["schemas"]["SegmentDto"]["properties"]["tier"]["type"] =
                json!(["string", "null"]);
        }),
        ("the tier is no longer required", |s| {
            let req = s["components"]["schemas"]["SegmentDto"]["required"]
                .as_array_mut()
                .expect("array");
            req.retain(|v| v != "tier");
        }),
        ("a storage tier value renamed", |s| {
            s["components"]["schemas"]["StorageTierDto"]["enum"] = json!(["hot", "cold", "other"]);
        }),
    ];
    let clean = load_spec();
    let op = op_by_id("list_recordings");
    check_op(&clean, TYPES, &op).expect("the committed spec passes");
    for (what, edit) in drifts {
        let mut spec = clean.clone();
        edit(&mut spec);
        assert!(check_op(&spec, TYPES, &op).is_err(), "{what}");
    }
}

#[test]
fn adv580_the_storage_tier_enum_matches_the_spec_exactly() {
    let spec = load_spec();
    let values: Vec<&str> = spec["components"]["schemas"]["StorageTierDto"]["enum"]
        .as_array()
        .expect("enum")
        .iter()
        .map(|v| v.as_str().expect("str"))
        .collect();
    let info = ENUMS
        .iter()
        .find(|e| e.schema == "StorageTierDto")
        .expect("registered");
    assert_eq!(values, info.values);
    // Registered once only.
    assert_eq!(
        ENUMS
            .iter()
            .filter(|e| e.schema == "StorageTierDto")
            .count(),
        1
    );
}

// ---- adversary round 1 for #325: the new `minItems`/`maxItems` and null-in-enum rules ----

/// The item-count refusal for a request must not depend on where the bound is written: a bounded array behind a nullable
/// `oneOf`, an `anyOf` or an `allOf` branch is the same request array with the same bound.
#[test]
fn adv325_item_count_bounds_behind_a_composition_are_refused_for_a_request() {
    const TAGS: &[Field] = &[Field {
        name: "tags",
        kind: Kind::Array,
        required: false,
        reference: None,
        items: Some(Kind::String),
    }];
    let bounded = json!({"type": "array", "items": {"type": "string"}, "maxItems": 3});
    let mut passed = Vec::new();
    for (label, prop) in [
        ("direct", bounded.clone()),
        (
            "oneOf with null",
            json!({"oneOf": [bounded.clone(), {"type": "null"}]}),
        ),
        (
            "anyOf with null",
            json!({"anyOf": [bounded.clone(), {"type": "null"}]}),
        ),
        ("allOf", json!({"allOf": [bounded.clone()]})),
    ] {
        let mut spec = fab_spec();
        spec["components"]["schemas"]["Thing"]["properties"]["tags"] = prop;
        // Only the field under test: nothing else in the request may fail it.
        spec["components"]["schemas"]["Thing"]["required"] = json!([]);
        if check_type(&spec, &[], "Thing", TAGS, Direction::Request).is_ok() {
            passed.push(label);
        }
    }
    assert!(
        passed.is_empty(),
        "a bounded request array passed: {passed:?}"
    );
}

/// `null` among the enum values admits null only where the `type` does too: with `"type": "string"` a null is refused by
/// the schema, so a request that may send null items must still fail.
#[test]
fn adv325_null_in_an_enum_does_not_make_a_string_typed_request_item_nullable() {
    const MODES: &[Field] = &[Field {
        name: "modes",
        kind: Kind::Array,
        required: false,
        reference: None,
        items: Some(Kind::Nullable(&Kind::Enum(&["a"]))),
    }];
    let mut spec = fab_spec();
    spec["components"]["schemas"]["Thing"]["properties"]["modes"] =
        json!({"type": "array", "items": {"type": "string", "enum": [null, "a"]}});
    spec["components"]["schemas"]["Thing"]["required"] = json!([]);
    let r = check_type(&spec, &[], "Thing", MODES, Direction::Request);
    assert!(
        r.is_err(),
        "Vec<Option<_>> may send null, which `type: string` refuses"
    );
}

/// Every way a bound can be written (TEST-9): refused for a request, accepted for a response.
#[test]
fn item_count_bounds_are_refused_for_a_request_however_they_are_written() {
    const TAGS: &[Field] = &[Field {
        name: "tags",
        kind: Kind::Array,
        required: false,
        reference: None,
        items: Some(Kind::String),
    }];
    let bounded = json!({"type": "array", "items": {"type": "string"}, "minItems": 1});
    let rows = [
        ("direct", bounded.clone()),
        ("$ref", json!({"$ref": "#/components/schemas/Bounded"})),
        ("allOf", json!({"allOf": [bounded.clone()]})),
        (
            "oneOf+null",
            json!({"oneOf": [bounded.clone(), {"type": "null"}]}),
        ),
        (
            "anyOf+null",
            json!({"anyOf": [bounded.clone(), {"type": "null"}]}),
        ),
        (
            "allOf of $ref",
            json!({"allOf": [{"$ref": "#/components/schemas/Bounded"}]}),
        ),
    ];
    for (label, prop) in rows {
        let mut spec = fab_spec();
        spec["components"]["schemas"]["Bounded"] = bounded.clone();
        spec["components"]["schemas"]["Thing"]["properties"]["tags"] = prop;
        spec["components"]["schemas"]["Thing"]["required"] = json!([]);
        assert!(
            check_type(&spec, &[], "Thing", TAGS, Direction::Request).is_err(),
            "{label}: a bounded request array passed"
        );
        check_type(&spec, &[], "Thing", TAGS, Direction::Response)
            .unwrap_or_else(|e| panic!("{label}: a response array decodes: {e}"));
    }
}

/// `null` is admitted only when every constraint present admits it: type and enum are tracked separately.
#[test]
fn null_is_admitted_only_when_the_type_and_the_enum_both_admit_it() {
    const MODES: &[Field] = &[Field {
        name: "modes",
        kind: Kind::Array,
        required: false,
        reference: None,
        items: Some(Kind::Nullable(&Kind::Enum(&["a"]))),
    }];
    let rows = [
        // (items schema, the request may send null items)
        (json!({"type": "string", "enum": [null, "a"]}), false),
        (json!({"type": ["string", "null"], "enum": ["a"]}), false),
        (
            json!({"type": ["string", "null"], "enum": [null, "a"]}),
            true,
        ),
        (json!({"type": ["string", "null"]}), true),
        (json!({"type": "string"}), false),
        (
            json!({"oneOf": [{"type": "string", "enum": ["a"]}, {"type": "null"}]}),
            true,
        ),
    ];
    for (items, accepted) in rows {
        let mut spec = fab_spec();
        spec["components"]["schemas"]["Thing"]["properties"]["modes"] =
            json!({"type": "array", "items": items.clone()});
        spec["components"]["schemas"]["Thing"]["required"] = json!([]);
        let r = check_type(&spec, &[], "Thing", MODES, Direction::Request);
        assert_eq!(r.is_ok(), accepted, "items {items}: {r:?}");
    }
}

/// The Recent page keeps copies of two server facts: the event kinds it offers and the widest `to - from` a `kind` filter may
/// have. Both are read from the specification here, so a change of either on the server fails this test.
#[test]
fn the_recent_page_kinds_and_span_are_the_specifications() {
    let spec = load_spec();
    let listed: Vec<&str> = spec
        .pointer("/components/schemas/EventDto/properties/kind/enum")
        .and_then(Value::as_array)
        .expect("EventDto.kind is an enum")
        .iter()
        .map(|v| v.as_str().expect("a string kind"))
        .collect();
    let offered: Vec<&str> = KINDS.iter().map(|(wire, _)| *wire).collect();
    assert_eq!(offered, listed, "recent::KINDS is not EventDto.kind");
    let param = spec
        .pointer("/paths/~1api~1v1~1events/get/parameters")
        .and_then(Value::as_array)
        .and_then(|ps| ps.iter().find(|p| p["name"] == "kind"))
        .expect("list_events has a kind parameter");
    let text = param["description"].as_str().expect("described");
    assert!(
        text.contains(&format!("{MAX_KIND_SPAN_MS} ms")),
        "the kind span is not {MAX_KIND_SPAN_MS} ms in: {text}"
    );
}

// ---- adversary round 2 for #325: null-in-enum must not open a request through a composition ----

/// Before #325 a `null` among the enum values failed closed ("a non-string enum value is not supported"). #325 reads it as
/// "the enum admits null" and settles nullability per schema node, but the compositions still OR the branch's `nullable`
/// into the parent (`allOf`, the single non-null `oneOf`/`anyOf` branch, a `$ref` with sibling keywords). An `allOf` is
/// an intersection, and the outer `type: string` refuses null whatever a branch admits, so a request that may send null
/// items must fail for every row here.
#[test]
fn adv325r2_null_in_an_enum_behind_a_composition_does_not_admit_a_null_request_item() {
    const MODES: &[Field] = &[Field {
        name: "modes",
        kind: Kind::Array,
        required: false,
        reference: None,
        items: Some(Kind::Nullable(&Kind::Enum(&["a"]))),
    }];
    let rows = [
        (
            "type string, allOf enum with null",
            json!({"type": "string", "allOf": [{"enum": [null, "a"]}]}),
        ),
        (
            "enum with null, allOf type string",
            json!({"enum": [null, "a"], "allOf": [{"type": "string"}]}),
        ),
        (
            "type string, oneOf one enum-with-null branch",
            json!({"type": "string", "oneOf": [{"enum": [null, "a"]}]}),
        ),
        (
            "type string, anyOf one enum-with-null branch",
            json!({"type": "string", "anyOf": [{"enum": [null, "a"]}]}),
        ),
        (
            "$ref to an enum with null, sibling type string",
            json!({"$ref": "#/components/schemas/NullableMode", "type": "string"}),
        ),
    ];
    let mut passed = Vec::new();
    for (label, items) in rows {
        let mut spec = fab_spec();
        spec["components"]["schemas"]["NullableMode"] = json!({"enum": [null, "a"]});
        spec["components"]["schemas"]["Thing"]["properties"]["modes"] =
            json!({"type": "array", "items": items});
        spec["components"]["schemas"]["Thing"]["required"] = json!([]);
        if check_type(&spec, &[], "Thing", MODES, Direction::Request).is_ok() {
            passed.push(label);
        }
    }
    assert!(
        passed.is_empty(),
        "a Vec<Option<_>> request passed over items that refuse null: {passed:?}"
    );
}

/// The same rows on main failed closed: the enum `null` was an error. Pin that a bare enum-with-null whose type refuses
/// null is still not nullable when the type comes from a referenced schema and the enum from the referring one.
#[test]
fn adv325r2_a_ref_to_a_string_type_with_a_sibling_enum_with_null_is_not_nullable() {
    const MODES: &[Field] = &[Field {
        name: "modes",
        kind: Kind::Array,
        required: false,
        reference: None,
        items: Some(Kind::Nullable(&Kind::Enum(&["a"]))),
    }];
    let mut spec = fab_spec();
    spec["components"]["schemas"]["Str"] = json!({"type": "string"});
    spec["components"]["schemas"]["Thing"]["properties"]["modes"] = json!({
        "type": "array",
        "items": {"$ref": "#/components/schemas/Str", "enum": [null, "a"]}
    });
    spec["components"]["schemas"]["Thing"]["required"] = json!([]);
    assert!(
        check_type(&spec, &[], "Thing", MODES, Direction::Request).is_err(),
        "`$ref: string` with `enum: [null, a]` refuses null"
    );
}

/// #325 r3: nullability is an AND across a node's own type/enum, its `$ref` target and every composition branch. The
/// adversary rows above cover five shapes; these are the sixth (`$ref` to a type, sibling enum) and the shapes that
/// must stay nullable.
#[test]
fn nullability_is_an_and_across_ref_siblings_and_stays_true_for_honest_shapes() {
    const MODES: &[Field] = &[Field {
        name: "modes",
        kind: Kind::Array,
        required: false,
        reference: None,
        items: Some(Kind::Nullable(&Kind::Enum(&["a"]))),
    }];
    let run = |items: Value| {
        let mut spec = fab_spec();
        spec["components"]["schemas"]["NullableMode"] =
            json!({"type": ["string", "null"], "enum": [null, "a"]});
        spec["components"]["schemas"]["Str"] = json!({"type": "string"});
        spec["components"]["schemas"]["Thing"]["properties"]["modes"] =
            json!({"type": "array", "items": items});
        spec["components"]["schemas"]["Thing"]["required"] = json!([]);
        check_type(&spec, &[], "Thing", MODES, Direction::Request).is_ok()
    };
    assert!(!run(
        json!({"$ref": "#/components/schemas/Str", "enum": [null, "a"]})
    ));
    for (label, items) in [
        (
            "ref to a nullable string enum",
            json!({"$ref": "#/components/schemas/NullableMode"}),
        ),
        (
            "type array with null and enum with null",
            json!({"type": ["string", "null"], "enum": [null, "a"]}),
        ),
        (
            "allOf of a nullable string enum",
            json!({"allOf": [{"type": ["string", "null"], "enum": [null, "a"]}]}),
        ),
        (
            "oneOf enum branch plus null branch",
            json!({"oneOf": [{"type": "string", "enum": ["a"]}, {"type": "null"}]}),
        ),
        (
            "oneOf a ref to a nullable string enum",
            json!({"oneOf": [{"$ref": "#/components/schemas/NullableMode"}]}),
        ),
    ] {
        assert!(run(items), "{label} admits null and must pass");
    }
}

/// #325 r3: the six shapes where one part admits null and another refuses it. A request may send null only if every part
/// admits it (refused); a response must decode null if any part admits it (a `Vec<T>` over them fails with "may be
/// null"). A mutant using one rule for both directions fails one of the two halves.
#[test]
fn nullability_is_and_for_a_request_and_or_for_a_response_over_the_six_mixed_shapes() {
    const OPT: &[Field] = &[Field {
        name: "modes",
        kind: Kind::Array,
        required: false,
        reference: None,
        items: Some(Kind::Nullable(&Kind::Enum(&["a"]))),
    }];
    const PLAIN: &[Field] = &[Field {
        name: "modes",
        kind: Kind::Array,
        required: false,
        reference: None,
        items: Some(Kind::Enum(&["a"])),
    }];
    let rows = [
        (
            "type, allOf null enum",
            json!({"type": "string", "allOf": [{"enum": [null, "a"]}]}),
        ),
        (
            "null enum, allOf type",
            json!({"enum": [null, "a"], "allOf": [{"type": "string"}]}),
        ),
        (
            "type, oneOf null enum",
            json!({"type": "string", "oneOf": [{"enum": [null, "a"]}]}),
        ),
        (
            "type, anyOf null enum",
            json!({"type": "string", "anyOf": [{"enum": [null, "a"]}]}),
        ),
        (
            "ref null enum, type",
            json!({"$ref": "#/components/schemas/NullableMode", "type": "string"}),
        ),
        (
            "ref type, null enum",
            json!({"$ref": "#/components/schemas/Str", "enum": [null, "a"]}),
        ),
    ];
    for (label, items) in rows {
        let mut spec = fab_spec();
        spec["components"]["schemas"]["NullableMode"] = json!({"enum": [null, "a"]});
        spec["components"]["schemas"]["Str"] = json!({"type": "string"});
        spec["components"]["schemas"]["Thing"]["properties"]["modes"] =
            json!({"type": "array", "items": items});
        spec["components"]["schemas"]["Thing"]["required"] = json!([]);
        assert!(
            check_type(&spec, &[], "Thing", OPT, Direction::Request).is_err(),
            "{label}: a request may not send null"
        );
        let err = check_type(&spec, &[], "Thing", PLAIN, Direction::Response).expect_err(label);
        assert!(
            err.contains("may be null"),
            "{label}: a response must decode null: {err}"
        );
    }
}

// ---- adversary round 3 for #325: request nullability through compositions ----

/// A request that may send null items must fail where an outer constraint refuses null although a part admits it: a
/// `type: string` over an `allOf` of a nullable `oneOf`, an `allOf` of `type: string` and a nullable `anyOf`, and a `$ref`
/// to a nullable string enum with a sibling enum that lacks null.
#[test]
fn adv325r3_request_null_is_refused_where_an_outer_constraint_refuses_it() {
    const MODES: &[Field] = &[Field {
        name: "modes",
        kind: Kind::Array,
        required: false,
        reference: None,
        items: Some(Kind::Nullable(&Kind::Enum(&["a"]))),
    }];
    let rows = [
        (
            "type string, allOf of a nullable oneOf",
            json!({"type": "string", "allOf": [{"oneOf": [{"enum": ["a"]}, {"type": "null"}]}]}),
        ),
        (
            "allOf type string, allOf nullable anyOf",
            json!({"allOf": [{"type": "string"}, {"anyOf": [{"enum": ["a"]}, {"type": "null"}]}]}),
        ),
        (
            "ref to a nullable string enum, sibling enum without null",
            json!({"$ref": "#/components/schemas/NullableMode", "enum": ["a"]}),
        ),
    ];
    let mut passed = Vec::new();
    for (label, items) in rows {
        let mut spec = fab_spec();
        spec["components"]["schemas"]["NullableMode"] =
            json!({"type": ["string", "null"], "enum": [null, "a"]});
        spec["components"]["schemas"]["Thing"]["properties"]["modes"] =
            json!({"type": "array", "items": items});
        spec["components"]["schemas"]["Thing"]["required"] = json!([]);
        if check_type(&spec, &[], "Thing", MODES, Direction::Request).is_ok() {
            passed.push(label);
        }
    }
    assert!(
        passed.is_empty(),
        "a Vec<Option<_>> request passed over items that refuse null: {passed:?}"
    );
}

/// #823: the verdicts and the reasons this page reads are those of the specification, each one other than "not judged".
#[test]
fn the_verdicts_and_reasons_the_ui_reads_are_the_specifications() {
    use wardenlens_ui::api::types::EventDto;
    use wardenlens_ui::verdict::{FilterReason, Verdict};
    let spec = load_spec();
    let listed = |field: &str| -> Vec<String> {
        spec.pointer(&format!(
            "/components/schemas/EventDto/properties/{field}/enum"
        ))
        .and_then(Value::as_array)
        .expect("an enum")
        .iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect()
    };
    let reasons = listed("filter_reason");
    let known: Vec<&str> = FilterReason::ALL.iter().map(|(wire, _)| *wire).collect();
    assert_eq!(known, reasons);
    for verdict in listed("verdict") {
        let event: EventDto = serde_json::from_value(json!({
            "id": 1, "camera": "cam-1", "kind": "motion", "sources": ["onvif"], "started_at": 1,
            "ended_at": null, "end_reason": null, "truncated": false,
            "verdict": verdict, "filter_reason": reasons.first(),
        }))
        .expect("an event");
        assert_eq!(
            Verdict::of(&event) == Verdict::None,
            verdict == "none",
            "{verdict}"
        );
    }
}

/// The union of one-key objects (`UserChangeRequest`): one optional field for each branch, each of the branch's kind.
#[test]
fn a_union_of_one_key_objects_takes_one_optional_field_for_each_key() {
    let branch = |key: &str, kind: &str| json!({ "type": "object", "properties": { key: { "type": kind } }, "required": [key] });
    let spec = |branches: Value| json!({ "components": { "schemas": { "T": { "description": "d", "oneOf": branches } } } });
    let field = |name, kind, required| Field::new(name, kind, required);
    let good = spec(json!([branch("a", "string"), branch("b", "boolean")]));
    let both = [
        field("a", Kind::String, false),
        field("b", Kind::Boolean, false),
    ];
    let request =
        |spec: &Value, fields: &[Field]| check_type(spec, &[], "T", fields, Direction::Request);
    assert_eq!(request(&good, &both), Ok(()));
    // Only what a client builds: an answer of this shape stays unsupported.
    assert!(check_type(&good, &[], "T", &both, Direction::Response).is_err());
    for (fields, why) in [
        (vec![both[0]], "the client has"),
        (
            vec![both[0], both[1], field("c", Kind::String, false)],
            "the client has",
        ),
        (
            vec![both[0], field("b", Kind::Boolean, true)],
            "is always sent",
        ),
        (
            vec![both[0], field("b", Kind::String, false)],
            "does not fit",
        ),
    ] {
        let error = request(&good, &fields).unwrap_err();
        assert!(error.contains(why), "{error}");
    }
    let mut loose = branch("b", "boolean");
    loose["required"] = json!([]);
    let mut two = branch("b", "boolean");
    two["properties"]["c"] = json!({ "type": "string" });
    let mut closed = branch("b", "boolean");
    closed["additionalProperties"] = json!(false);
    for other in [
        loose,
        two,
        closed,
        json!({ "type": "string" }),
        json!({ "type": "null" }),
    ] {
        let spec = spec(json!([branch("a", "string"), other]));
        assert!(request(&spec, &both).is_err(), "{spec}");
    }
    let twice = spec(json!([branch("a", "string"), branch("a", "string")]));
    assert!(request(&twice, &both[..1]).is_err());
}

// ---------------------------------------------------------------------------------------------------------------
// The cells of the motion mask (#912): the one nested array that is known, a pair of numbers.
// ---------------------------------------------------------------------------------------------------------------

#[test]
fn a_pair_is_an_array_of_exactly_two_unsigned_numbers_in_both_directions() {
    let fields = [Field {
        name: "x",
        kind: Kind::Array,
        required: true,
        reference: None,
        items: Some(Kind::PairOfUnsigned),
    }];
    let number = json!({"type": "integer", "format": "int32", "minimum": 0});
    let pair = |change: Value| {
        let mut pair = json!({"type": "array", "items": number, "minItems": 2, "maxItems": 2});
        for (key, value) in change.as_object().expect("an object") {
            pair[key] = value.clone();
        }
        prop_spec(&json!({"type": "array", "items": pair}))
    };
    let both = [Direction::Response, Direction::Request];
    for dir in both {
        check_type(&pair(json!({})), &[], "T", &fields, dir).expect("the pair");
        for drift in [
            json!({"minItems": 1}),
            json!({"maxItems": 3}),
            json!({"minItems": 3, "maxItems": 3}),
            json!({"type": ["array", "null"]}),
            json!({"type": "object"}),
            json!({"items": {"type": "string"}}),
            json!({"items": {"type": ["integer", "null"], "format": "int32", "minimum": 0}}),
        ] {
            assert!(
                check_type(&pair(drift.clone()), &[], "T", &fields, dir).is_err(),
                "{drift} {dir:?}"
            );
        }
        for unbounded in [json!({"type": "array", "items": number}), number.clone()] {
            let spec = prop_spec(&json!({"type": "array", "items": unbounded}));
            assert!(check_type(&spec, &[], "T", &fields, dir).is_err());
        }
        // Not as the kind of a field itself.
        let field = [Field::new("x", Kind::PairOfUnsigned, true)];
        let spec = prop_spec(&json!({"type": "array", "items": number}));
        assert!(check_type(&spec, &[], "T", &field, dir).is_err());
    }
    let signed = json!({"items": {"type": "integer", "format": "int32"}});
    assert!(check_type(&pair(signed), &[], "T", &fields, Direction::Response).is_err());
}
