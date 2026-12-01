//! The R1 contract test (ADR 0010 section 7): every operation and every type of the UI client is checked against
//! `docs/openapi.json`. The checks fail closed: an unresolvable `$ref` or a schema keyword the resolver does not
//! understand is an error, never a pass. The fabricated-input tests at the end make every check fail on purpose
//! (TEST-8), so a check that silently stopped checking would be noticed.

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
use wardenlens_ui::api::types::{ENUMS, Field, Kind, TYPES, TypeInfo};

type Res<T = ()> = Result<T, String>;

#[derive(Clone, Copy, PartialEq, Eq)]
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
    nullable: bool,
    props: BTreeMap<String, Value>,
    required: BTreeSet<String>,
    enums: Option<BTreeSet<String>>,
    items: Option<Value>,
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
    if let Some(items) = obj.get("items") {
        out.items = Some(items.clone());
    }
    match obj.get("type") {
        None => {}
        Some(Value::String(t)) => {
            if t == "null" {
                out.nullable = true;
            } else {
                out.kinds.insert(t.clone());
            }
        }
        Some(Value::Array(ts)) => {
            for t in ts {
                match t.as_str() {
                    Some("null") => out.nullable = true,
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
        for v in e.as_array().ok_or("`enum` is not an array")? {
            set.insert(
                v.as_str()
                    .ok_or("a non-string enum value is not supported")?
                    .to_owned(),
            );
        }
        out.enums = Some(set);
    }
    if let Some(all) = obj.get("allOf") {
        for branch in all.as_array().ok_or("`allOf` is not an array")? {
            let b = resolve(spec, branch, depth + 1)?;
            out.kinds.extend(b.kinds);
            out.nullable |= b.nullable;
            for (k, v) in b.props {
                out.props.entry(k).or_insert(v);
            }
            out.required.extend(b.required);
            if out.items.is_none() {
                out.items = b.items;
            }
            if let Some(e) = b.enums {
                out.enums.get_or_insert_with(BTreeSet::new).extend(e);
            }
        }
    }
    for key in ["oneOf", "anyOf"] {
        if let Some(any) = obj.get(key) {
            let mut required: Option<BTreeSet<String>> = None;
            for branch in any.as_array().ok_or("`oneOf`/`anyOf` is not an array")? {
                let b = resolve(spec, branch, depth + 1)?;
                out.nullable |= b.nullable;
                if b.kinds.is_empty() {
                    continue; // the `null` branch
                }
                out.kinds.extend(b.kinds);
                if out.items.is_none() {
                    out.items = b.items;
                }
                for (k, v) in b.props {
                    out.props.entry(k).or_insert(v);
                }
                required = Some(match required {
                    None => b.required,
                    Some(r) => r.intersection(&b.required).cloned().collect(),
                });
                if let Some(e) = b.enums {
                    out.enums.get_or_insert_with(BTreeSet::new).extend(e);
                }
            }
            out.required.extend(required.unwrap_or_default());
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------------------------
// Checks
// ---------------------------------------------------------------------------------------------------------------

fn kind_ok(kind: Kind, p: &Resolved, dir: Direction) -> Res {
    let has = |t: &str| p.kinds.contains(t);
    let ok = match kind {
        Kind::String => has("string") && (dir == Direction::Response || p.enums.is_none()),
        Kind::Integer => has("integer"),
        Kind::Number => has("number") || has("integer"),
        Kind::Boolean => has("boolean"),
        Kind::Array => has("array"),
        Kind::Object => has("object"),
        Kind::Enum(values) => {
            let client: BTreeSet<String> = values.iter().map(|s| (*s).to_owned()).collect();
            if !has("string") {
                false
            } else if let Some(spec) = &p.enums {
                match dir {
                    Direction::Response => {
                        if let Some(missing) = spec.difference(&client).next() {
                            return Err(format!(
                                "the client enum does not accept the spec value {missing:?}"
                            ));
                        }
                    }
                    Direction::Request => {
                        if let Some(extra) = client.difference(spec).next() {
                            return Err(format!(
                                "the client enum may send {extra:?}, which the spec does not list"
                            ));
                        }
                    }
                }
                true
            } else {
                return Err(
                    "the client declares an enum but the spec property is a free string".into(),
                );
            }
        }
    };
    if ok {
        Ok(())
    } else {
        Err(format!(
            "kind {kind:?} does not fit the spec kinds {:?}",
            p.kinds
        ))
    }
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
    let r = resolve(spec, schema, 0)?;
    check_fields(spec, types, name, fields, &r, dir, 0)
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
        // Nested: the item schema of an array, or the object schema itself.
        let nested = if let Some(item_kind) = f.items {
            let it = p
                .items
                .as_ref()
                .ok_or_else(|| format!("{name}.{}: the spec array has no `items`", f.name))?;
            let ir = resolve(spec, it, 0).map_err(|e| format!("{name}.{} items: {e}", f.name))?;
            kind_ok(item_kind, &ir, dir).map_err(|e| format!("{name}.{} items: {e}", f.name))?;
            ir
        } else {
            p.clone()
        };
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
            if !fields.iter().any(|f| f.name == req) {
                return Err(format!(
                    "{name}: the spec requires {req:?}, which the client type lacks"
                ));
            }
        }
    }
    Ok(())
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

fn query_kind_name(k: QueryKind) -> &'static str {
    match k {
        QueryKind::String => "string",
        QueryKind::Integer => "integer",
        QueryKind::Boolean => "boolean",
    }
}

fn check_op(spec: &Value, types: &[TypeInfo], op: &Op) -> Res {
    let method = match op.kind {
        OpKind::Http(m) => m,
        OpKind::Ws => Method::Get,
    };
    let item = spec
        .pointer("/paths")
        .and_then(|p| p.get(op.path))
        .ok_or_else(|| format!("{}: path {} is not in the spec", op.id, op.path))?;
    let operation = item.get(method.as_str().to_lowercase()).ok_or_else(|| {
        format!(
            "{}: {} {} is not in the spec",
            op.id,
            method.as_str(),
            op.path
        )
    })?;
    if matches!(op.kind, OpKind::Ws) {
        if !op.path.starts_with("/api/v1/") {
            return Err(format!("{}: a Ws path must start with /api/v1/", op.id));
        }
        return Err(format!(
            "{}: Ws operations need a declared message schema file (check 7), not supported yet",
            op.id
        ));
    }

    let params = declared_params(item, operation)?;
    let template = template_names(op.path);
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
        if !r.kinds.contains(query_kind_name(q.kind)) {
            return Err(format!(
                "{}: query {} is {:?} in the client but {:?} in the spec",
                op.id, q.name, q.kind, r.kinds
            ));
        }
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
    let success: Vec<&String> = responses.keys().filter(|k| k.starts_with('2')).collect();
    let code = if success.iter().any(|k| k.as_str() == "200") {
        "200"
    } else if let [only] = success.as_slice() {
        only.as_str()
    } else {
        return Err(format!("{}: no single success response in the spec", op.id));
    };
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
        check_type(&spec, TYPES, t.schema, t.fields, Direction::Response)
            .unwrap_or_else(|e| panic!("{e}"));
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
                o.path,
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
                    "size": {"type": "integer"},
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
    path: "/api/v1/things/{id}",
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
    path: "/api/v1/things/{id}",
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
        path: "/api/v1/nope/{id}",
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
        {"type": "object", "required": ["id"], "properties": {"id": {"type": "string"}, "size": {"type": "integer"}}},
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
        path: "/other",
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
        path: "/api/v1/fabricated",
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
        "type": "object", "required": ["x"], "properties": {"x": {"type": spec_type}}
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
fn oneof_required_is_the_intersection_of_the_branches() {
    let branch = |required: Value| {
        json!({"type": "object", "required": required, "properties": {
            "id": {"type": "string"}, "size": {"type": "integer"},
            "note": {"type": ["string", "null"]}, "mode": {"$ref": "#/components/schemas/Mode"}}})
    };
    let mut spec = fab_spec();
    // `id` is required in both branches: the non-Option client field passes.
    spec["components"]["schemas"]["Thing"] = json!({"oneOf": [branch(json!(["id", "size", "mode"])), branch(json!(["id", "size", "mode"]))]});
    check_op(&spec, FAB_TYPES, &GOOD_GET).expect("required in every branch");
    // `id` is required in only one branch: it is not required, so the client may not treat it as always present.
    spec["components"]["schemas"]["Thing"] =
        json!({"oneOf": [branch(json!(["id", "size", "mode"])), branch(json!(["size", "mode"]))]});
    expect_fail(
        &spec,
        FAB_TYPES,
        &GOOD_GET,
        "Thing.id is required in the client but optional",
    );
    // The same with anyOf.
    spec["components"]["schemas"]["Thing"] =
        json!({"anyOf": [branch(json!(["id", "size", "mode"])), branch(json!(["size", "mode"]))]});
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
        "Sub": {"type": "object", "required": ["n"], "properties": {"n": {"type": "integer"}}}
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
    spec["components"]["schemas"]["Sub"]["properties"]["n"] = json!({"type": ["integer", "null"]});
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
