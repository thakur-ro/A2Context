//! Match changed output text to a scalar in a single appended tool record.
use super::whole_field;
use crate::replay::record_fields::Fields;
use serde_json::{json, value::RawValue, Value};

fn witness(payload: &str, rows: &[&RawValue], token: &str) -> Option<Value> {
    let mut found = None;
    for row in rows {
        if row.get().len() > 2048 {
            return None;
        }
        let Fields(fields) = serde_json::from_str(row.get()).ok()?;
        for (name, raw) in fields {
            let literal = raw.get();
            let text = if let Some(s) = literal.strip_prefix('"').and_then(|v| v.strip_suffix('"'))
            {
                if s.contains('\\') {
                    return None;
                }
                s
            } else if literal.starts_with(['{', '[']) {
                return None;
            } else {
                literal
            };
            for (i, _) in text.match_indices(token) {
                if whole_field(&text[..i], token, &text[i + token.len()..]) {
                    if found.is_some() {
                        return None;
                    }
                    let start = text.as_ptr() as usize - payload.as_ptr() as usize + i;
                    found = Some(
                        json!({"field":name,"row":row.get(),"bytes":[start,start+token.len()]}),
                    );
                }
            }
        }
    }
    found
}

pub(super) fn evidence(before: &str, after: &str, old: &str, new: &str) -> Option<Value> {
    if before.len() > 32768 || after.len() > 32768 || before.contains(new) {
        return None;
    }
    let original: Vec<&RawValue> = serde_json::from_str(before).ok()?;
    let edited: Vec<&RawValue> = serde_json::from_str(after).ok()?;
    if original.is_empty()
        || original.len() > 32
        || edited.len() != original.len() + 1
        || !original
            .iter()
            .zip(&edited)
            .all(|(a, b)| a.get() == b.get())
    {
        return None;
    }
    let added = &edited[original.len()..];
    Some(json!({"original":witness(before,&original,old)?, "added":witness(after,added,new)?}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn binds_the_added_value_only_when_prior_records_and_field_locations_are_unambiguous() {
        let before = r#"[{"city":"Montréal","range":"28–40"}]"#;
        let row = r#"{"city":"Québec","range":"52–89"}"#;
        let after = format!("{},{row}]", &before[..before.len() - 1]);
        let proof = evidence(before, &after, "40", "89").unwrap();
        let span = &proof["added"]["bytes"];
        assert_eq!(
            &after.as_bytes()
                [span[0].as_u64().unwrap() as usize..span[1].as_u64().unwrap() as usize],
            b"89"
        );
        for invalid in [
            after.replace("28–40", "27–40"),
            after.replace("52–89", "52–189"),
            after.replace("52–89", "52–89.5"),
            after.replace("52–89", "89–89"),
            after.replace("52–89", "52–89\",\"range\":\"89"),
            after.replace(row, &format!("{row},{row}")),
        ] {
            assert!(evidence(before, &invalid, "40", "89").is_none());
        }
    }
}
