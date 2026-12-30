//! The schema a lane script gives for the `data` of a session's result (`schema=`): whether it
//! is well-formed, whether a value fits it, and a made-up value that does. Pure functions.
//!
//! A schema is an object with the keys [`KEYS`] only, a small part of JSON Schema. A property it
//! does not name is allowed. The helper refuses the same schemas (`python/lanefactory.py`).

use serde_json::{Map, Number, Value, json};

/// The keys a schema may have.
pub const KEYS: [&str; 5] = ["type", "required", "properties", "items", "enum"];
/// The names `type` may have.
pub const TYPES: [&str; 7] = ["object", "array", "string", "number", "integer", "boolean", "null"];
/// The most bytes of a schema as compact JSON: it goes into the brief uncut.
pub const SCHEMA_MAX: usize = 8_000;
/// How deep the JSON of a schema may be nested.
pub const DEPTH_MAX: usize = 60;
/// The most characters of an `enum` a misfit shows.
const SHOWN_MAX: usize = 200;

/// Why `schema` is malformed, if it is.
pub fn problem(schema: &Value) -> Option<String> {
    if too_deep(schema, 0) {
        return Some("schema is nested too deeply".into());
    }
    if let Some(m) = part_problem(schema) {
        return Some(m);
    }
    if schema.get("type") != Some(&json!("object")) {
        return Some("the root of a schema needs 'type': 'object'; a list is a property of it".into());
    }
    let size = schema.to_string().len();
    (size > SCHEMA_MAX).then(|| format!("the schema has {size} bytes as JSON, more than the limit of {SCHEMA_MAX}"))
}

fn too_deep(v: &Value, depth: usize) -> bool {
    depth > DEPTH_MAX
        || match v {
            Value::Array(items) => items.iter().any(|v| too_deep(v, depth + 1)),
            Value::Object(m) => m.values().any(|v| too_deep(v, depth + 1)),
            _ => false,
        }
}

fn part_problem(schema: &Value) -> Option<String> {
    let Value::Object(s) = schema else { return Some(format!("a schema must be an object, not {}", type_of(schema))) };
    if let Some(key) = s.keys().find(|k| !KEYS.contains(&k.as_str())) {
        return Some(format!("unknown schema key '{key}' (known: {})", KEYS.join(", ")));
    }
    if let Some(t) = s.get("type").filter(|t| !t.as_str().is_some_and(|t| TYPES.contains(&t))) {
        return Some(format!("unknown schema type {t} (known: {})", TYPES.join(", ")));
    }
    if s.get("required").is_some_and(|r| !r.as_array().is_some_and(|names| names.iter().all(Value::is_string))) {
        return Some("the schema key 'required' must be a list of texts".into());
    }
    if s.get("enum").is_some_and(|e| e.as_array().is_none_or(Vec::is_empty)) {
        return Some("the schema key 'enum' must be a list with at least one entry".into());
    }
    let properties = match s.get("properties") {
        None => None,
        Some(Value::Object(p)) => Some(p),
        Some(_) => return Some("the schema key 'properties' must be an object".into()),
    };
    properties.into_iter().flat_map(Map::values).chain(s.get("items")).find_map(part_problem)
}

/// The type of a value; a whole number written without a fraction is an `integer`.
fn type_of(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_f64() => "number",
        Value::Number(_) => "integer",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Whether two values are the same, numbers by their value: `1` is `1.0`.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x == y || same_number(x, y),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(a, b)| same(a, b)),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, a)| y.get(k).is_some_and(|b| same(a, b))),
        _ => a == b,
    }
}

/// Whether a whole number and one written with a fraction are equal. A float is only compared as
/// the whole number it is, so that a large one does not equal its neighbours.
fn same_number(x: &Number, y: &Number) -> bool {
    let whole = |n: &Number| -> Option<i128> {
        let int = n.as_i64().map(i128::from).or(n.as_u64().map(i128::from));
        int.or_else(|| n.as_f64().filter(|f| f.fract() == 0.0 && f.abs() < 1e30).map(|f| f as i128))
    };
    whole(x).is_some() && whole(x) == whole(y)
}

/// Where `value`, called `at`, does not fit the well-formed `schema`, each with its path, such as
/// `data.parts[1].name`; empty when it fits. The search ends with one more than `max`, which says
/// that there are more.
pub fn misfits(schema: &Value, value: &Value, at: &str, max: usize) -> Vec<String> {
    let mut out = vec![];
    collect(schema, value, at, max.saturating_add(1), &mut out);
    out
}

