//! Compare a proposed call with the tool definition supplied to the model.
use serde::Serialize;
use serde_json::Value;
use std::borrow::Cow;
use std::collections::BTreeMap;

mod mappings;
pub use mappings::{check_numeric_mappings, MappingCheck, MappingDisagreement, MappingWitness};

/// Whether direct schema properties can be interpreted without resolving alternatives or references.
pub fn supported(schema: &Value) -> bool {
    ["$ref", "allOf", "anyOf", "oneOf", "if", "then", "else"]
        .iter()
        .all(|k| schema.get(k).is_none())
}

/// Find top-level argument names disallowed by a closed, directly declared object.
pub fn undeclared_fields<'a>(schema: &Value, args: &'a Value) -> Option<Vec<&'a str>> {
    if schema["type"] != "object"
        || schema["additionalProperties"] != false
        || !supported(schema)
        || ["patternProperties", "$dynamicRef", "$recursiveRef"]
            .iter()
            .any(|key| schema.get(key).is_some())
    {
        return None;
    }
    let declared = schema["properties"].as_object()?;
    Some(
        args.as_object()?
            .keys()
            .filter(|key| !declared.contains_key(*key))
            .map(String::as_str)
            .collect(),
    )
}

#[derive(Serialize)]
pub struct IntegerBoundViolation<'a> {
    pub field: &'a str,
    pub argument_pointer: String,
    pub schema_pointer: String,
    pub keyword: &'static str,
    pub value: String,
    pub limit: String,
}

/// Compare exact signed or unsigned JSON integers to direct numeric bounds.
pub fn integer_bound_violation<'a>(
    schema: &'a Value,
    pointer: &str,
    arguments: &Value,
) -> Option<IntegerBoundViolation<'a>> {
    fn direct(schema: &Value) -> bool {
        supported(schema)
            && schema.get("$dynamicRef").is_none()
            && schema.get("$recursiveRef").is_none()
    }
    fn integer(value: &Value) -> Option<i128> {
        value
            .as_i64()
            .map(i128::from)
            .or_else(|| value.as_u64().map(i128::from))
    }
    if schema["type"] != "object" || !direct(schema) {
        return None;
    }
    let fields = schema["properties"].as_object()?;
    let values = arguments.as_object()?;
    for (name, property) in fields {
        if name.len() > 128
            || !matches!(property["type"].as_str(), Some("integer" | "number"))
            || !direct(property)
        {
            continue;
        }
        let Some(value) = values.get(name).and_then(integer) else {
            continue;
        };
        for (keyword, below, exclusive) in [
            ("minimum", true, false),
            ("maximum", false, false),
            ("exclusiveMinimum", true, true),
            ("exclusiveMaximum", false, true),
        ] {
            let Some(limit) = integer(&property[keyword]) else {
                continue;
            };
            let outside = if below { value < limit } else { value > limit };
            if outside || (exclusive && value == limit) {
                let escaped = token(name);
                return Some(IntegerBoundViolation {
                    field: name,
                    argument_pointer: format!("/{escaped}"),
                    schema_pointer: format!("{pointer}/properties/{escaped}/{keyword}"),
                    keyword,
                    value: value.to_string(),
                    limit: limit.to_string(),
                });
            }
        }
    }
    None
}

/// Read parsed or provider-encoded proposal arguments.
pub fn arguments(value: &Value) -> Option<Cow<'_, Value>> {
    match value {
        Value::String(raw) => serde_json::from_str(raw).ok().map(Cow::Owned),
        Value::Object(_) => Some(Cow::Borrowed(value)),
        _ => None,
    }
}

struct Definition<'a> {
    schema: &'a Value,
    pointer: String,
}

/// Function names can repeat in a malformed catalog. Only a unique definition supplies evidence.
pub struct Catalog<'a>(BTreeMap<&'a str, Option<Definition<'a>>>);

pub(crate) fn declaration(tool: &Value) -> Option<(&Value, &'static str, &'static str)> {
    if tool["type"] == "function" && tool["function"].is_object() {
        Some((&tool["function"], "parameters", "/function"))
    } else if tool["type"] == "function" {
        Some((tool, "parameters", ""))
    } else if tool.get("input_schema").is_some() {
        Some((tool, "input_schema", ""))
    } else {
        None
    }
}

