//! Compare wording next to a citation with the numbered passages in the received request.
use super::{
    findings::{digest, occurrence, Observation},
    words::Words,
};
use a2context::{
    document_handoffs::request::{request_evidence, Location},
    Call, Run,
};
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    sync::LazyLock,
};

const WINDOW: usize = 5;
static CITATION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[([1-9][0-9]{0,2})\]").unwrap());
static LOCAL_REFERENCE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^[ \t]*(?:\*\*)?\[([1-9][0-9]{0,2})\][ \t]*:").unwrap());
static HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?im)^(?:source|passage|document)[ \t]+[1-9][0-9]{0,2}:[ \t]*\r?$").unwrap()
});
static LABEL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?im)^(?:source|passage|document)[ \t]+([1-9][0-9]{0,2}):[ \t]*\r?\n\z").unwrap()
});

struct Passage<'a> {
    id: &'a str,
    retrieval: &'a str,
    text: &'a str,
    bytes: [usize; 2],
    words: Words,
}

impl Passage<'_> {
    fn receipt(&self, label: usize, pointer: &str) -> Value {
        let mut chars = self.text.chars();
        let mut excerpt = chars.by_ref().take(640).collect::<String>();
        if chars.next().is_some() {
            excerpt.push('…')
        }
        json!({"number":label,"id":self.id,"retrieval_call":self.retrieval,"pointer":pointer,"bytes":self.bytes,"excerpt":excerpt})
    }
}

struct Register<'a> {
    pointer: String,
    question: &'a str,
    passages: BTreeMap<usize, Passage<'a>>,
}

fn register<'a>(run: &'a Run, call: &Call, body: &'a Value) -> Option<Register<'a>> {
    let bound = request_evidence(run, call);
    if bound.source_limit_reached || bound.unordered_retrievals != 0 || bound.sources.len() > 18 {
        return None;
    }
    let mut first_header = usize::MAX;
    let mut pointer = None;
    let mut question = None;
    let mut passages = BTreeMap::new();
    for matched in bound.sources {
        let Location::Unique {
            pointer: path,
            bytes: [start, end],
        } = matched.location
        else {
            return None;
        };
        if pointer.as_ref().is_some_and(|p| p != &path) {
            return None;
        }
        let field = body.pointer(&path)?.as_str()?;
        let text = field.get(start..end)?;
        pointer = Some(path);
        let origin = run.calls.iter().find(|c| c.id == matched.retrieval_call)?;
        if origin
            .context
            .iter()
            .any(|i| i.id == matched.item && i.kind == "retrieval_query")
        {
            if question.replace(text).is_some_and(|prev| prev != text) {
                return None;
            }
            continue;
        }
        let doc = origin
            .retrieval
            .as_ref()?
            .documents
            .iter()
            .find(|d| d.id == matched.item)?;
        let heading = LABEL.captures(&field[..start])?;
        first_header = first_header.min(heading.get(0)?.start());
        let label = heading.get(1)?.as_str().parse().ok()?;
        let p = Passage {
            id: doc.document_identity.as_ref()?.id.as_str(),
            retrieval: &origin.id,
            text,
            bytes: [start, end],
            words: Words::new(text),
        };
        if passages.insert(label, p).is_some() {
            return None;
        }
    }
    if !(2..=16).contains(&passages.len()) {
        return None;
    }
    let pointer = pointer?;
    let tail = body.pointer(&pointer)?.as_str()?.get(first_header..)?;
    if HEADER.find_iter(tail).count() != passages.len() {
        return None;
    }
    Some(Register {
        pointer,
        question: question?,
        passages,
    })
}

