//! Map source text through common HTML and XML escapes in a received text field.

const MAX_ENTITY_BYTES: usize = 9;

pub(super) struct EscapedText {
    pub field: usize,
    pub decoded: String,
    // Each entry records the decoded end of an entity and the cumulative byte difference.
    after_entities: Vec<(usize, usize)>,
}

impl EscapedText {
    fn offset(&self, decoded_byte: usize) -> usize {
        let count = self
            .after_entities
            .partition_point(|&(end, _)| end <= decoded_byte);
        decoded_byte
            + self.after_entities[..count]
                .last()
                .map_or(0, |&(_, extra)| extra)
    }

    pub fn encoded_range(&self, start: usize, len: usize) -> Option<[usize; 2]> {
        let bytes = [self.offset(start), self.offset(start + len)];
        (bytes[1] - bytes[0] != len).then_some(bytes)
    }
}

fn decode(entity: &str) -> Option<char> {
    let ch = match entity {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        numeric => {
            let digits = numeric.strip_prefix('#')?;
            let (digits, radix) = digits
                .strip_prefix(['x', 'X'])
                .map_or((digits, 10), |hex| (hex, 16));
            if !digits.as_bytes().first()?.is_ascii_hexdigit() {
                return None;
            }
            let value = u32::from_str_radix(digits, radix).ok()?;
            char::from_u32(value)?
        }
    };
    matches!(ch, '&' | '<' | '>' | '"' | '\'').then_some(ch)
}

fn parse(field: usize, value: &str) -> Option<EscapedText> {
    let mut rest = value;
    let mut decoded = String::with_capacity(value.len());
    let mut after_entities = Vec::new();
    while let Some(start) = rest.find('&') {
        decoded.push_str(&rest[..start]);
        rest = &rest[start..];
        let end = rest
            .bytes()
            .take(MAX_ENTITY_BYTES)
            .position(|byte| byte == b';');
        if let Some((end, ch)) = end.and_then(|end| decode(&rest[1..end]).map(|ch| (end, ch))) {
            decoded.push(ch);
            rest = &rest[end + 1..];
            after_entities.push((decoded.len(), value.len() - rest.len() - decoded.len()));
        } else {
            decoded.push('&');
            rest = &rest[1..];
        }
    }
    if after_entities.is_empty() {
        return None;
    }
    decoded.push_str(rest);
    Some(EscapedText {
        field,
        decoded,
        after_entities,
    })
}

pub(super) fn fields(fields: &[(String, &str)]) -> Vec<EscapedText> {
    fields
        .iter()
        .enumerate()
        .filter(|(_, (_, value))| value.contains('&'))
        .filter_map(|(field, (_, value))| parse(field, value))
        .collect()
}