/// Adds misfits to `out` until it has `most`.
fn collect(schema: &Value, value: &Value, at: &str, most: usize, out: &mut Vec<String>) {
    if out.len() >= most {
        return;
    }
    let got = type_of(value);
    if let Some(want) = schema.get("type").and_then(Value::as_str)
        && want != got
        && (want, got) != ("number", "integer")
    {
        out.push(format!("`{at}` must be of type {want}, not {got}"));
        return;
    }
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array)
        && !allowed.iter().any(|a| same(a, value))
    {
        let all = json!(allowed).to_string();
        let shown: String = all.chars().take(SHOWN_MAX).collect();
        let more = if shown.len() < all.len() { "…" } else { "" };
        out.push(format!("`{at}` must be one of {shown}{more}"));
    }
    match value {
        Value::Object(fields) => {
            for name in schema.get("required").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
                if out.len() >= most {
                    return;
                }
                if !fields.contains_key(name) {
                    out.push(format!("`{at}.{name}` is missing"));
                }
            }
            for (name, part) in schema.get("properties").and_then(Value::as_object).into_iter().flatten() {
                if out.len() >= most {
                    return;
                }
                if let Some(v) = fields.get(name) {
                    collect(part, v, &format!("{at}.{name}"), most, out);
                }
            }
        }
        Value::Array(items) => {
            for (part, (i, v)) in schema.get("items").into_iter().flat_map(|part| items.iter().enumerate().map(move |x| (part, x))) {
                if out.len() >= most {
                    return;
                }
                collect(part, v, &format!("{at}[{i}]"), most, out);
            }
        }
        _ => {}
    }
}

