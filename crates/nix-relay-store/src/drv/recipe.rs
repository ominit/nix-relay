use super::Derivation;

const HASH_LENGTH: usize = 16;

impl Derivation {
    pub fn recipe(&self) -> String {
        let mut hasher = blake3::Hasher::new();
        let mut add = |bytes: &[u8]| {
            for_each_lasting(bytes, |part| {
                hasher.update(part);
            });
            hasher.update(&[0]);
        };
        add(self.system.as_bytes());
        add(&self.builder);
        for arg in &self.args {
            add(arg);
        }
        add(&[]);
        for (name, value) in &self.env {
            add(name);
            add(value);
        }
        let mut hash = hasher.finalize().to_hex().to_string();
        hash.truncate(HASH_LENGTH);
        hash
    }
}

fn for_each_lasting(bytes: &[u8], mut each: impl FnMut(&[u8])) {
    for part in bytes.chunk_by(|a, b| is_word(*a) == is_word(*b)) {
        if is_version(part) {
            each(b"*");
            continue;
        }
        for piece in part.split_inclusive(|&byte| byte == b'.') {
            let word = piece.strip_suffix(b".").unwrap_or(piece);
            each(if is_hash(word) { b"*" } else { piece });
        }
    }
}

const fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'.'
}

fn is_hash(word: &[u8]) -> bool {
    word.len() >= HASH_LENGTH
        && word.iter().all(u8::is_ascii_alphanumeric)
        && word.iter().any(u8::is_ascii_digit)
}

fn is_version(word: &[u8]) -> bool {
    word.contains(&b'.')
        && word.first().is_some_and(u8::is_ascii_digit)
        && word.last().is_some_and(u8::is_ascii_digit)
}

#[cfg(test)]
mod tests;
