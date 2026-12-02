//! Controlled source omissions at a provider's rendered-text boundary.
use super::{digest, pointers_valid, removed, valid_hash, Fingerprint};
use crate::{preflight, replay, Call, Evidence};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub fields: Vec<String>,
    pub control: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenderedText {
    pub renderer: String,
    pub renderer_sha256: String,
    pub prompts: Vec<Option<String>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Trial {
    pointer: String,
    request_sha256: String,
    rendered: Option<Fingerprint>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    version: u8,
    renderer: String,
    renderer_sha256: String,
    request_sha256: String,
    baseline: Fingerprint,
    repeat: Fingerprint,
    control: Trial,
    removals: Vec<Trial>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Captured {
    pub evidence: Evidence,
    pub report: Report,
}

fn fingerprint(text: String) -> Fingerprint {
    Fingerprint {
        count: text.len(),
        sha256: replay::sha256(text.as_bytes()),
    }
}

fn changed_control(body: &Value, pointer: &str) -> Result<Value, String> {
    let mut changed = body.clone();
    let field = changed
        .pointer_mut(pointer)
        .ok_or("Missing render control")?;
    let source = field
        .as_str()
        .filter(|s| !s.is_empty() && !s.contains("__REDACTED__"))
        .ok_or("Render control must be captured text")?;
    *field = json!(format!(
        "{source}\nA2Context render control {}",
        digest(body)
    ));
    Ok(changed)
}

pub fn inferred(body: &Value) -> Result<Selection, String> {
    let messages = body["messages"]
        .as_array()
        .ok_or("Auto selection requires chat messages")?;
    let mut fields = vec![];
    for key in ["instructions", "system"] {
        if body[key].is_string() {
            fields.push(format!("/{key}"));
        }
    }
    let mut control = None;
    for (i, message) in messages.iter().enumerate() {
        if message["content"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
        {
            let pointer = format!("/messages/{i}/content");
            match message["role"].as_str() {
                Some("user") => control = Some(pointer),
                Some("system" | "developer") => fields.push(pointer),
                _ => {}
            }
        }
    }
    Ok(Selection {
        fields,
        control: control.ok_or("No user text for the render control")?,
    })
}

/// Render the original twice, a positive control, and independent source omissions.
/// The adapter only renders. The returned measurement retains no prompt text.
pub fn measure(
    mut input: preflight::Request,
    selection: Option<Selection>,
    render: impl FnOnce(&Value) -> Result<RenderedText, String>,
) -> Result<preflight::Request, String> {
    let (_, body, _) = preflight::pending_call(input.clone())?;
    let body = body.ok_or("A rendering check requires a captured request body")?;
    let selection = match selection {
        Some(s) => s,
        None => inferred(&body)?,
    };
    if !pointers_valid(selection.fields.iter().map(String::as_str))
        || selection.fields.contains(&selection.control)
    {
        return Err("Choose 1 to 32 distinct source fields and a separate control".into());
    }
    let mut requests = vec![
        body.clone(),
        body.clone(),
        changed_control(&body, &selection.control)?,
    ];
    for p in &selection.fields {
        let source = body
            .pointer(p)
            .and_then(Value::as_str)
            .ok_or("A source field must contain text")?;
        if source.trim().is_empty() || source.contains("__REDACTED__") {
            return Err("A source field is empty or redacted".into());
        }
        requests.push(removed(&body, p)?);
    }
    let rendered = render(&json!({"version":2,"requests":requests}))?;
    if rendered.prompts.len() != requests.len() {
        return Err("Wrong number of rendered prompts".into());
    }
    let mut outputs = rendered.prompts.into_iter().map(|v| v.map(fingerprint));
    let baseline = outputs
        .next()
        .flatten()
        .ok_or("Renderer rejected the baseline")?;
    let repeat = outputs
        .next()
        .flatten()
        .ok_or("Renderer rejected the repeat")?;
    let control = Trial {
        pointer: selection.control,
        request_sha256: digest(&requests[2]),
        rendered: outputs.next().flatten(),
    };
    let report = Report {
        version: 2,
        renderer: rendered.renderer,
        renderer_sha256: rendered.renderer_sha256,
        request_sha256: digest(&body),
        baseline,
        repeat,
        control,
        removals: selection
            .fields
            .into_iter()
            .zip(&requests[3..])
            .zip(outputs)
            .map(|((pointer, req), rendered)| Trial {
                pointer,
                request_sha256: digest(req),
                rendered,
            })
            .collect(),
    };
    report.inspect(&body, false)?;
    input
        .attributes
        .insert(super::ATTRIBUTE.into(), json!(report));
    Ok(input)
}

impl Report {
    pub(super) fn inspect(&self, body: &Value, details: bool) -> Result<Value, String> {
        let valid = |f: &Fingerprint| {
            valid_hash(&f.sha256)
                && (f.sha256 != self.baseline.sha256 || f.count == self.baseline.count)
        };
        if self.version != 2
            || self.renderer.trim().is_empty()
            || self.renderer.len() > 256
            || !valid_hash(&self.renderer_sha256)
            || self.request_sha256 != digest(body)
            || !valid(&self.baseline)
            || !valid(&self.repeat)
            || !pointers_valid(self.removals.iter().map(|r| r.pointer.as_str()))
            || self.control.request_sha256 != digest(&changed_control(body, &self.control.pointer)?)
            || self.control.rendered.as_ref().is_some_and(|f| !valid(f))
        {
            return Err("Invalid text renderer receipt or request mismatch".into());
        }
        let controlled = self.baseline == self.repeat
            && self
                .control
                .rendered
                .as_ref()
                .is_some_and(|f| f != &self.baseline);
        let mut fields = vec![];
        let mut unchanged = 0;
        let mut unrenderable = 0;
        for trial in &self.removals {
            let source = body
                .pointer(&trial.pointer)
                .and_then(Value::as_str)
                .ok_or("Missing rendered text source")?;
            if source.trim().is_empty()
                || source.contains("__REDACTED__")
                || trial.pointer == self.control.pointer
                || trial.request_sha256 != digest(&removed(body, &trial.pointer)?)
                || trial.rendered.as_ref().is_some_and(|f| !valid(f))
            {
                return Err("Invalid source omission for captured request".into());
            }
            let status = match trial.rendered.as_ref() {
                None => {
                    unrenderable += 1;
                    "unrenderable"
                }
                Some(_) if !controlled => "inconclusive",
                Some(f) if f == &self.baseline => {
                    unchanged += 1;
                    "unchanged"
                }
                Some(_) => "changed",
            };
            if details {
                fields.push(json!({"pointer":trial.pointer,"status":status,"source_sha256":replay::sha256(source.as_bytes()),"rendered_bytes":trial.rendered.as_ref().map(|f|f.count)}));
            }
        }
        let mut view = json!({"unit":"utf8_bytes","tested":self.removals.len(),"unchanged":unchanged,"unrenderable":unrenderable,"controls_passed":controlled});
        if details {
            view["fields"] = json!(fields);
            view["renderer"] = json!(self.renderer);
            view["renderer_sha256"] = json!(self.renderer_sha256);
            view["baseline_bytes"] = json!(self.baseline.count);
            view["control_pointer"] = json!(self.control.pointer);
        }
        Ok(view)
    }
}

impl Captured {
    pub fn verified(&self, call: &Call) -> Option<Value> {
        self.report
            .inspect(&call.recorded_request.as_ref()?.parse().ok()?, true)
            .ok()
    }
}
