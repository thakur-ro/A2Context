use regex::Regex;
use std::sync::LazyLock;
pub(super) static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\w+").unwrap());

pub(super) struct Words {
    pub(super) keys: Vec<String>,
    bytes: Vec<[usize; 2]>,
}

impl Words {
    pub(super) fn new(text: &str) -> Self {
        let (keys, bytes) = WORD
            .find_iter(text)
            .map(|m| (m.as_str().to_lowercase(), [m.start(), m.end()]))
            .unzip();
        Self { keys, bytes }
    }

    pub(super) fn span(&self, i: usize, count: usize) -> [usize; 2] {
        [self.bytes[i][0], self.bytes[i + count - 1][1]]
    }
}
