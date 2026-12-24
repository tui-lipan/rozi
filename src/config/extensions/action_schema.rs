//! The JSON Schema validator behind action arguments and results.
//!
//! It implements JSON Schema 2020-12 without the keywords that need schema identifiers or
//! annotation tracking. A keyword it does not know fails to compile, so a schema never promises a
//! check that does not run. Schemas may come from other people's extensions and values from any
//! caller, so compiling never recurses and validating is bounded in depth and work.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use regex_lite::{Regex, RegexBuilder};
use serde_json::{Map, Number, Value};

const DIALECT: &str = "https://json-schema.org/draft/2020-12/schema";
/// Nested schemas a value may pass through. Has to fit the 1 MiB main thread of Windows.
const MAX_DEPTH: usize = 256;
/// Work one value may take, in units of about a nanosecond in a release build. Overlapping
/// references can double the work at every level, so every check pays for what it does.
const MAX_WORK: usize = 200_000_000;
/// The same for a check that runs while extensions load.
const MAX_QUICK_WORK: usize = 2_000_000;
/// Compiled size of one pattern, and of all the patterns in a schema.
const MAX_PATTERN_BYTES: usize = 256 * 1024;
const MAX_PATTERNS_BYTES: usize = 4 * 1024 * 1024;
/// Close to what one state of a compiled pattern takes.
const PATTERN_STATE_BYTES: usize = 32;
const MAX_MESSAGE_CHARS: usize = 400;

const KEYWORDS: &[&str] = &[
    "$defs",
    "$ref",
    "$schema",
    "additionalProperties",
    "allOf",
    "anyOf",
    "const",
    "contains",
    "definitions",
    "dependentRequired",
    "dependentSchemas",
    "else",
    "enum",
    "exclusiveMaximum",
    "exclusiveMinimum",
    "if",
    "items",
    "maxContains",
    "maxItems",
    "maxLength",
    "maxProperties",
    "maximum",
    "minContains",
    "minItems",
    "minLength",
    "minProperties",
    "minimum",
    "multipleOf",
    "not",
    "oneOf",
    "pattern",
    "patternProperties",
    "prefixItems",
    "properties",
    "propertyNames",
    "required",
    "then",
    "type",
    "uniqueItems",
];

/// Keywords that describe a value without constraining it. The specification makes `format` and
/// the `content` keywords annotations unless a validator opts in.
const ANNOTATIONS: &[&str] = &[
    "$comment",
    "contentEncoding",
    "contentMediaType",
    "contentSchema",
    "default",
    "deprecated",
    "description",
    "examples",
    "format",
    "readOnly",
    "title",
    "writeOnly",
];

const TYPES: [&str; 7] = [
    "null", "boolean", "object", "array", "string", "number", "integer",
];
const NUMBER: u8 = 1 << 5;
const INTEGER: u8 = 1 << 6;

type NodeId = usize;

/// A compiled schema. References point back into `nodes`, so a recursive schema stays finite.
#[derive(Clone, Debug)]
pub(crate) struct ActionSchema {
    nodes: Vec<Vec<Check>>,
}

#[derive(Clone, Debug)]
enum Check {
    /// The `false` schema.
    Never,
    /// A set of bits, one for each of [`TYPES`].
    Type(u8),
    /// `enum` and `const`.
    OneOfValues {
        values: Vec<Value>,
        /// Length of `values` as JSON, which bounds the work of comparing them.
        length: usize,
    },
    Bound {
        limit: Number,
        /// How a value outside the bound compares to `limit`.
        outside: Ordering,
        exclusive: bool,
    },
    MultipleOf(Number),
    Size {
        of: Measure,
        min: u64,
        max: u64,
    },
    Pattern(Pattern),
    Properties {
        /// Sorted by name.
        named: Vec<(String, NodeId)>,
        patterns: Vec<(Pattern, NodeId)>,
        rest: Option<NodeId>,
    },
    PropertyNames(NodeId),
    Required(Vec<String>),
    DependentRequired(Vec<(String, Vec<String>)>),
    DependentSchemas(Vec<(String, NodeId)>),
    Items {
        prefix: Vec<NodeId>,
        rest: Option<NodeId>,
    },
    Contains {
        schema: NodeId,
        min: u64,
        max: u64,
    },
    Unique,
    /// `$ref` and `allOf`.
    All(Vec<NodeId>),
    Any(Vec<NodeId>),
    One(Vec<NodeId>),
    Not(NodeId),
    If {
        condition: NodeId,
        then: Option<NodeId>,
        otherwise: Option<NodeId>,
    },
}

#[derive(Clone, Debug)]
struct Pattern {
    regex: Regex,
    /// Compiled size, rounded up to a power of two.
    bytes: usize,
}

impl Pattern {
    /// The matcher may visit every state for every byte of the text.
    fn cost(&self, text: &str) -> usize {
        self.bytes / PATTERN_STATE_BYTES * (text.len() + 1)
    }
}

