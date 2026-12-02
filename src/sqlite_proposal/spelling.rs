//! Ask the compiler whether one uniquely matched column spelling resolves the proposal.
use super::SpellingAlternative;
use rusqlite::{Connection, Error};

fn spelling(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '_' | '-'))
        .flat_map(char::to_lowercase)
        .collect()
}

fn offset(error: &Error, name: &str) -> Option<usize> {
    match error {
        Error::SqlInputError { msg, offset, .. }
            if msg.strip_prefix("no such column: ") == Some(name) =>
        {
            usize::try_from(*offset).ok()
        }
        _ => None,
    }
}

pub(super) fn alternative(
    db: &Connection,
    sql: &str,
    column: &str,
    error: &Error,
    schema: &[Vec<String>],
) -> Option<SpellingAlternative> {
    let mut at = offset(error, column)?;
    if !column.chars().all(|c| c.is_alphanumeric() || c == '_') {
        return None;
    }
    let key = spelling(column);
    let mut matches = schema.iter().enumerate().flat_map(|(i, cols)| {
        cols.iter()
            .filter(|c| spelling(c) == key)
            .map(move |c| (i, c))
    });
    let (source_index, name) = matches.next()?;
    if matches.next().is_some() || name.eq_ignore_ascii_case(column) || name.contains(']') {
        return None;
    }
    // SQLite brackets always denote an identifier, even when a table lacks the column.
    let mut query = sql.to_owned();
    for _ in 0..8 {
        if !query.get(at..)?.starts_with(column) {
            return None;
        }
        query.replace_range(at..at + column.len(), &format!("[{name}]"));
        if query.len() > 8192 {
            return None;
        }
        match db.prepare(&query) {
            Ok(stmt) if stmt.readonly() => {
                return Some(SpellingAlternative {
                    query: query.clone(),
                    column: name.clone(),
                    source_index,
                })
            }
            Err(next) => at = offset(&next, column)?,
            _ => return None,
        }
    }
    None
}