pub(super) fn finding(run: &Run, call: &Call) -> Option<Observation> {
    let [decision] = call.decisions.as_slice() else {
        return None;
    };
    let answer = decision.outcome.as_str()?;
    if decision.kind != "model_output"
        || answer.len() > 16384
        || !CITATION.is_match(answer)
        || answer.contains("```")
        || !run.calls.iter().any(|c| c.retrieval.is_some())
    {
        return None;
    }
    let request = call.recorded_request.as_ref()?;
    if request.body.len() > 65536 {
        return None;
    }
    let body: Value = serde_json::from_str(&request.body).ok()?;
    let register = register(run, call, &body)?;
    let q = Words::new(register.question);
    let query: HashSet<_> = q.keys.windows(WINDOW).collect();
    let maps: BTreeMap<_, HashSet<_>> = register
        .passages
        .iter()
        .map(|(n, d)| (*n, d.words.keys.windows(WINDOW).collect()))
        .collect();
    let local_labels: HashSet<_> = LOCAL_REFERENCE
        .captures_iter(answer)
        .map(|definition| definition.extract::<1>().1[0])
        .collect();
    let mut since = 0;
    for citation in CITATION.captures_iter(answer).take(32) {
        let marker = citation.get(0)?;
        let cited: usize = citation[1].parse().ok()?;
        let before = &answer[since..marker.start()];
        since = marker.end();
        let rest = answer[since..]
            .trim_start()
            .trim_start_matches([',', ';', '&'])
            .trim_start();
        let next = rest.strip_prefix("and ").unwrap_or(rest).trim_start();
        if local_labels.contains(&citation[1])
            || next.starts_with('[')
            || answer[since..].trim_start().starts_with(':')
        {
            continue;
        }
        let clause = before.trim_end().trim_end_matches(['.', '?', '!']);
        let start = clause
            .rmatch_indices(['.', '?', '!', '\n'])
            .find(|(i, _)| {
                clause[*i + 1..].starts_with(char::is_whitespace) || clause.as_bytes()[*i] == b'\n'
            })
            .map_or(0, |(i, _)| i + 1);
        let claim = clause[start..].trim();
        let Some(cited_doc) = register.passages.get(&cited) else {
            continue;
        };
        if claim.is_empty() || claim.len() > 1024 {
            continue;
        }
        let words = Words::new(claim);
        let mut owners = BTreeSet::new();
        let mut witness = None;
        for (i, window) in words.keys.windows(WINDOW).enumerate() {
            if query.contains(window)
                || window
                    .iter()
                    .filter(|w| w.chars().count() > 3)
                    .take(2)
                    .count()
                    < 2
            {
                continue;
            }
            for (n, index) in &maps {
                if index.contains(window) {
                    owners.insert(*n);
                    witness.get_or_insert((*n, i));
                }
            }
        }
        let Some((other, i)) = witness else { continue };
        if owners.len() != 1 || other == cited {
            continue;
        }
        let located = &register.passages[&other];
        let key = &words.keys[i..i + WINDOW];
        let mut positions = located
            .words
            .keys
            .windows(WINDOW)
            .enumerate()
            .filter(|(_, w)| *w == key);
        let (j, _) = positions.next()?;
        if positions.next().is_some() {
            continue;
        }
        let mut count = WINDOW;
        while words
            .keys
            .get(i + count)
            .is_some_and(|w| Some(w) == located.words.keys.get(j + count))
        {
            count += 1
        }
        let [a, b] = located.words.span(j, count);
        // A marker already attached to the copied wording can be the source's own note.
        if i + count == words.keys.len()
            && located.text[b..]
                .trim_start_matches(['.', '?', '!'])
                .trim_start()
                .starts_with(marker.as_str())
        {
            continue;
        }
        let [x, y] = words.span(i, count);
        let claim_start = marker.start() - before.len()
            + start
            + (clause[start..].len() - clause[start..].trim_start().len());
        let detail = json!({
            "decision":decision.id,"reply_evidence":decision.evidence,"claim":claim,"claim_bytes":[claim_start,claim_start+claim.len()],
            "citation_bytes":[marker.start(),marker.end()],"cited":cited_doc.receipt(cited,&register.pointer),
            "located":located.receipt(other,&register.pointer),"source_phrase":&located.text[a..b],"source_phrase_bytes":[located.bytes[0]+a,located.bytes[0]+b],
            "reply_phrase_bytes":[claim_start+x,claim_start+y],"sources":[]
        });
        return Some(occurrence(
            "citation_passage",
            json!([
                "cited-words-v1",
                run.source,
                run.organization_id,
                call.model,
                cited_doc.id,
                digest(cited_doc.text),
                located.id,
                digest(located.text)
            ]),
            call,
            detail,
        ));
    }
    None
}