#[derive(Clone, Copy, Debug)]
enum Measure {
    String,
    Array,
    Object,
}

impl Check {
    /// The schemas this applies to the same value, rather than to something inside it.
    fn in_place(&self) -> Vec<NodeId> {
        match self {
            Self::All(ids) | Self::Any(ids) | Self::One(ids) => ids.clone(),
            Self::Not(id) => vec![*id],
            Self::If {
                condition,
                then,
                otherwise,
            } => [Some(*condition), *then, *otherwise]
                .into_iter()
                .flatten()
                .collect(),
            Self::DependentSchemas(entries) => entries.iter().map(|(_, id)| *id).collect(),
            _ => Vec::new(),
        }
    }
}

struct Pending<'s> {
    id: NodeId,
    schema: &'s Value,
    location: String,
}

/// Compiles from a queue, so neither nesting nor a chain of references can exhaust the stack.
struct Compiler<'s> {
    root: &'s Value,
    /// Node of each schema already seen, by address: `root` stays borrowed throughout.
    ids: HashMap<*const Value, NodeId>,
    queue: Vec<Pending<'s>>,
    pattern_bytes: usize,
}

impl<'s> Compiler<'s> {
    fn node(&mut self, schema: &'s Value, location: String) -> NodeId {
        let next = self.ids.len();
        let id = *self.ids.entry(std::ptr::from_ref(schema)).or_insert(next);
        if id == next {
            self.queue.push(Pending {
                id,
                schema,
                location,
            });
        }
        id
    }

    fn compile(mut self) -> Result<ActionSchema, String> {
        self.node(self.root, String::new());
        let mut nodes = Vec::new();
        while let Some(pending) = self.queue.pop() {
            let checks = self
                .checks(pending.schema, &pending.location)
                .map_err(|error| match pending.location.as_str() {
                    "" => error,
                    location => format!("{location}: {error}"),
                })?;
            nodes.resize(self.ids.len(), Vec::new());
            nodes[pending.id] = checks;
        }
        reject_endless_references(&nodes)?;
        Ok(ActionSchema { nodes })
    }

    fn checks(&mut self, schema: &'s Value, at: &str) -> Result<Vec<Check>, String> {
        let schema = match schema {
            Value::Bool(true) => return Ok(Vec::new()),
            Value::Bool(false) => return Ok(vec![Check::Never]),
            Value::Object(schema) => schema,
            _ => return Err("a schema must be an object or a boolean".into()),
        };
        check_keywords(schema, at.is_empty())?;
        for keyword in ["$defs", "definitions"] {
            self.named(schema, keyword, at)?;
        }
        let mut checks = Vec::new();
        value_checks(schema, &mut checks)?;
        if let Some(pattern) = schema.get("pattern") {
            let pattern = pattern.as_str().ok_or("`pattern` must be a string")?;
            checks.push(Check::Pattern(self.pattern(pattern)?));
        }
        self.object_checks(schema, at, &mut checks)?;
        self.array_checks(schema, at, &mut checks)?;
        self.combined_checks(schema, at, &mut checks)?;
        Ok(checks)
    }

    fn object_checks(
        &mut self,
        schema: &'s Map<String, Value>,
        at: &str,
        checks: &mut Vec<Check>,
    ) -> Result<(), String> {
        if let Some(names) = schema.get("required") {
            checks.push(Check::Required(strings(names, "required")?));
        }
        let mut named = self.named(schema, "properties", at)?;
        named.sort_unstable();
        let patterns = self
            .named(schema, "patternProperties", at)?
            .into_iter()
            .map(|(pattern, id)| Ok((self.pattern(&pattern)?, id)))
            .collect::<Result<Vec<_>, String>>()?;
        let rest = self.single(schema, "additionalProperties", at);
        if !named.is_empty() || !patterns.is_empty() || rest.is_some() {
            checks.push(Check::Properties {
                named,
                patterns,
                rest,
            });
        }
        if let Some(id) = self.single(schema, "propertyNames", at) {
            checks.push(Check::PropertyNames(id));
        }
        if let Some(entries) = schema.get("dependentRequired") {
            let entries = entries
                .as_object()
                .ok_or("`dependentRequired` must be an object")?
                .iter()
                .map(|(name, needs)| Ok((name.clone(), strings(needs, "dependentRequired")?)))
                .collect::<Result<_, String>>()?;
            checks.push(Check::DependentRequired(entries));
        }
        let dependent = self.named(schema, "dependentSchemas", at)?;
        if !dependent.is_empty() {
            checks.push(Check::DependentSchemas(dependent));
        }
        Ok(())
    }