#[derive(Debug, PartialEq, Serialize)]
pub struct FieldDeclaration {
    pub field: String,
    pub tool: String,
    pub pointer: String,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Assessment {
    MissingRequired {
        field: String,
        schema_pointer: String,
        argument_pointer: String,
        supplied_fields: Vec<String>,
        supplied_count: usize,
        other_declarations: Vec<FieldDeclaration>,
    },
    /// No missing field was found along the inspected object properties and array items.
    NoMissingFieldObserved,
    Unassessed {
        reason: &'static str,
    },
}

impl<'a> Catalog<'a> {
    /// Accepts chat-completion functions, flat Responses functions and Anthropic tool definitions.
    pub fn from_request(body: &'a Value) -> Self {
        Self::from_tools(
            body["tools"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
                .map(|(i, tool)| (tool, format!("/tools/{i}"))),
        )
    }

    /// Check a tool declaration recorded on its own. Pointers resolve within that declaration.
    pub fn from_declaration(tool: &'a Value) -> Self {
        Self::from_tools([(tool, String::new())])
    }

    fn from_tools(tools: impl IntoIterator<Item = (&'a Value, String)>) -> Self {
        let mut catalog = BTreeMap::new();
        for (tool, root) in tools {
            let Some((function, key, prefix)) = declaration(tool) else {
                continue;
            };
            if let Some(name) = function["name"].as_str() {
                catalog
                    .entry(name)
                    .and_modify(|v| *v = None)
                    .or_insert(Some(Definition {
                        schema: &function[key],
                        pointer: format!("{root}{prefix}/{key}"),
                    }));
            }
        }
        Self(catalog)
    }

    /// Return the unique declared schema and its JSON Pointer in the request.
    pub fn schema(&self, name: &str) -> Option<(&Value, &str)> {
        let def = self.0.get(name)?.as_ref()?;
        Some((def.schema, &def.pointer))
    }

    /// Accept parsed arguments or a provider's JSON-encoded arguments string. Returns the first witness.
    pub fn check(&self, name: &str, arguments: &Value) -> Assessment {
        let Some((schema, pointer)) = self.schema(name) else {
            return Assessment::Unassessed {
                reason: "No unique captured definition for this tool",
            };
        };
        let Some(args) = self::arguments(arguments) else {
            return Assessment::Unassessed {
                reason: if arguments.is_string() {
                    "Arguments are not complete JSON"
                } else {
                    "Expected a captured argument object and schema object"
                },
            };
        };
        if !args.is_object() || !schema.is_object() {
            return Assessment::Unassessed {
                reason: "Expected a captured argument object and schema object",
            };
        }
        if schema.get("$ref").is_some() {
            return Assessment::Unassessed {
                reason: "Referenced schemas are not resolved",
            };
        }
        let Some(mut issue) = inspect(schema, &args, pointer, "") else {
            return Assessment::NoMissingFieldObserved;
        };
        if let Assessment::MissingRequired {
            schema_pointer,
            supplied_fields,
            other_declarations,
            ..
        } = &mut issue
        {
            let root_requirement = schema_pointer.starts_with(&format!("{pointer}/required/"));
            if root_requirement {
                *other_declarations = self.other_declarations(name, schema, supplied_fields);
            }
        }
        issue
    }
    // A shared field name supplies a comparison to test, not a causal attribution.
    fn other_declarations(
        &self,
        target: &str,
        schema: &Value,
        fields: &[String],
    ) -> Vec<FieldDeclaration> {
        let mut matches = Vec::new();
        let Some(own) = schema["properties"].as_object() else {
            return matches;
        };
        for field in fields.iter().filter(|k| !own.contains_key(*k)) {
            for (&tool, def) in &self.0 {
                let Some(def) = def else { continue };
                if tool != target
                    && def.schema.get("$ref").is_none()
                    && def.schema["properties"].get(field).is_some()
                {
                    matches.push(FieldDeclaration {
                        field: field.clone(),
                        tool: tool.into(),
                        pointer: format!("{}/properties/{}", def.pointer, token(field)),
                    });
                    if matches.len() == 3 {
                        return matches;
                    }
                }
            }
        }
        matches
    }
}

fn token(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

fn inspect(schema: &Value, value: &Value, schema_path: &str, path: &str) -> Option<Assessment> {
    // Older schema dialects can ignore siblings of $ref. Skip this branch without resolving references.
    if schema.get("$ref").is_some() {
        return None;
    }
    if let Some(object) = value.as_object() {
        if let Some(required) = schema["required"]
            .as_array()
            .filter(|r| r.iter().all(Value::is_string))
        {
            for (i, key) in required.iter().filter_map(Value::as_str).enumerate() {
                if !object.contains_key(key) {
                    return Some(Assessment::MissingRequired {
                        field: key.into(),
                        schema_pointer: format!("{schema_path}/required/{i}"),
                        argument_pointer: format!("{path}/{}", token(key)),
                        supplied_fields: object.keys().take(8).cloned().collect(),
                        supplied_count: object.len(),
                        other_declarations: Vec::new(),
                    });
                }
            }
        }
        if let Some(properties) = schema["properties"].as_object() {
            for (k, v) in object {
                if let Some(child) = properties.get(k) {
                    let k = token(k);
                    if let Some(issue) = inspect(
                        child,
                        v,
                        &format!("{schema_path}/properties/{k}"),
                        &format!("{path}/{k}"),
                    ) {
                        return Some(issue);
                    }
                }
            }
        }
    } else if let Some(items) = value.as_array() {
        if schema["items"].is_object() && schema.get("prefixItems").is_none() {
            for (i, v) in items.iter().enumerate() {
                if let Some(issue) = inspect(
                    &schema["items"],
                    v,
                    &format!("{schema_path}/items"),
                    &format!("{path}/{i}"),
                ) {
                    return Some(issue);
                }
            }
        }
    }
    None
}
