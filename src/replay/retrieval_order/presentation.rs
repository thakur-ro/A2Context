//! Identify a presentation-only edit by checking the supplied text on both sides.
use super::{document_block, Document};
use crate::replay::{matching::Projection, MatchRule, Matcher, Operation, Replay, Trial, Variant};
use crate::{Call, Run};
use serde_json::{json, Value};

/// Describe a passage edit only when it accounts for every changed byte.
pub fn receipt(
    run: &Run,
    call: &Call,
    report: &Replay,
    variant: &Variant,
) -> Option<(&'static str, Value)> {
    let edit = &variant.intervention;
    if edit.operation != Operation::ReplaceText
        || edit.text_range.is_some()
        || edit.replacement.len() > 512 * 1024
        || edit.replacement.contains("__REDACTED__")
        || call.retrieval.is_some()
        || !run.calls.iter().any(|c| c.retrieval.is_some())
    {
        return None;
    }
    let block = document_block(run, call)?;
    let text = block.request.pointer(&block.pointer)?.as_str()?;
    if block.input_id != edit.context_id || block.pointer != edit.pointer {
        return None;
    }
    let mut detail = json!({"retrieval_call":block.retrieval_call,"pointer":block.pointer,
        "question":block.question,"documents":block.documents.len()});
    let key = if edit.replacement.len() < text.len() {
        let doc = omitted(text, &edit.replacement, &block.documents)?;
        let passage = text.get(doc.bytes[0]..doc.bytes[1])?;
        if passage.contains("__REDACTED__") {
            return None;
        }
        let end = passage
            .char_indices()
            .nth(512)
            .map_or(passage.len(), |(i, _)| i);
        detail["omitted"] = json!({"id":doc.id,"bytes":doc.bytes,"excerpt":&passage[..end],
            "truncated":end < passage.len()});
        "passage_omission"
    } else {
        if text.len() != edit.replacement.len() {
            return None;
        }
        let order = reordered(text, &edit.replacement, &block.documents)?;
        let moves: Vec<_> = order
            .iter()
            .enumerate()
            .filter(|(i, (_, original))| i != original)
            .map(|(i, (start, original))| {
                let doc = &block.documents[*original];
                json!({"id":doc.id,"before":original + 1,"after":i + 1,"before_bytes":doc.bytes,
                    "after_bytes":[start,start + doc.bytes[1] - doc.bytes[0]]})
            })
            .collect();
        if moves.is_empty() {
            return None;
        }
        detail["moved"] = json!(moves);
        "passage_order"
    };
    if let MatchRule::TextCapture { .. } = report.match_rule {
        let matcher = Matcher::new(&report.match_rule, &report.recorded).ok()?;
        detail["readout"] = json!({"baseline":example(&matcher,&report.baseline),"variant":example(&matcher,&variant.trials)});
    }
    Some((key, detail))
}

fn example(matcher: &Matcher<'_>, trials: &[Trial]) -> Option<Value> {
    trials.iter().enumerate().find_map(|(i, trial)| {
        let Trial::Completed {choice} = trial else { return None };
        let Projection::Capture(value) = matcher.project(choice)? else { return None };
        let text = choice.outcome.as_str()?;
        if value.len()>512 || text.contains("__REDACTED__") {return None;}
        let start = (value.as_ptr() as usize).checked_sub(text.as_ptr() as usize)?;
        let end = start.checked_add(value.len())?;
        let before = text.get(..start)?;
        let from = before.char_indices().rev().nth(79).map_or(0, |(n,_)|n);
        let after = text.get(end..)?;
        let to = after.char_indices().nth(120).map_or(after.len(), |(n,_)|n);
        Some(json!({"trial":i+1,"value":value,"bytes":[start,end],"before":&before[from..],"after":&after[..to],
            "leading_ellipsis":from!=0,"trailing_ellipsis":to!=after.len()}))
    })
}

fn omitted<'a>(original: &str, edited: &str, docs: &'a [Document<'a>]) -> Option<&'a Document<'a>> {
    let removed = original.len().checked_sub(edited.len())?;
    let mut candidates = docs.iter().filter(|doc| {
        let [from, to] = doc.bytes;
        to.checked_sub(from) == Some(removed)
            && removed > 0
            && original
                .get(..from)
                .is_some_and(|prefix| edited.starts_with(prefix))
            && original
                .get(to..)
                .is_some_and(|suffix| edited.ends_with(suffix))
    });
    let doc = candidates.next()?;
    candidates.next().is_none().then_some(doc)
}

fn reordered(original: &str, edited: &str, docs: &[Document<'_>]) -> Option<Vec<(usize, usize)>> {
    let mut order = Vec::with_capacity(docs.len());
    for (i, doc) in docs.iter().enumerate() {
        let text = original.get(doc.bytes[0]..doc.bytes[1])?;
        let start = edited.find(text)?;
        if text.is_empty() || edited.rfind(text) != Some(start) {
            return None;
        }
        order.push((start, i));
    }
    order.sort_unstable();
    let mut old_end = 0;
    let mut new_end = 0;
    for (slot, (start, i)) in docs.iter().zip(&order) {
        if original.get(old_end..slot.bytes[0])? != edited.get(new_end..*start)? {
            return None;
        }
        old_end = slot.bytes[1];
        let [lo, hi] = docs[*i].bytes;
        new_end = start + hi - lo;
    }
    (original.get(old_end..)? == edited.get(new_end..)?).then_some(order)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_entire_bound_passage_may_be_removed() {
        let original = "Q é|long|z?";
        let doc = [Document {
            id: "accent",
            bytes: [2, 4],
        }];
        assert_eq!(omitted(original, "Q |long|z?", &doc).unwrap().id, "accent");
        for edited in ["Q long|z?", "X |long|z?", "Q |long|z!", original] {
            assert!(omitted(original, edited, &doc).is_none());
        }
    }

    #[test]
    fn the_content_between_documents_must_stay_in_place() {
        let txt = "Q é|long|z?";
        let docs = [
            Document {
                id: "1",
                bytes: [2, 4],
            },
            Document {
                id: "2",
                bytes: [5, 9],
            },
            Document {
                id: "3",
                bytes: [10, 11],
            },
        ];
        assert_eq!(
            reordered(txt, "Q long|z|é?", &docs),
            Some(vec![(2, 1), (7, 2), (9, 0)])
        );
        for other in ["Q long z|é?", "Q long|z|e?", "Q long|z|é!", "Q long|z|z?"] {
            assert!(reordered(txt, other, &docs).is_none());
        }
    }
}