    fn array_checks(
        &mut self,
        schema: &'s Map<String, Value>,
        at: &str,
        checks: &mut Vec<Check>,
    ) -> Result<(), String> {
        let prefix = self.list(schema, "prefixItems", at)?.unwrap_or_default();
        let rest = self.single(schema, "items", at);
        if !prefix.is_empty() || rest.is_some() {
            checks.push(Check::Items { prefix, rest });
        }
        let min = count(schema, "minContains")?;
        let max = count(schema, "maxContains")?;
        if let Some(id) = self.single(schema, "contains", at) {
            checks.push(Check::Contains {
                schema: id,
                min: min.unwrap_or(1),
                max: max.unwrap_or(u64::MAX),
            });
        }
        match schema.get("uniqueItems") {
            None | Some(Value::Bool(false)) => {}
            Some(Value::Bool(true)) => checks.push(Check::Unique),
            Some(_) => return Err("`uniqueItems` must be a boolean".into()),
        }
        Ok(())
    }

    fn combined_checks(
        &mut self,
        schema: &'s Map<String, Value>,
        at: &str,
        checks: &mut Vec<Check>,
    ) -> Result<(), String> {
        if let Some(reference) = schema.get("$ref") {
            let reference = reference.as_str().ok_or("`$ref` must be a string")?;
            checks.push(Check::All(vec![self.reference(reference)?]));
        }
        if let Some(ids) = self.list(schema, "allOf", at)? {
            checks.push(Check::All(ids));
        }
        if let Some(ids) = self.list(schema, "anyOf", at)? {
            checks.push(Check::Any(ids));
        }
        if let Some(ids) = self.list(schema, "oneOf", at)? {
            checks.push(Check::One(ids));
        }
        if let Some(id) = self.single(schema, "not", at) {
            checks.push(Check::Not(id));
        }
        // Compiled even without an `if`, which leaves them without effect, to report mistakes.
        let then = self.single(schema, "then", at);
        let otherwise = self.single(schema, "else", at);
        if let Some(condition) = self.single(schema, "if", at) {
            checks.push(Check::If {
                condition,
                then,
                otherwise,
            });
        }
        Ok(())
    }

    /// Compile a pattern, growing its limit because the engine does not report the size it reached.
    fn pattern(&mut self, pattern: &str) -> Result<Pattern, String> {
        let mut bytes = 1024;
        let regex = loop {
            match RegexBuilder::new(pattern).size_limit(bytes).build() {
                Ok(regex) => break regex,
                Err(_) if bytes < MAX_PATTERN_BYTES => bytes *= 2,
                Err(error) => return Err(format!("unsupported pattern `{pattern}`: {error}")),
            }
        };
        self.pattern_bytes += bytes;
        if self.pattern_bytes > MAX_PATTERNS_BYTES {
            return Err("the patterns in this schema are too large together".into());
        }
        Ok(Pattern { regex, bytes })
    }

    fn reference(&mut self, reference: &str) -> Result<NodeId, String> {
        let pointer = reference
            .strip_prefix('#')
            .filter(|pointer| pointer.is_empty() || pointer.starts_with('/'))
            .and_then(percent_decode)
            .ok_or_else(|| {
                format!("`$ref` must point inside this schema, like `#/$defs/name`: `{reference}`")
            })?;
        let target = self
            .root
            .pointer(&pointer)
            .ok_or_else(|| format!("`$ref` points at nothing: `{reference}`"))?;
        Ok(self.node(target, pointer))
    }

    fn single(
        &mut self,
        schema: &'s Map<String, Value>,
        keyword: &str,
        at: &str,
    ) -> Option<NodeId> {
        let value = schema.get(keyword)?;
        Some(self.node(value, format!("{at}/{keyword}")))
    }

    fn list(
        &mut self,
        schema: &'s Map<String, Value>,
        keyword: &str,
        at: &str,
    ) -> Result<Option<Vec<NodeId>>, String> {
        let Some(value) = schema.get(keyword) else {
            return Ok(None);
        };
        let entries = value
            .as_array()
            .filter(|entries| !entries.is_empty())
            .ok_or_else(|| format!("`{keyword}` must be a nonempty array"))?;
        Ok(Some(
            entries
                .iter()
                .enumerate()
                .map(|(index, entry)| self.node(entry, format!("{at}/{keyword}/{index}")))
                .collect(),
        ))
    }

    fn named(
        &mut self,
        schema: &'s Map<String, Value>,
        keyword: &str,
        at: &str,
    ) -> Result<Vec<(String, NodeId)>, String> {
        let Some(value) = schema.get(keyword) else {
            return Ok(Vec::new());
        };
        let entries = value
            .as_object()
            .ok_or_else(|| format!("`{keyword}` must be an object"))?;
        Ok(entries
            .iter()
            .map(|(name, entry)| {
                let location = format!("{at}/{keyword}/{}", pointer_segment(name));
                (name.clone(), self.node(entry, location))
            })
            .collect())
    }
}

