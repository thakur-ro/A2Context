use super::{Assessment, Format, Report, Source};
use crate::replay::sha256;
use regex::Regex;
use rusqlite::{
    hooks::{AuthAction, AuthContext, Authorization},
    limits::Limit,
    Connection,
};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    sync::LazyLock,
    time::{Duration, Instant},
};

static CREATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^CREATE\s+TABLE\s+").unwrap());
static SELECT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^SELECT\b").unwrap());
static RENDERED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^Table '([A-Za-z_][A-Za-z0-9_]*)' has columns: (.+), \.$").unwrap()
});
static FIELD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([A-Za-z_][A-Za-z0-9_]*) \(([A-Za-z]+(?:\([0-9]+\))?)\)$").unwrap()
});

fn rendered_ddl(text: &str) -> Option<String> {
    let fields = RENDERED.captures(text)?;
    let mut columns = Vec::new();
    for column in fields[2].split(", ") {
        let parts = FIELD.captures(column)?;
        columns.push(format!(r#""{}" {}"#, &parts[1], &parts[2]));
    }
    Some(format!(
        r#"CREATE TABLE "{}" ({})"#,
        &fields[1],
        columns.join(",")
    ))
}

// Conservative single-statement subset. A semicolon inside a SQL literal also abstains.
fn single(text: &str) -> Option<&str> {
    let text = text.trim();
    let sql = text.strip_suffix(';').unwrap_or(text);
    (!sql.is_empty() && !sql.contains([';', '\0'])).then_some(sql)
}

fn schema_action(ctx: AuthContext<'_>) -> Authorization {
    use AuthAction::*;
    let allowed = matches!(
        ctx.action,
        CreateTable { .. }
            | CreateIndex { .. }
            | Read { .. }
            | Insert {
                table_name: "sqlite_master"
            }
            | Update {
                table_name: "sqlite_master",
                ..
            }
    );
    if ctx.database_name == Some("main") && allowed {
        Authorization::Allow
    } else {
        Authorization::Deny
    }
}

fn query_action(ctx: AuthContext<'_>) -> Authorization {
    use AuthAction::*;
    let ok = match ctx.action {
        Select => true,
        Read { table_name, .. } => !table_name.to_ascii_lowercase().starts_with("sqlite_"),
        Function { function_name } => matches!(
            function_name,
            "count"
                | "min"
                | "max"
                | "sum"
                | "avg"
                | "total"
                | "abs"
                | "round"
                | "lower"
                | "upper"
                | "trim"
                | "substr"
                | "coalesce"
                | "nullif"
                | "like"
                | "date"
                | "strftime"
                | "julianday"
        ),
        _ => false,
    };
    if ok {
        Authorization::Allow
    } else {
        Authorization::Deny
    }
}

fn bounded_connection() -> rusqlite::Result<Connection> {
    let db = Connection::open_in_memory()?;
    db.execute_batch("PRAGMA trusted_schema=OFF")?;
    for (limit, max) in [
        (Limit::SQLITE_LIMIT_SQL_LENGTH, 65536),
        (Limit::SQLITE_LIMIT_LENGTH, 262144),
        (Limit::SQLITE_LIMIT_COLUMN, 256),
        (Limit::SQLITE_LIMIT_EXPR_DEPTH, 64),
        (Limit::SQLITE_LIMIT_COMPOUND_SELECT, 16),
        (Limit::SQLITE_LIMIT_VDBE_OP, 32768),
        (Limit::SQLITE_LIMIT_VARIABLE_NUMBER, 1024),
        (Limit::SQLITE_LIMIT_ATTACHED, 0),
    ] {
        db.set_limit(limit, max)?;
    }
    let start = Instant::now();
    db.progress_handler(
        500,
        Some(move || start.elapsed() > Duration::from_millis(100)),
    );
    Ok(db)
}

fn add_table(
    db: &Connection,
    ddl: &str,
    known: &BTreeSet<String>,
) -> Option<(String, Vec<String>)> {
    db.authorizer(Some(schema_action));
    let created = db.execute(ddl, []);
    db.authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
    created.ok()?;
    let mut names = db
        .prepare("SELECT name FROM sqlite_schema WHERE type='table' AND name NOT GLOB 'sqlite_*'")
        .ok()?;
    let mut rows = names.query([]).ok()?;
    let mut added = None;
    while let Some(row) = rows.next().ok()? {
        let name: String = row.get(0).ok()?;
        if !known.contains(&name) && added.replace(name).is_some() {
            return None;
        }
    }
    let name = added?;
    let mut statement = db.prepare("SELECT name FROM pragma_table_xinfo(?)").ok()?;
    let columns = statement
        .query_map([&name], |row| row.get(0))
        .ok()?
        .collect::<rusqlite::Result<_>>()
        .ok()?;
    Some((name, columns))
}

pub(super) fn assess(
    request: &Value,
    sql: &str,
    sources: &[Source],
) -> Result<Report, &'static str> {
    let original = sql;
    let sql = single(sql)
        .filter(|s| original.len() <= 8192 && SELECT.is_match(s))
        .ok_or("unsupported_query")?;
    if sources.is_empty() || sources.len() > 32 {
        return Err("catalog_coverage");
    }
    let db = bounded_connection().map_err(|_| "compiler_unavailable")?;
    let mut known = BTreeSet::new();
    let mut tables = Vec::new();
    let mut columns = Vec::new();
    let mut total = 0;
    for (i, source) in sources.iter().enumerate() {
        if sources[..i].iter().any(|prior| {
            prior.fragment.pointer == source.fragment.pointer
                && !prior
                    .fragment
                    .text_range
                    .disjoint(source.fragment.text_range)
        }) {
            return Err("overlapping_sources");
        }
        source.fragment.validate().map_err(|_| "unbound_source")?;
        let text = source.fragment.text(request).ok_or("unbound_source")?;
        total += text.len();
        if total > 65536 {
            return Err("catalog_limit");
        }
        if sha256(text.as_bytes()) != source.sha256 {
            return Err("source_digest_mismatch");
        }
        let rendered;
        let ddl = match source.format {
            Format::LlamaIndexTable => {
                rendered = rendered_ddl(text).ok_or("unsupported_catalog")?;
                &rendered
            }
            Format::CreateTable => single(text)
                .filter(|s| CREATE.is_match(s))
                .ok_or("unsupported_catalog")?,
        };
        let (name, fields) = add_table(&db, ddl, &known).ok_or("unsupported_catalog")?;
        known.insert(name.clone());
        tables.push(name);
        columns.push(fields);
    }
    db.authorizer(Some(query_action));
    let mut spelling_alternative = None;
    let assessment = match db.prepare(sql) {
        Ok(stmt) if stmt.readonly() => Assessment::Prepared,
        Err(error) => {
            let msg = match &error {
                rusqlite::Error::SqlInputError { msg, .. } => Some(msg.as_str()),
                rusqlite::Error::SqliteFailure(_, msg) => msg.as_deref(),
                _ => None,
            };
            let column = msg
                .and_then(|s| s.strip_prefix("no such column: "))
                .ok_or("unsupported_or_invalid_query")?;
            spelling_alternative = super::spelling::alternative(&db, sql, column, &error, &columns)
                .map(|mut alternative| {
                    let start = original.len() - original.trim_start().len();
                    let mut query = original.to_owned();
                    query.replace_range(start..start + sql.len(), &alternative.query);
                    alternative.query = query;
                    alternative
                });
            let bare = column.rsplit('.').next().unwrap_or(column);
            let declared_in = columns
                .iter()
                .enumerate()
                .filter_map(|(i, fields)| {
                    fields
                        .iter()
                        .any(|c| c.eq_ignore_ascii_case(bare))
                        .then_some(i)
                })
                .collect();
            Assessment::UnknownColumn {
                column: column.to_owned(),
                declared_in,
            }
        }
        _ => return Err("unsupported_query"),
    };
    Ok(Report {
        assessment,
        tables,
        spelling_alternative,
    })
}
