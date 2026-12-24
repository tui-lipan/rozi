use serde_json::json;

use super::*;

fn compile(schema: &Value) -> ActionSchema {
    ActionSchema::compile(schema).unwrap_or_else(|error| panic!("{schema}: {error}"))
}

/// Extension authors write to the JSON Schema specification, so the verdicts must be those of an
/// independent implementation of it.
#[test]
fn verdicts_match_the_reference_validator() {
    let values = [
        json!(null),
        json!(true),
        json!(0),
        json!(1),
        json!(1.0),
        json!(-1),
        json!(2.5),
        json!(0.3),
        json!(1e300),
        json!(u64::MAX),
        json!(i64::MIN),
        json!(9_007_199_254_740_993_i64),
        json!(""),
        json!("a"),
        json!("abc"),
        json!("a/b"),
        json!("łódź"),
        json!([]),
        json!([1]),
        json!([1, 1.0]),
        json!([1, "a", null]),
        json!([{"a": 1, "b": 2}, {"b": 2.0, "a": 1}]),
        json!({}),
        json!({"a": 1}),
        json!({"a": "x", "b": 2}),
        json!({"b": null, "x-1": 3}),
        json!({"a": {"a": {"a": 1}}, "next": {"next": {"next": 3}}}),
    ];
    for schema in [
        json!(true),
        json!(false),
        json!({"type": "integer"}),
        json!({"type": ["null", "number"]}),
        json!({"type": "object", "required": ["a"], "additionalProperties": false,
               "properties": {"a": {"type": "integer"}}}),
        json!({"patternProperties": {"^x-": {"type": "string"}, "a": true},
               "additionalProperties": {"type": "null"}}),
        json!({"propertyNames": {"maxLength": 1}}),
        json!({"dependentRequired": {"a": ["b"]}, "dependentSchemas": {"b": {"minProperties": 3}}}),
        json!({"minProperties": 1, "maxProperties": 1}),
        json!({"enum": [1, "a", {"b": 2, "a": "x"}, null]}),
        json!({"const": [1, 1]}),
        json!({"enum": []}),
        json!({"minimum": 0.3, "maximum": 1}),
        json!({"exclusiveMinimum": 0.3, "exclusiveMaximum": 9_007_199_254_740_993_i64}),
        json!({"maximum": 9_007_199_254_740_992_i64}),
        json!({"multipleOf": 0.1}),
        json!({"multipleOf": 5}),
        json!({"minLength": 1, "maxLength": 4.0}),
        json!({"maxItems": 1e40}),
        json!({"pattern": "^\\w\\/?"}),
        json!({"prefixItems": [{"type": "integer"}], "items": {"type": "string"}}),
        json!({"items": {"minimum": 1}, "minItems": 1, "maxItems": 2}),
        json!({"uniqueItems": true}),
        json!({"contains": {"const": 1}}),
        json!({"contains": {"const": 1}, "minContains": 0, "maxContains": 1}),
        json!({"allOf": [{"type": "string"}, {"minLength": 2}]}),
        json!({"anyOf": [{"type": "string"}, {"minimum": 1}]}),
        json!({"oneOf": [{"type": "integer"}, {"minimum": 1}, {"type": "array"}]}),
        json!({"not": {"type": ["object", "array"]}}),
        json!({"if": {"type": "string"}, "then": {"minLength": 2}, "else": {"type": "number"}}),
        json!({"$ref": "#/$defs/a~1b%25", "type": "integer", "$defs": {"a/b%": {"minimum": 1}}}),
        json!({"type": ["object", "integer"], "properties": {"next": {"$ref": "#"}},
               "additionalProperties": {"$ref": "#/properties/next"}}),
        json!({"title": "T", "description": "D", "default": 1, "format": "email"}),
    ] {
        let ours = compile(&schema);
        let reference = jsonschema::validator_for(&schema).unwrap();
        for value in &values {
            assert_eq!(
                ours.is_valid(value),
                reference.is_valid(value),
                "{schema} on {value}: {:?}",
                ours.validate(value)
            );
        }
    }
}

/// Ignoring a check would let through what an extension believes was refused.
#[test]
fn a_schema_that_cannot_be_enforced_is_refused() {
    for (schema, expected) in [
        (
            json!({"properties": {"a": {"require": ["b"]}}}),
            "/properties/a: unsupported keyword `require`",
        ),
        (
            json!({"$defs": {"unused": {"type": "text"}}}),
            "/$defs/unused: unknown type",
        ),
        (
            json!({"unevaluatedProperties": false}),
            "unsupported keyword",
        ),
        (json!({"items": [{}]}), "/items: a schema must be"),
        (json!({"minLength": -1}), "`minLength`"),
        (json!({"multipleOf": 0}), "`multipleOf`"),
        (json!({"$id": 1}), "`$id`"),
        (
            json!({"$ref": "#/$defs/%+1", "$defs": {"\u{1}": {}}}),
            "`$ref`",
        ),
        (json!({"pattern": "(?=a)"}), "unsupported pattern `(?=a)`"),
        (
            json!({"$ref": "https://example.com/s.json"}),
            "inside this schema",
        ),
        (json!({"$ref": "#/$defs/none"}), "points at nothing"),
        (
            json!({"$schema": "http://json-schema.org/draft-07/schema#"}),
            "2020-12",
        ),
        (json!({"$ref": "#"}), "back to itself"),
        (
            json!({"$defs": {"a": {"anyOf": [{"$ref": "#/$defs/b"}]}, "b": {"not": {"$ref": "#/$defs/a"}}}}),
            "back to itself",
        ),
    ] {
        let error = ActionSchema::compile(&schema).unwrap_err();
        assert!(error.contains(expected), "{schema}: {error}");
    }
}