fn check_keywords(schema: &Map<String, Value>, root: bool) -> Result<(), String> {
    for keyword in schema.keys().map(String::as_str) {
        let known = KEYWORDS.contains(&keyword)
            || ANNOTATIONS.contains(&keyword)
            || keyword.starts_with("x-")
            // A nested `$id` would change what the references below it mean.
            || (root && keyword == "$id");
        if !known {
            return Err(format!("unsupported keyword `{keyword}`"));
        }
    }
    if schema.get("$id").is_some_and(|id| !id.is_string()) {
        return Err("`$id` must be a string".into());
    }
    match schema.get("$schema") {
        None => Ok(()),
        Some(Value::String(dialect)) if dialect.trim_end_matches('#') == DIALECT => Ok(()),
        Some(_) => Err(format!("`$schema` must be `{DIALECT}`")),
    }
}

/// The checks that involve no other schema.
fn value_checks(schema: &Map<String, Value>, checks: &mut Vec<Check>) -> Result<(), String> {
    if let Some(types) = schema.get("type") {
        checks.push(Check::Type(type_mask(types)?));
    }
    if let Some(value) = schema.get("const") {
        checks.push(one_of(vec![value.clone()]));
    }
    if let Some(values) = schema.get("enum") {
        let values = values.as_array().ok_or("`enum` must be an array")?;
        checks.push(one_of(values.clone()));
    }
    for (keyword, outside, exclusive) in [
        ("minimum", Ordering::Less, false),
        ("exclusiveMinimum", Ordering::Less, true),
        ("maximum", Ordering::Greater, false),
        ("exclusiveMaximum", Ordering::Greater, true),
    ] {
        if let Some(limit) = number(schema, keyword)? {
            checks.push(Check::Bound {
                limit,
                outside,
                exclusive,
            });
        }
    }
    if let Some(divisor) = number(schema, "multipleOf")? {
        if divisor.as_f64().is_none_or(|divisor| divisor <= 0.0) {
            return Err("`multipleOf` must be greater than 0".into());
        }
        checks.push(Check::MultipleOf(divisor));
    }
    for (of, min, max) in [
        (Measure::String, "minLength", "maxLength"),
        (Measure::Array, "minItems", "maxItems"),
        (Measure::Object, "minProperties", "maxProperties"),
    ] {
        let (min, max) = (count(schema, min)?, count(schema, max)?);
        if min.is_some() || max.is_some() {
            checks.push(Check::Size {
                of,
                min: min.unwrap_or(0),
                max: max.unwrap_or(u64::MAX),
            });
        }
    }
    Ok(())
}

fn one_of(values: Vec<Value>) -> Check {
    let length = values.iter().map(|value| value.to_string().len()).sum();
    Check::OneOfValues { values, length }
}

/// Refuse a schema that applies itself to the same value forever, such as `{"$ref": "#"}`.
fn reject_endless_references(nodes: &[Vec<Check>]) -> Result<(), String> {
    let edges: Vec<Vec<NodeId>> = nodes
        .iter()
        .map(|checks| checks.iter().flat_map(Check::in_place).collect())
        .collect();
    let mut incoming = vec![0usize; nodes.len()];
    for &target in edges.iter().flatten() {
        incoming[target] += 1;
    }
    let mut ready: Vec<NodeId> = (0..nodes.len()).filter(|&id| incoming[id] == 0).collect();
    let mut sorted = 0;
    while let Some(id) = ready.pop() {
        sorted += 1;
        for &target in &edges[id] {
            incoming[target] -= 1;
            if incoming[target] == 0 {
                ready.push(target);
            }
        }
    }
    if sorted < nodes.len() {
        return Err("a `$ref` leads back to itself without going deeper into the value".into());
    }
    Ok(())
}

fn type_mask(types: &Value) -> Result<u8, String> {
    let bit = |name: &Value| {
        let index = TYPES.iter().position(|known| name.as_str() == Some(known));
        index
            .map(|index| 1u8 << index)
            .ok_or_else(|| format!("unknown type `{name}`"))
    };
    match types {
        Value::Array(names) if names.is_empty() => Err("`type` must name a type".into()),
        Value::Array(names) => names.iter().try_fold(0, |mask, name| Ok(mask | bit(name)?)),
        name => bit(name),
    }
}

fn strings(value: &Value, keyword: &str) -> Result<Vec<String>, String> {
    value
        .as_array()
        .and_then(|names| {
            names
                .iter()
                .map(|name| name.as_str().map(str::to_string))
                .collect()
        })
        .ok_or_else(|| format!("`{keyword}` must list property names"))
}

fn number(schema: &Map<String, Value>, keyword: &str) -> Result<Option<Number>, String> {
    match schema.get(keyword) {
        None => Ok(None),
        Some(Value::Number(number)) => Ok(Some(number.clone())),
        Some(_) => Err(format!("`{keyword}` must be a number")),
    }
}

fn count(schema: &Map<String, Value>, keyword: &str) -> Result<Option<u64>, String> {
    let Some(number) = number(schema, keyword)? else {
        return Ok(None);
    };
    match Exact::from(&number) {
        Exact::Integer(count) if count >= 0 => Ok(Some(u64::try_from(count).unwrap_or(u64::MAX))),
        Exact::Other(count) if count > 0.0 && count.fract() == 0.0 => Ok(Some(u64::MAX)),
        _ => Err(format!("`{keyword}` must be a whole number, 0 or more")),
    }
}

