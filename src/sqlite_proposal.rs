//! Prepare a proposed SQLite SELECT against table descriptions bound to exact request bytes.
//! This check works on an empty in-memory catalog and never steps the proposed statement.

mod catalog;
mod spelling;

use crate::RequestFragment;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    CreateTable,
    LlamaIndexTable,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub format: Format,
    pub fragment: RequestFragment,
    /// Digest of the UTF-8 bytes emitted by the schema renderer.
    pub sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    pub request: Value,
    /// The SQL about to be passed to the database driver.
    pub sql: String,
    pub sources: Vec<Source>,
}

#[derive(Debug, Serialize, PartialEq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Assessment {
    Prepared,
    UnknownColumn {
        column: String,
        /// Indexes into the submitted source list for tables declaring this column.
        declared_in: Vec<usize>,
    },
    Unassessed {
        reason: &'static str,
    },
}

#[derive(Debug, Serialize)]
pub struct SpellingAlternative {
    pub column: String,
    pub source_index: usize,
    /// A read-only statement that prepared successfully on the captured schema.
    pub query: String,
}

#[derive(Debug, Serialize)]
pub struct Report {
    #[serde(flatten)]
    pub assessment: Assessment,
    /// Table names in the order of the verified source fragments.
    pub tables: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spelling_alternative: Option<SpellingAlternative>,
}

pub fn check(request: &Value, sql: &str, sources: &[Source]) -> Report {
    match catalog::assess(request, sql, sources) {
        Ok(report) => report,
        Err(reason) => Report {
            assessment: Assessment::Unassessed { reason },
            tables: Vec::new(),
            spelling_alternative: None,
        },
    }
}