#[test]
fn a_violation_names_the_place_and_the_reason() {
    let schema = compile(&json!({
        "required": ["jobs"],
        "properties": {"jobs": {"items": {
            "additionalProperties": false,
            "properties": {"n/a": {"type": ["string", "null"]}},
        }}},
    }));
    for (value, expected) in [
        (json!({}), "missing property `jobs`"),
        (
            json!({"jobs": [{}, {"n/a": 7}]}),
            "/jobs/1/n~1a: expected null or string, got number",
        ),
        (
            json!({"jobs": [{"\u{1b}[2J": 1}]}),
            "/jobs/0/\\u{1b}[2J: not allowed",
        ),
    ] {
        assert_eq!(schema.validate(&value).unwrap_err(), expected);
    }
}

/// A call must end in an error, never exhaust the stack or run past its deadline. Neither may
/// pass for a mismatch, which `not` would turn into acceptance.
#[test]
fn hostile_schemas_and_values_stay_bounded() {
    let mut doubling = serde_json::Map::new();
    for level in 0..60 {
        let next = json!({"$ref": format!("#/$defs/{}", level + 1)});
        doubling.insert(level.to_string(), json!({"allOf": [next, next]}));
    }
    doubling.insert("60".into(), json!(true));
    let doubling = json!({"not": {"$ref": "#/$defs/0"}, "$defs": doubling});

    let mut chain = serde_json::Map::new();
    for link in 0..2000 {
        chain.insert(
            link.to_string(),
            json!({"$ref": format!("#/$defs/{}", link + 1)}),
        );
    }
    chain.insert("2000".into(), json!(false));
    let chain = json!({"not": {"$ref": "#/$defs/0"}, "$defs": chain});

    for schema in [doubling, chain] {
        let error = compile(&schema).validate(&json!({})).unwrap_err();
        assert!(error.contains("too much work"), "{error}");
    }

    let nested = (0..60).fold(json!(1), |inner, _| json!([inner]));
    let tree = json!({"anyOf": [{"type": "integer"}, {"items": {"$ref": "#"}}]});
    assert_eq!(compile(&tree).validate(&nested), Ok(()));

    let distinct: Vec<_> = (0..90_000).collect();
    assert_eq!(
        compile(&json!({"uniqueItems": true})).validate(&json!(distinct)),
        Ok(())
    );
}

/// A few dozen references can repeat one check millions of times, so what a single check costs has
/// to count as well.
#[test]
fn repeating_an_expensive_check_stays_bounded() {
    let repeated = |leaf: Value| {
        let mut defs = serde_json::Map::new();
        for level in 0..21 {
            let next = json!({"$ref": format!("#/$defs/{}", level + 1)});
            defs.insert(level.to_string(), json!({"allOf": [next, next]}));
        }
        defs.insert("21".into(), leaf);
        compile(&json!({"$ref": "#/$defs/0", "$defs": defs}))
    };
    let numbers: Vec<_> = (0..10_000).collect();
    let object: Map<String, Value> = (0..10_000).map(|n| (n.to_string(), json!(n))).collect();
    let names: Vec<_> = (0..500).map(|n| format!("^a{n}")).collect();
    let patterns: Map<String, Value> = names.iter().map(|n| (n.clone(), json!(false))).collect();
    for (leaf, value) in [
        (json!({"not": {"enum": numbers}}), json!({})),
        (json!({"uniqueItems": true}), json!(numbers)),
        (json!({"not": {"pattern": "a"}}), json!("b".repeat(100_000))),
        (json!({"maxLength": 100_000}), json!("b".repeat(100_000))),
        (
            json!({"patternProperties": patterns}),
            Value::Object(object),
        ),
    ] {
        let error = repeated(leaf).validate(&value).unwrap_err();
        assert!(error.contains("too much work"), "{error}");
    }

    let heavy: Map<String, Value> = (0..1000)
        .map(|n| (n.to_string(), json!({"pattern": format!("a{{4000}}{n}")})))
        .collect();
    let error = ActionSchema::compile(&json!({"properties": heavy})).unwrap_err();
    assert!(error.contains("patterns"), "{error}");
}