fn percent_decode(text: &str) -> Option<String> {
    let mut parts = text.split('%');
    let mut bytes = parts.next()?.as_bytes().to_vec();
    for part in parts {
        let digits = part
            .get(..2)
            .filter(|digits| digits.bytes().all(|digit| digit.is_ascii_hexdigit()))?;
        bytes.push(u8::from_str_radix(digits, 16).ok()?);
        bytes.extend_from_slice(&part.as_bytes()[2..]);
    }
    String::from_utf8(bytes).ok()
}

fn pointer_segment(name: &str) -> Cow<'_, str> {
    if name.contains(['~', '/']) {
        name.replace('~', "~0").replace('/', "~1").into()
    } else {
        name.into()
    }
}

/// A number compared by value: `1`, `1.0` and `1e0` are the same.
#[derive(Clone, Copy)]
enum Exact {
    Integer(i128),
    /// A fraction, or a magnitude past `i128`.
    Other(f64),
}

impl From<&Number> for Exact {
    fn from(number: &Number) -> Self {
        if let Some(integer) = number.as_i64() {
            return Self::Integer(integer.into());
        }
        if let Some(integer) = number.as_u64() {
            return Self::Integer(integer.into());
        }
        Self::from_float(number.as_f64().unwrap_or(f64::NAN))
    }
}

impl Exact {
    /// Kept out of line: inlined, its slow cast to `i128` runs for plain integers too.
    #[cold]
    #[inline(never)]
    fn from_float(float: f64) -> Self {
        if float.fract() == 0.0 && float.abs() < 1e38 {
            Self::Integer(float as i128)
        } else {
            Self::Other(float)
        }
    }

    fn compare(self, other: Self) -> Option<Ordering> {
        match (self, other) {
            (Self::Integer(a), Self::Integer(b)) => Some(a.cmp(&b)),
            (Self::Other(a), Self::Other(b)) => a.partial_cmp(&b),
            (Self::Other(a), Self::Integer(b)) => {
                // `a` is no integer in range, so rounding it down settles every tie. The cast
                // saturates for magnitudes past `i128`.
                Some((a.floor() as i128).cmp(&b).then(Ordering::Greater))
            }
            (Self::Integer(_), Self::Other(_)) => other.compare(self).map(Ordering::reverse),
        }
    }
}

/// A number's decimal digits and exponent, ignoring its sign.
fn decimal(number: &Number) -> Option<(u128, i32)> {
    if let Some(integer) = number.as_u64() {
        return Some((integer.into(), 0));
    }
    if let Some(integer) = number.as_i64() {
        return Some((integer.unsigned_abs().into(), 0));
    }
    let text = format!("{:e}", number.as_f64()?.abs());
    let (digits, exponent) = text.split_once('e')?;
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let exponent = exponent.parse::<i32>().ok()? - i32::try_from(fraction.len()).ok()?;
    Some((format!("{whole}{fraction}").parse().ok()?, exponent))
}

/// Divides in decimal, so that `0.3` is a multiple of `0.1`.
fn is_multiple(value: &Number, divisor: &Number) -> bool {
    let (Some((value, value_exponent)), Some((divisor, divisor_exponent))) =
        (decimal(value), decimal(divisor))
    else {
        return false;
    };
    let shift = value_exponent - divisor_exponent;
    if shift >= 0 {
        // Digits stay below 2^64, so a product of two remainders fits.
        let (mut rest, mut power, mut shift) = (value % divisor, 10 % divisor, shift);
        while shift > 0 {
            if shift % 2 == 1 {
                rest = rest * power % divisor;
            }
            power = power * power % divisor;
            shift /= 2;
        }
        return rest == 0;
    }
    value == 0
        || 10u128
            .checked_pow(shift.unsigned_abs())
            .and_then(|scale| divisor.checked_mul(scale))
            .is_some_and(|divisor| value % divisor == 0)
}

/// Whether two values are equal, whatever their key order or number notation.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => {
            Exact::from(a).compare(Exact::from(b)) == Some(Ordering::Equal)
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(name, a)| b.get(name).is_some_and(|b| same(a, b)))
        }
        (a, b) => a == b,
    }
}

/// JSON text that is the same for values that are the [`same`], to find duplicates by hash.
fn canonical(value: &Value) -> String {
    fn write(value: &Value, out: &mut String) {
        match value {
            Value::Number(number) => {
                let _ = match Exact::from(number) {
                    Exact::Integer(integer) => write!(out, "{integer}"),
                    Exact::Other(float) => write!(out, "{float:?}"),
                };
            }
            Value::Array(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    write(item, out);
                }
                out.push(']');
            }
            Value::Object(entries) => {
                let mut entries: Vec<_> = entries.iter().collect();
                entries.sort_unstable_by_key(|(name, _)| *name);
                out.push('{');
                for (index, (name, entry)) in entries.into_iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    let _ = write!(out, "{}:", Value::from(name.as_str()));
                    write(entry, out);
                }
                out.push('}');
            }
            scalar => {
                let _ = write!(out, "{scalar}");
            }
        }
    }
    let mut out = String::new();
    write(value, &mut out);
    out
}

