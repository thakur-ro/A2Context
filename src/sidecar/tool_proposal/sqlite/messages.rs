//! Bind a self-contained SQLite schema message to the text received by the model.
use crate::sidecar::findings::digest;
use a2context::sqlite_proposal::{Format, Source};
use a2context::{RequestFragment, TextRange};
use serde_json::Value;

fn definitions(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    if trimmed.get(..12)?.eq_ignore_ascii_case("CREATE TABLE") {
        return Some(trimmed);
    }
    let (heading, ddl) = trimmed.split_once('\n')?;
    matches!(
        heading.trim().to_ascii_lowercase().as_str(),
        "schema:"
            | "database schema:"
            | "sqlite schema:"
            | "sqlite database schema:"
            | "connected sqlite database schema:"
    )
    .then_some(ddl.trim())
}

pub(super) fn sources(body: &Value) -> Option<Vec<Source>> {
    let messages = body.get("messages")?.as_array()?;
    let mut bound = Vec::new();
    for (index, msg) in messages.iter().enumerate() {
        if !matches!(msg["role"].as_str(), Some("system" | "developer")) {
            continue;
        }
        let Some(text) = msg["content"].as_str() else {
            continue;
        };
        let Some(schema) = definitions(text) else {
            continue;
        };
        if text.len() > 65536 || schema.is_empty() {
            return None;
        }
        // The schema occupies the end of the message, even if the heading repeats a word.
        let mut offset = text.trim_end().len() - schema.len();
        for statement in schema.split_inclusive(';') {
            let ddl = statement.trim();
            if bound.len() == 32 || !ddl.get(..12)?.eq_ignore_ascii_case("CREATE TABLE") {
                return None;
            }
            let start_byte = offset + statement.len() - statement.trim_start().len();
            bound.push(Source {
                format: Format::CreateTable,
                fragment: RequestFragment {
                    pointer: format!("/messages/{index}/content"),
                    text_range: TextRange {
                        start_byte,
                        end_byte: start_byte + ddl.len(),
                    },
                },
                sha256: digest(ddl),
            });
            offset += statement.len();
        }
    }
    (!bound.is_empty()).then_some(bound)
}
