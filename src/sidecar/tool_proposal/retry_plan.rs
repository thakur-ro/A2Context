//! Prepare a proposal-only test of a catalog example against an earlier proposed argument.
use super::{arguments, digest, examples, supported, Catalog, Value};
use a2context::replay::shadow;
use serde_json::json;

fn replacements(value: &str, captured: &str) -> Option<[String; 2]> {
    // Retain the namespace, width and punctuation of the original identifier.
    let suffix = value.as_bytes().last()?.checked_sub(b'0')?;
    if suffix > 9
        || !(3..=120).contains(&value.len())
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"#_@.-".contains(&b))
    {
        return None;
    }
    let prefix = &value[..value.len() - 1];
    let mut unused = (1..10)
        .map(|step| format!("{prefix}{}", (suffix + step) % 10))
        .filter(|new| !captured.contains(new));
    Some([unused.next()?, unused.next()?])
}

pub(in crate::sidecar) fn prepare(
    body: &Value,
    tool: &str,
    proposed: &Value,
    previous: &Value,
) -> Option<Value> {
    let history_pointer = previous.pointer("/earlier/arguments_pointer")?.as_str()?;
    let prior_args = body.pointer(history_pointer)?.as_str()?;
    let catalog = Catalog::from_request(body);
    let (schema, schema_pointer) = catalog.schema(tool)?;
    if !supported(schema) {
        return None;
    }
    let args = arguments(proposed)?;
    let captured = body.to_string();
    let messages = body["messages"].to_string();
    let mut fields: Vec<_> = args
        .as_object()?
        .iter()
        .filter_map(|(name, v)| Some((name, v.as_str()?)))
        .collect();
    fields.sort_by_key(|(name, value)| (std::cmp::Reverse(value.len()), *name));
    for (name, value) in fields {
        let property = &schema["properties"][name];
        if !supported(property)
            || property.get("enum").is_some()
            || property.get("const").is_some()
            || property.get("pattern").is_some()
            || property["default"] == value
        {
            continue;
        }
        let Some(substitutes) = replacements(value, &captured) else {
            continue;
        };
        let Some((suffix, start, end)) = examples::location(property, value) else {
            continue;
        };
        let Some(offset) = prior_args.find(&format!("\"{value}\"")) else {
            continue;
        };
        // An occurrence in another argument, the user's text or another retry would confound this comparison.
        if messages.matches(value).count() != 1 {
            continue;
        }
        let field = name.replace('~', "~0").replace('/', "~1");
        let offset = offset + 1;
        let edits = [
            (
                "catalog-example",
                format!("{schema_pointer}/properties/{field}/{suffix}"),
                start,
                end,
            ),
            (
                "earlier-argument",
                history_pointer.to_owned(),
                offset,
                offset + value.len(),
            ),
        ];
        let mut sources = Vec::new();
        let mut interventions = Vec::new();
        for ((id, pointer, lo, hi), replacement) in edits.into_iter().zip(substitutes) {
            let range = json!({"start_byte":lo,"end_byte":hi});
            sources.push(json!({"id":id,"source_id":id,"request_fragment":{"pointer":pointer,"text_range":range}}));
            interventions.push(
                json!({"context_id":format!("request-source:{id}"),"pointer":pointer,
                "text_range":range,"operation":"replace_text_fragment","replacement":replacement}),
            );
        }
        let mut attributes = json!({"a2context.request.body":captured,
            "a2context.context.semantics":{"version":1,"request_sources":sources}});
        if let Some(model) = body["model"].as_str() {
            attributes["gen_ai.request.model"] = json!(model);
        }
        let plan = json!({"request":{"version":1,"attributes":attributes},"case":{
            "version":1,"id":digest(json!(["retry-source-v1",body,tool,field]).to_string()),
            "runner_id":"local-proposal-runner","samples":3,"test_pair":true,
            "expected":{"kind":"tool_call","label":tool,"outcome":{(name):value}},
            "match_rule":{"kind":"outcome_fields","pointers":[format!("/{field}")]},
            "interventions":interventions}});
        let parsed: shadow::Plan = serde_json::from_value(plan.clone()).ok()?;
        shadow::validate_case(parsed.request, &parsed.case).ok()?;
        return Some(plan);
    }
    None
}