/// Why a value was refused. Borrowed, so that trying an `anyOf` branch formats nothing.
struct Violation<'v> {
    check: &'v Check,
    value: &'v Value,
    /// The property the check is about, when it is not the value itself.
    name: Option<&'v str>,
    /// Where the value is, innermost first.
    path: Vec<Step<'v>>,
}

enum Step<'v> {
    Name(&'v str),
    Index(usize),
}

enum Stop<'v> {
    Violation(Violation<'v>),
    /// The value ran into [`MAX_DEPTH`] or [`MAX_WORK`], so whether it is valid is unknown.
    TooComplex,
}

impl<'v> Stop<'v> {
    fn inside(mut self, step: Step<'v>) -> Self {
        if let Self::Violation(violation) = &mut self {
            violation.path.push(step);
        }
        self
    }
}

impl std::fmt::Display for Violation<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if !self.path.is_empty() {
            for step in self.path.iter().rev() {
                match step {
                    Step::Name(name) => write!(f, "/{}", pointer_segment(name).escape_debug())?,
                    Step::Index(index) => write!(f, "/{index}")?,
                }
            }
            f.write_str(": ")?;
        }
        let name = self.name.unwrap_or_default().escape_debug();
        match self.check {
            Check::Never => f.write_str("not allowed"),
            Check::Type(mask) => {
                let expected: Vec<_> = TYPES
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| mask & (1 << index) != 0)
                    .map(|(_, name)| *name)
                    .collect();
                let expected = expected.join(" or ");
                write!(f, "expected {expected}, got {}", type_name(self.value))
            }
            Check::OneOfValues { values, .. } => match values.as_slice() {
                [] => f.write_str("no value is allowed"),
                [value] => write!(f, "must be {value}"),
                values => {
                    let values: Vec<_> = values.iter().map(Value::to_string).collect();
                    write!(f, "must be one of {}", values.join(", "))
                }
            },
            Check::Bound {
                limit,
                outside,
                exclusive,
            } => {
                let relation = match (outside, exclusive) {
                    (Ordering::Less, false) => "at least",
                    (Ordering::Less, true) => "greater than",
                    (_, false) => "at most",
                    (_, true) => "less than",
                };
                write!(f, "must be {relation} {limit}")
            }
            Check::MultipleOf(divisor) => write!(f, "must be a multiple of {divisor}"),
            Check::Size { of, min, max } => {
                let unit = match of {
                    Measure::String => "characters",
                    Measure::Array => "items",
                    Measure::Object => "properties",
                };
                write_range(f, *min, *max, unit)
            }
            Check::Pattern(pattern) => write!(f, "must match the pattern `{}`", pattern.regex),
            Check::PropertyNames(_) => {
                write!(f, "property name `{name}` is not allowed")
            }
            Check::Required(_) | Check::DependentRequired(_) => {
                write!(f, "missing property `{name}`")
            }
            Check::Contains { min, max, .. } => write_range(f, *min, *max, "matching items"),
            Check::Unique => f.write_str("items must be unique"),
            Check::Any(_) => f.write_str("matches none of the `anyOf` schemas"),
            Check::One(_) => f.write_str("must match exactly one of the `oneOf` schemas"),
            Check::Not(_) => f.write_str("matches the `not` schema"),
            // These only pass on what the schemas inside them report.
            Check::Properties { .. }
            | Check::Items { .. }
            | Check::All(_)
            | Check::If { .. }
            | Check::DependentSchemas(_) => f.write_str("not allowed"),
        }
    }
}

fn write_range(
    f: &mut std::fmt::Formatter<'_>,
    min: u64,
    max: u64,
    unit: &str,
) -> std::fmt::Result {
    match (min, max) {
        (min, u64::MAX) => write!(f, "must have at least {min} {unit}"),
        (0, max) => write!(f, "must have at most {max} {unit}"),
        (min, max) => write!(f, "must have {min} to {max} {unit}"),
    }
}

fn type_name(value: &Value) -> &'static str {
    TYPES[type_bits(value).trailing_zeros() as usize]
}

/// The bit of a value's type. A whole number has both `number` and `integer`.
fn type_bits(value: &Value) -> u8 {
    match value {
        Value::Null => 1,
        Value::Bool(_) => 1 << 1,
        Value::Object(_) => 1 << 2,
        Value::Array(_) => 1 << 3,
        Value::String(_) => 1 << 4,
        Value::Number(number) => {
            let whole = number.is_i64()
                || number.is_u64()
                || number.as_f64().is_some_and(|float| float.fract() == 0.0);
            if whole { NUMBER | INTEGER } else { NUMBER }
        }
    }
}