/// A made-up value that fits the well-formed `schema`, for a dry run: every property it names, one
/// entry in every list. An `enum` without an entry that fits the rest gives its first one.
pub fn made_up(schema: &Value) -> Value {
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array) {
        return allowed.iter().find(|v| misfits(schema, v, "", 0).is_empty()).or(allowed.first()).cloned().unwrap_or(Value::Null);
    }
    let object = || {
        let required = schema.get("required").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
        let mut fields: Map<String, Value> = required.map(|name| (name.to_string(), json!("made-up"))).collect();
        let named = schema.get("properties").and_then(Value::as_object).into_iter().flatten();
        fields.extend(named.map(|(name, part)| (name.clone(), made_up(part))));
        Value::Object(fields)
    };
    match schema.get("type").and_then(Value::as_str) {
        Some("object") => object(),
        Some("array") => schema.get("items").map_or(json!([]), |part| json!([made_up(part)])),
        Some("number" | "integer") => json!(1),
        Some("boolean") => json!(true),
        Some("null") => Value::Null,
        None if schema.get("properties").is_some() || schema.get("required").is_some() => object(),
        _ => json!("made-up"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts() -> Value {
        json!({"type": "object", "required": ["parts"], "properties": {
            "parts": {"type": "array", "items": {"type": "object", "required": ["name"], "properties": {
                "name": {"type": "string"}, "size": {"type": "integer"}, "risk": {"enum": ["low", "high"]}}}},
            "share": {"type": "number"}, "last": {"type": "boolean"}, "none": {"type": "null"}, "any": {}}})
    }

    /// `depth` levels of JSON, all well-formed but for that.
    fn nested(depth: usize) -> Value {
        let mut s = json!({"type": "object"});
        for _ in 0..(depth - 1) / 2 {
            s = json!({"type": "object", "properties": {"a": s}});
        }
        s
    }

    #[test]
    fn a_malformed_schema_says_what_is_wrong() {
        assert_eq!(problem(&parts()), None);
        assert_eq!(problem(&json!({"type": "object"})), None);
        let of = |part: Value| json!({"type": "object", "properties": {"a": {"type": "array", "items": part}}});
        let cases = [
            (json!([]), "a schema must be an object, not array"),
            (json!({}), "the root of a schema needs 'type': 'object'"),
            (json!({"type": "array", "items": {}}), "the root of a schema needs 'type': 'object'"),
            (json!({"enum": [{}]}), "the root of a schema needs 'type': 'object'"),
            (of(json!("string")), "a schema must be an object, not string"),
            (of(json!({"maxItems": 3})), "unknown schema key 'maxItems' (known: type, required, properties, items, enum)"),
            (of(json!({"type": "text"})), "unknown schema type \"text\" (known: object, "),
            (of(json!({"type": ["string", "null"]})), "unknown schema type [\"string\",\"null\"]"),
            (of(json!({"required": "a"})), "the schema key 'required' must be a list of texts"),
            (of(json!({"required": [1]})), "the schema key 'required' must be a list of texts"),
            (of(json!({"enum": []})), "the schema key 'enum' must be a list with at least one entry"),
            (of(json!({"enum": "a"})), "the schema key 'enum' must be a list with at least one entry"),
            (of(json!({"properties": []})), "the schema key 'properties' must be an object"),
            (nested(DEPTH_MAX + 3), "schema is nested too deeply"),
            (json!({"type": "object", "required": ["é".repeat(SCHEMA_MAX / 2)]}), "the schema has 8033 bytes as JSON, more than the limit of 8000"),
        ];
        for (schema, why) in cases {
            let got = problem(&schema).unwrap_or_else(|| panic!("{schema} is well-formed"));
            assert!(got.starts_with(why), "{schema}: {got}");
        }
        assert_eq!(problem(&nested(DEPTH_MAX - 1)), None);
    }

    #[test]
    fn a_misfit_has_its_path() {
        let of = |data: Value| misfits(&parts(), &data, "data", 99);
        let good = json!({"parts": [{"name": "a", "size": 2, "risk": "low", "more": 1}, {"name": "b"}], "share": 1, "last": false, "none": null, "any": [1]});
        assert_eq!(of(good), Vec::<String>::new());
        assert_eq!(of(json!({"parts": [], "share": 0.5})), Vec::<String>::new());
        assert_eq!(of(json!([])), ["`data` must be of type object, not array"]);
        assert_eq!(of(json!({})), ["`data.parts` is missing"]);
        assert_eq!(of(json!({"parts": {"name": "a"}})), ["`data.parts` must be of type array, not object"]);
        assert_eq!(
            of(json!({"parts": [{"name": "a"}, {"size": 1.0}, {"name": null, "risk": "none"}], "share": "1", "last": 0, "none": false})),
            [
                "`data.last` must be of type boolean, not integer",
                "`data.none` must be of type null, not boolean",
                "`data.parts[1].name` is missing",
                "`data.parts[1].size` must be of type integer, not number",
                "`data.parts[2].name` must be of type string, not null",
                "`data.parts[2].risk` must be one of [\"low\",\"high\"]",
                "`data.share` must be of type number, not string",
            ]
        );
        let long = misfits(&json!({"enum": ["é".repeat(500)]}), &json!(1), "data.x", 99);
        assert!(long[0].ends_with("é…") && long[0].chars().count() < 250, "{long:?}");
    }

    #[test]
    fn an_enum_compares_numbers_by_their_value() {
        let fits = |allowed: Value, value: Value| misfits(&json!({"enum": allowed}), &value, "data", 0).is_empty();
        assert!(fits(json!([1, 2]), json!(1.0)) && fits(json!([1.0]), json!(1)) && fits(json!([0.5]), json!(0.5)));
        assert!(fits(json!([{"a": [1]}]), json!({"a": [1.0]})), "also inside a list and an object");
        assert!(!fits(json!([1, "1", true]), json!(1.5)) && !fits(json!([1]), json!("1")) && !fits(json!([1]), json!(true)));
        assert!(!fits(json!([{"a": 1}]), json!({"a": 1, "b": 1})) && !fits(json!([[1]]), json!([1, 1])));
        // Neighbours of a large number are other numbers.
        assert!(!fits(json!([9007199254740993u64]), json!(9007199254740992.0)) && fits(json!([9007199254740992u64]), json!(9007199254740992.0)));
        assert!(fits(json!([1e300]), json!(1e300)) && !fits(json!([1e300]), json!(1e299)));
    }

    #[test]
    fn the_search_for_misfits_ends_after_one_more_than_asked_for() {
        let schema = json!({"type": "object", "required": ["a", "b", "c"], "properties": {"l": {"items": {"type": "string"}}}});
        let found = |data: Value, max: usize| misfits(&schema, &data, "data", max).len();
        assert_eq!([found(json!({}), 0), found(json!({}), 1), found(json!({}), 5)], [1, 2, 3]);
        let list = json!({"a": 1, "b": 1, "c": 1, "l": vec![1; 1000]});
        assert_eq!([found(list.clone(), 5), found(list, 2000)], [6, 1000]);
    }

    #[test]
    fn made_up_data_fits_its_schema() {
        let made = made_up(&parts());
        let part = json!({"name": "made-up", "size": 1, "risk": "low"});
        assert_eq!(made, json!({"parts": [part], "share": 1, "last": true, "none": null, "any": "made-up"}));
        let schemas = [
            parts(),
            json!({"type": "object"}),
            json!({"type": "object", "required": ["a", "b"], "properties": {"b": {"type": "array"}}}),
            json!({"type": "object", "properties": {"a": {"required": ["x"]}, "b": {"type": "integer", "enum": ["1", 1]}}}),
            json!({"type": "object", "enum": [{"a": 1}, {"b": 1}], "required": ["b"]}),
        ];
        for s in schemas {
            assert_eq!(misfits(&s, &made_up(&s), "data", 99), Vec::<String>::new(), "{s}");
        }
    }
}
