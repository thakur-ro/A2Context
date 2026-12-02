//! Recognize a direct request for a recent record, preserving an explicit inclusive or exclusive cutoff.
use a2context::dated_record::iso_day;
use regex::Regex;
use std::sync::LazyLock;

static RECENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(latest|most recent|newest|last available)\b").unwrap());
static DAYS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b[0-9]{4}-[0-9]{2}-[0-9]{2}\b").unwrap());
static BOUND: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(on or before|before) (that date|[0-9]{4}-[0-9]{2}-[0-9]{2})$").unwrap()
});
static UNSUPPORTED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(not|never|ignore|except|exclude|rather|instead|without|oldest|earliest|previous|second|prior|before|after|since|until|between|during|as of|as at|up to|last week|last month|last year|ago|yesterday|under|over|above|below|greater|less|only if|don[’']?t|january|february|march|april|may|june|july|august|september|october|november|december|week|month|quarter|year)\b|[<>=]").unwrap()
});
static TERMS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\pL\pN]+").unwrap());

pub(super) fn intent(question: &str) -> Option<(String, String)> {
    let text = question.trim_end_matches(['.', '?', '!', ' ']);
    let clause = text.rsplit(['.', '?', '!']).next()?.trim();
    if RECENT.find_iter(clause).count() != 1 {
        return None;
    }
    let (request, ceiling) = if let Some(m) = BOUND.captures(clause) {
        let mut days = DAYS.find_iter(text);
        let date = iso_day(days.next()?.as_str())?;
        if days.next().is_some() {
            return None;
        }
        let bound = if m[1].eq_ignore_ascii_case("before") {
            date.previous_day()?
        } else {
            date
        };
        (&clause[..m.get(0)?.start()], bound.to_string())
    } else {
        if DAYS.is_match(text) || text != clause {
            return None;
        }
        (clause, "9999-12-31".into())
    };
    if UNSUPPORTED.is_match(request) || DAYS.is_match(request) {
        return None;
    }
    Some((request.to_lowercase(), ceiling))
}

// Unrecognized qualifiers must occur in the earlier question too. An earlier record
// for the same station does not establish what qualified as its latest *nighttime* reading.
pub(super) fn comparable(request: &str, earlier: &str, series: &str) -> bool {
    let available = format!("{earlier} {series}").to_lowercase();
    let words: std::collections::BTreeSet<_> =
        TERMS.find_iter(&available).map(|m| m.as_str()).collect();
    TERMS.find_iter(request).all(|m| match m.as_str() {
        "what" | "which" | "is" | "was" | "the" | "a" | "an" | "latest" | "most" | "recent"
        | "newest" | "last" | "available" | "read" | "show" | "give" | "tell" | "me" | "get"
        | "find" | "for" | "from" | "at" | "of" | "on" | "to" | "in" | "this" | "archive"
        | "record" | "entry" | "observation" | "measurement" | "reading" | "number" | "value" => {
            true
        }
        word => words.contains(word),
    })
}