struct Budget {
    depth: usize,
    work: usize,
}

impl Budget {
    fn new(work: usize) -> Self {
        Self {
            depth: MAX_DEPTH,
            work,
        }
    }

    fn spend(&mut self, work: usize) -> Result<(), Stop<'static>> {
        self.work = self.work.checked_sub(work).ok_or(Stop::TooComplex)?;
        Ok(())
    }
}

impl ActionSchema {
    /// Compile a schema, or say which part of it is wrong or unsupported.
    pub(crate) fn compile(schema: &Value) -> Result<Self, String> {
        Compiler {
            root: schema,
            ids: HashMap::new(),
            queue: Vec::new(),
            pattern_bytes: 0,
        }
        .compile()
        .map_err(shorten)
    }

    /// Whether a value is known to be valid after only a little work. Loading extensions asks this
    /// about `{}`, so a schema that takes longer counts as refusing it.
    pub(crate) fn is_valid(&self, value: &Value) -> bool {
        self.apply(0, value, &mut Budget::new(MAX_QUICK_WORK))
            .is_ok()
    }

    /// Check a value, or say where it first departs from the schema.
    pub(crate) fn validate(&self, value: &Value) -> Result<(), String> {
        self.apply(0, value, &mut Budget::new(MAX_WORK))
            .map_err(|stop| match stop {
                Stop::Violation(violation) => shorten(violation.to_string()),
                Stop::TooComplex => "checking this value takes too much work".into(),
            })
    }

