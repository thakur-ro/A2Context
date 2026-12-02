use super::Choice;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{borrow::Cow, collections::BTreeSet};

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MatchRule {
    #[default]
    Exact,
    KindAndLabel,
    ToolCount,
    OutcomeFields {
        pointers: Vec<String>,
    },
    TextCapture {
        pattern: String,
    },
    TextPresence {
        pattern: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        first_words: Option<usize>,
    },
}

impl MatchRule {
    pub(crate) fn is_exact(&self) -> bool {
        matches!(self, Self::Exact)
    }

    pub(crate) fn normalized(&self) -> Self {
        let mut rule = self.clone();
        if let Self::OutcomeFields { pointers } = &mut rule {
            pointers.sort_unstable();
        }
        rule
    }
}

pub(super) struct Matcher<'a> {
    reference: &'a Choice,
    comparison: Comparison<'a>,
}

enum Comparison<'a> {
    Exact,
    KindAndLabel,
    ToolCount(usize),
    OutcomeFields {
        pointers: &'a [String],
        expected: Vec<Value>,
    },
    TextPresence {
        predicate: Presence,
        expected: bool,
    },
    TextCapture {
        regex: Regex,
        expected: &'a str,
    },
}

#[derive(Debug, PartialEq, Eq, Hash)]
pub(super) enum Projection<'a> {
    Label,
    Count(usize),
    Exact(&'a Value),
    Fields(Vec<Value>),
    Capture(&'a str),
    Presence(bool),
}

struct Presence {
    regex: Regex,
    first_words: Option<usize>,
}

impl Presence {
    fn new(pattern: &str, first_words: Option<usize>) -> Result<Self, String> {
        if first_words == Some(0) {
            return Err("text_presence requires a positive first_words limit".into());
        }
        let regex =
            Regex::new(pattern).map_err(|e| format!("invalid text_presence pattern: {e}"))?;
        if regex.is_match("") {
            return Err("text_presence pattern must require text".into());
        }
        Ok(Self { regex, first_words })
    }

    fn measure(&self, outcome: &Value) -> Option<bool> {
        let text = outcome.as_str()?;
        Some(match self.first_words {
            Some(n) => self.regex.is_match(
                &text
                    .split_whitespace()
                    .take(n)
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
            None => self.regex.is_match(text),
        })
    }
}

impl<'a> Matcher<'a> {
    pub(super) fn new(rule: &'a MatchRule, reference: &'a Choice) -> Result<Self, String> {
        let comparison = match rule {
            MatchRule::Exact => Comparison::Exact,
            MatchRule::KindAndLabel => Comparison::KindAndLabel,
            MatchRule::ToolCount => Comparison::ToolCount(
                reference
                    .tool_count()
                    .ok_or("tool_count requires a completed chat choice")?,
            ),
            MatchRule::OutcomeFields { pointers } => {
                let mut seen = BTreeSet::new();
                if pointers.is_empty()
                    || !pointers
                        .iter()
                        .all(|pointer| valid_pointer(pointer) && seen.insert(pointer))
                {
                    return Err(
                        "outcome_fields requires distinct JSON Pointers to reference fields".into(),
                    );
                }
                let outcome = structured_outcome(&reference.outcome)
                    .ok_or("outcome_fields requires a reference JSON object or array")?;
                let expected = pointers
                    .iter()
                    .map(|pointer| {
                        outcome
                            .pointer(pointer)
                            .cloned()
                            .ok_or_else(|| format!("reference outcome has no field {pointer}"))
                    })
                    .collect::<Result<_, _>>()?;
                Comparison::OutcomeFields { pointers, expected }
            }
            MatchRule::TextPresence {
                pattern,
                first_words,
            } => {
                let predicate = Presence::new(pattern, *first_words)?;
                let expected = predicate
                    .measure(&reference.outcome)
                    .ok_or("text_presence requires a recorded text outcome")?;
                Comparison::TextPresence {
                    predicate,
                    expected,
                }
            }
            MatchRule::TextCapture { pattern } => {
                let regex = Regex::new(pattern)
                    .map_err(|error| format!("invalid text_capture pattern: {error}"))?;
                if regex.captures_len() != 2 {
                    return Err("text_capture requires exactly one capture group".into());
                }
                let expected = reference.outcome.as_str().and_then(|text| unique_capture(&regex, text))
                    .ok_or("text_capture must extract exactly one nonempty value from the reference outcome")?;
                Comparison::TextCapture { regex, expected }
            }
        };
        Ok(Self {
            reference,
            comparison,
        })
    }

    pub(super) fn compare(&self, choice: &Choice) -> Option<bool> {
        if let Comparison::ToolCount(expected) = self.comparison {
            return Some(choice.tool_count()? == expected);
        }
        if choice.kind == "tool_calls" {
            choice.tool_count()?;
        }
        if choice.kind != self.reference.kind || choice.label != self.reference.label {
            return Some(false);
        }
        match &self.comparison {
            Comparison::Exact => Some(choice.outcome == self.reference.outcome),
            Comparison::KindAndLabel => Some(true),
            Comparison::ToolCount(_) => unreachable!(),
            Comparison::OutcomeFields { pointers, expected } => {
                let outcome = structured_outcome(&choice.outcome)?;
                let mut matches = true;
                for (pointer, expected) in pointers.iter().zip(expected) {
                    matches &= outcome.pointer(pointer)? == expected;
                }
                Some(matches)
            }
            Comparison::TextPresence {
                predicate,
                expected,
            } => Some(predicate.measure(&choice.outcome)? == *expected),
            Comparison::TextCapture { regex, expected } => {
                Some(unique_capture(regex, choice.outcome.as_str()?)? == *expected)
            }
        }
    }

    pub(super) fn project<'choice>(&self, choice: &'choice Choice) -> Option<Projection<'choice>> {
        if matches!(self.comparison, Comparison::ToolCount(_)) {
            return choice.tool_count().map(Projection::Count);
        }
        if choice.kind == "tool_calls" {
            choice.tool_count()?;
        }
        let same_label = choice.kind == self.reference.kind && choice.label == self.reference.label;
        match &self.comparison {
            Comparison::Exact => Some(Projection::Exact(&choice.outcome)),
            Comparison::OutcomeFields { pointers, .. } if same_label => {
                let outcome = structured_outcome(&choice.outcome)?;
                let fields = pointers
                    .iter()
                    .map(|pointer| outcome.pointer(pointer).cloned());
                Some(Projection::Fields(fields.collect::<Option<_>>()?))
            }
            Comparison::TextPresence { predicate, .. } if same_label => {
                Some(Projection::Presence(predicate.measure(&choice.outcome)?))
            }
            Comparison::TextCapture { regex, .. } if same_label => Some(Projection::Capture(
                unique_capture(regex, choice.outcome.as_str()?)?,
            )),
            _ => Some(Projection::Label),
        }
    }
}

pub(crate) fn valid_pointer(pointer: &str) -> bool {
    pointer.starts_with('/')
        && pointer
            .split('~')
            .skip(1)
            .all(|suffix| suffix.starts_with(['0', '1']))
}

pub(super) fn structured_outcome(value: &Value) -> Option<Cow<'_, Value>> {
    if value.is_object() || value.is_array() {
        return Some(Cow::Borrowed(value));
    }
    let decoded = serde_json::from_str::<Value>(value.as_str()?).ok()?;
    (decoded.is_object() || decoded.is_array()).then_some(Cow::Owned(decoded))
}

fn unique_capture<'a>(regex: &Regex, text: &'a str) -> Option<&'a str> {
    let mut matches = regex.captures_iter(text);
    let captured = matches.next()?.get(1)?.as_str();
    (!captured.is_empty() && matches.next().is_none()).then_some(captured)
}
