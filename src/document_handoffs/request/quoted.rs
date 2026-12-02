//! Locate source bytes written inside a standalone, one-string list in a prompt.

pub(super) struct QuotedText {
    pub field: usize,
    start: usize,
    pub decoded: String,
    // Each supported escape consumes one more byte in the request than in the source.
    after_escapes: Vec<usize>,
}

impl QuotedText {
    fn offset(&self, decoded_byte: usize) -> usize {
        self.start
            + decoded_byte
            + self
                .after_escapes
                .partition_point(|&end| end <= decoded_byte)
    }

    pub fn encoded_range(&self, start: usize, len: usize) -> Option<[usize; 2]> {
        let bytes = [self.offset(start), self.offset(start + len)];
        (bytes[1] - bytes[0] != len).then_some(bytes)
    }
}

fn parse(line: &str, field: usize, offset: usize) -> Option<QuotedText> {
    let trimmed = line.trim();
    let literal = trimmed.strip_prefix('[')?.strip_suffix(']')?.trim();
    let quote = literal.chars().next()?;
    if !matches!(quote, '\'' | '"') {
        return None;
    }
    let content = literal.strip_prefix(quote)?.strip_suffix(quote)?;
    if !content.contains('\\') {
        return None;
    }
    let mut decoded = String::with_capacity(content.len());
    let mut after_escapes = Vec::new();
    let mut chars = content.chars();
    while let Some(ch) = chars.next() {
        match ch {
            ch if ch == quote => return None,
            '\\' => {
                let ch = match chars.next()? {
                    ch @ ('\\' | '\'' | '"') => ch,
                    'r' => '\r',
                    'n' => '\n',
                    't' => '\t',
                    _ => return None,
                };
                decoded.push(ch);
                after_escapes.push(decoded.len());
            }
            ch => decoded.push(ch),
        }
    }
    Some(QuotedText {
        field,
        start: offset + line.find(literal)? + quote.len_utf8(),
        decoded,
        after_escapes,
    })
}

pub(super) fn fields(fields: &[(String, &str)]) -> Vec<QuotedText> {
    let mut items = Vec::new();
    for (index, (_, value)) in fields.iter().enumerate() {
        if !value.contains('\\') {
            continue;
        }
        let mut offset = 0;
        for line in value.split_inclusive('\n') {
            if let Some(item) = parse(line, index, offset) {
                items.push(item);
            }
            offset += line.len();
        }
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reports_bytes_in_the_received_field() {
        let field = "pré\r\n  ['left\\nCafé\\'s right\\tend']\r\nquestion";
        let items = fields(&[(String::new(), field)]);
        let [item] = items.as_slice() else {
            panic!("expected one encoded item")
        };
        for source in ["left\nCafé's", "Café's right\t", "\t"] {
            let start = item.decoded.find(source).unwrap();
            let [lo, hi] = item.encoded_range(start, source.len()).unwrap();
            assert_eq!(
                &field[lo..hi],
                source
                    .replace('\n', "\\n")
                    .replace('\'', "\\'")
                    .replace('\t', "\\t")
            );
        }
        assert!(item
            .encoded_range(item.decoded.find("right").unwrap(), 5)
            .is_none());
    }

    #[test]
    fn requires_a_whole_supported_list_literal() {
        for text in [
            r"say ['a\nb']",
            r"['a\nb','other']",
            r"['bad\x31']",
            r"['a\nb'] other",
        ] {
            assert!(fields(&[(String::new(), text)]).is_empty());
        }
    }
}