    fn apply<'v>(
        &'v self,
        id: NodeId,
        value: &'v Value,
        budget: &mut Budget,
    ) -> Result<(), Stop<'v>> {
        if budget.depth == 0 {
            return Err(Stop::TooComplex);
        }
        budget.spend(20)?;
        budget.depth -= 1;
        let result = self.nodes[id]
            .iter()
            .try_for_each(|check| self.check(check, value, budget));
        budget.depth += 1;
        result
    }

    fn matches(
        &self,
        id: NodeId,
        value: &Value,
        budget: &mut Budget,
    ) -> Result<bool, Stop<'static>> {
        match self.apply(id, value, budget) {
            Ok(()) => Ok(true),
            Err(Stop::Violation(_)) => Ok(false),
            Err(Stop::TooComplex) => Err(Stop::TooComplex),
        }
    }

    /// How many of `ids` accept the value, not looking past `enough`.
    fn count_matches(
        &self,
        ids: &[NodeId],
        value: &Value,
        enough: usize,
        budget: &mut Budget,
    ) -> Result<usize, Stop<'static>> {
        let mut matched = 0;
        for &id in ids {
            matched += usize::from(self.matches(id, value, budget)?);
            if matched == enough {
                break;
            }
        }
        Ok(matched)
    }

    fn check<'v>(
        &'v self,
        check: &'v Check,
        value: &'v Value,
        budget: &mut Budget,
    ) -> Result<(), Stop<'v>> {
        budget.spend(cost(check, value))?;
        let accepted = match (check, value) {
            (Check::Never, _) => false,
            (Check::Type(mask), value) => mask & type_bits(value) != 0,
            (Check::OneOfValues { values, .. }, value) => {
                values.iter().any(|allowed| same(allowed, value))
            }
            (
                Check::Bound {
                    limit,
                    outside,
                    exclusive,
                },
                Value::Number(number),
            ) => match Exact::from(number).compare(Exact::from(limit)) {
                Some(Ordering::Equal) => !exclusive,
                order => order != Some(*outside),
            },
            (Check::MultipleOf(divisor), Value::Number(number)) => is_multiple(number, divisor),
            (Check::Size { of, min, max }, value) => {
                size(*of, value).is_none_or(|size| (*min..=*max).contains(&(size as u64)))
            }
            (Check::Pattern(pattern), Value::String(text)) => pattern.regex.is_match(text),
            (Check::Unique, Value::Array(items)) => {
                let mut seen = HashSet::new();
                let mut unique = true;
                for item in items {
                    let item = canonical(item);
                    budget.spend(50 + 5 * item.len())?;
                    unique = seen.insert(item);
                    if !unique {
                        break;
                    }
                }
                unique
            }
            (Check::All(ids), value) => {
                return ids.iter().try_for_each(|&id| self.apply(id, value, budget));
            }
            (Check::Any(ids), value) => self.count_matches(ids, value, 1, budget)? == 1,
            (Check::One(ids), value) => self.count_matches(ids, value, 2, budget)? == 1,
            (Check::Not(id), value) => !self.matches(*id, value, budget)?,
            (
                Check::If {
                    condition,
                    then,
                    otherwise,
                },
                value,
            ) => {
                let branch = if self.matches(*condition, value, budget)? {
                    then
                } else {
                    otherwise
                };
                return branch.map_or(Ok(()), |id| self.apply(id, value, budget));
            }
            (Check::Items { prefix, rest }, Value::Array(items)) => {
                return self.check_items(prefix, *rest, items, budget);
            }
            (Check::Contains { schema, min, max }, Value::Array(items)) => {
                let mut matched = 0;
                for item in items {
                    matched += u64::from(self.matches(*schema, item, budget)?);
                }
                (*min..=*max).contains(&matched)
            }
            (check, Value::Object(object)) => {
                return self.check_object(check, value, object, budget);
            }
            // The check is about another type of value.
            _ => true,
        };
        if accepted {
            Ok(())
        } else {
            Err(violation(check, value, None))
        }
    }

    fn check_items<'v>(
        &'v self,
        prefix: &[NodeId],
        rest: Option<NodeId>,
        items: &'v [Value],
        budget: &mut Budget,
    ) -> Result<(), Stop<'v>> {
        for (index, item) in items.iter().enumerate() {
            let Some(id) = prefix.get(index).copied().or(rest) else {
                break;
            };
            self.apply(id, item, budget)
                .map_err(|stop| stop.inside(Step::Index(index)))?;
        }
        Ok(())
    }

    fn check_object<'v>(
        &'v self,
        check: &'v Check,
        value: &'v Value,
        object: &'v Map<String, Value>,
        budget: &mut Budget,
    ) -> Result<(), Stop<'v>> {
        let missing = |names: &'v [String]| {
            names
                .iter()
                .find(|name| !object.contains_key(*name))
                .map_or(Ok(()), |name| Err(violation(check, value, Some(name))))
        };
        match check {
            Check::Required(names) => missing(names),
            Check::DependentRequired(entries) => entries
                .iter()
                .filter(|(name, _)| object.contains_key(name))
                .try_for_each(|(_, names)| missing(names)),
            Check::DependentSchemas(entries) => entries
                .iter()
                .filter(|(name, _)| object.contains_key(name))
                .try_for_each(|(_, id)| self.apply(*id, value, budget)),
            Check::PropertyNames(id) => {
                for name in object.keys() {
                    budget.spend(50 + name.len())?;
                    if !self.matches(*id, &Value::from(name.as_str()), budget)? {
                        return Err(violation(check, value, Some(name)));
                    }
                }
                Ok(())
            }
            Check::Properties {
                named,
                patterns,
                rest,
            } => {
                let states: usize = patterns.iter().map(|(pattern, _)| pattern.cost("")).sum();
                for (name, entry) in object {
                    budget.spend(20 + states * (name.len() + 1))?;
                    let declared = named
                        .binary_search_by(|(declared, _)| declared.as_str().cmp(name))
                        .ok()
                        .map(|index| named[index].1);
                    let matching = patterns
                        .iter()
                        .filter(|(pattern, _)| pattern.regex.is_match(name))
                        .map(|(_, id)| *id);
                    let mut applied = false;
                    for id in declared.into_iter().chain(matching) {
                        applied = true;
                        self.apply(id, entry, budget)
                            .map_err(|stop| stop.inside(Step::Name(name)))?;
                    }
                    if let (false, Some(id)) = (applied, rest) {
                        self.apply(*id, entry, budget)
                            .map_err(|stop| stop.inside(Step::Name(name)))?;
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

/// Work a check does by itself. What grows with the entries of a value is paid entry by entry.
fn cost(check: &Check, value: &Value) -> usize {
    10 + match (check, value) {
        (Check::OneOfValues { length, .. }, _) => *length,
        (Check::Pattern(pattern), Value::String(text)) => pattern.cost(text),
        (Check::Size { .. }, Value::String(text)) => text.len() / 8,
        (Check::MultipleOf(_), Value::Number(_)) => 300,
        (Check::Required(names), Value::Object(_)) => 100 * names.len(),
        (Check::DependentRequired(entries), Value::Object(_)) => {
            let names: usize = entries.iter().map(|(_, names)| 1 + names.len()).sum();
            100 * names
        }
        (Check::DependentSchemas(entries), Value::Object(_)) => 100 * entries.len(),
        _ => 0,
    }
}

fn violation<'v>(check: &'v Check, value: &'v Value, name: Option<&'v str>) -> Stop<'v> {
    Stop::Violation(Violation {
        check,
        value,
        name,
        path: Vec::new(),
    })
}

fn size(of: Measure, value: &Value) -> Option<usize> {
    match (of, value) {
        (Measure::String, Value::String(text)) => Some(text.chars().count()),
        (Measure::Array, Value::Array(items)) => Some(items.len()),
        (Measure::Object, Value::Object(object)) => Some(object.len()),
        _ => None,
    }
}

/// Schemas and property names can be long, and this ends up on one line of a terminal.
fn shorten(mut message: String) -> String {
    if let Some((end, _)) = message.char_indices().nth(MAX_MESSAGE_CHARS) {
        message.truncate(end);
        message.push('…');
    }
    message
}

#[cfg(test)]
mod tests;
