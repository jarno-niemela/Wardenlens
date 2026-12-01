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

fn check_type(spec: &Value, name: &str, fields: &[Field], dir: Direction) -> Res {
    let schema = spec
        .pointer(&format!("/components/schemas/{name}"))
        .ok_or_else(|| format!("schema {name} is not in the spec"))?;
    let r = resolve(spec, schema, 0)?;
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
            check_type(spec, name, t.fields, Direction::Request)?;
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
            check_type(spec, name, t.fields, Direction::Response)?;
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
        check_type(&spec, t.schema, t.fields, Direction::Response)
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
    Field {
        name: "id",
        kind: Kind::String,
        required: true,
    },
    Field {
        name: "size",
        kind: Kind::Integer,
        required: true,
    },
    Field {
        name: "note",
        kind: Kind::String,
        required: false,
    },
    Field {
        name: "mode",
        kind: Kind::Enum(&["a", "b"]),
        required: true,
    },
];
const NEW_THING_FIELDS: &[Field] = &[
    Field {
        name: "name",
        kind: Kind::String,
        required: true,
    },
    Field {
        name: "mode",
        kind: Kind::Enum(&["a"]),
        required: false,
    },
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
    const F: &[Field] = &[Field {
        name: "ghost",
        kind: Kind::String,
        required: false,
    }];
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
        Field {
            name: "name",
            kind: Kind::String,
            required: true,
        },
        Field {
            name: "ghost",
            kind: Kind::String,
            required: false,
        },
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
    const F: &[Field] = &[Field {
        name: "mode",
        kind: Kind::Enum(&["a"]),
        required: false,
    }];
    expect_fail(
        &fab_spec(),
        &with_types("NewThing", F),
        &GOOD_POST,
        "the spec requires \"name\"",
    );
}

#[test]
fn a_field_of_the_wrong_kind_fails() {
    const F: &[Field] = &[Field {
        name: "size",
        kind: Kind::String,
        required: true,
    }];
    expect_fail(
        &fab_spec(),
        &with_types("Thing", F),
        &GOOD_GET,
        "Thing.size",
    );
}

#[test]
fn a_non_nullable_field_over_a_nullable_spec_property_fails() {
    const F: &[Field] = &[Field {
        name: "note",
        kind: Kind::String,
        required: true,
    }];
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
    const F: &[Field] = &[Field {
        name: "note",
        kind: Kind::String,
        required: true,
    }];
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
    const F: &[Field] = &[Field {
        name: "note",
        kind: Kind::Enum(&["a", "b"]),
        required: true,
    }];
    expect_fail(
        &spec,
        &with_types("Thing", F),
        &GOOD_GET,
        "nullable in the spec",
    );
    const OPT: &[Field] = &[Field {
        name: "note",
        kind: Kind::Enum(&["a", "b"]),
        required: false,
    }];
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
    const NARROW: &[Field] = &[Field {
        name: "mode",
        kind: Kind::Enum(&["a"]),
        required: true,
    }];
    expect_fail(
        &fab_spec(),
        &with_types("Thing", NARROW),
        &GOOD_GET,
        "does not accept the spec value",
    );
    // Request: the client may send "z", which the spec does not list.
    const WIDE: &[Field] = &[
        Field {
            name: "name",
            kind: Kind::String,
            required: true,
        },
        Field {
            name: "mode",
            kind: Kind::Enum(&["a", "z"]),
            required: false,
        },
    ];
    expect_fail(
        &fab_spec(),
        &with_types("NewThing", WIDE),
        &GOOD_POST,
        "which the spec does not list",
    );
    // A response enum may be a subset in the spec's favour only if it covers all: a superset passes.
    const SUPER: &[Field] = &[Field {
        name: "mode",
        kind: Kind::Enum(&["a", "b", "c"]),
        required: true,
    }];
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
