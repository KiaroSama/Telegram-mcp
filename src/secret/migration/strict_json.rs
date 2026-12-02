use serde::de::DeserializeOwned;
use std::collections::BTreeSet;

pub(in crate::secret) fn from_slice<T: DeserializeOwned>(bytes: &[u8]) -> serde_json::Result<T> {
    // Check the original key spellings before serde can collapse object entries.
    // The normal deserializer still owns all JSON syntax and numeric value handling.
    let mut objects = Vec::<BTreeSet<String>>::new();
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        index += 1;
        match byte {
            b'{' => {
                if objects.len() == 128 {
                    return Err(invalid());
                }
                objects.push(BTreeSet::new());
            }
            b'}' => {
                objects.pop();
            }
            b'"' => {
                let start = index - 1;
                loop {
                    match bytes.get(index) {
                        Some(b'\\') => index += 2,
                        Some(b'"') => {
                            index += 1;
                            break;
                        }
                        Some(_) => index += 1,
                        None => return Err(invalid()),
                    }
                }
                let following = bytes[index..]
                    .iter()
                    .find(|byte| !byte.is_ascii_whitespace());
                if following == Some(&b':')
                    && let Some(keys) = objects.last_mut()
                {
                    let key: String = serde_json::from_slice(&bytes[start..index])?;
                    if !canonical_key(&key) || !keys.insert(key) {
                        return Err(invalid());
                    }
                }
            }
            _ => {}
        }
    }
    serde_json::from_slice(bytes)
}

fn canonical_key(key: &str) -> bool {
    let trimmed = key.trim();
    let digits = trimmed.strip_prefix(['+', '-']).unwrap_or(trimmed);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return true;
    }
    key == trimmed
        && !key.starts_with('+')
        && key != "-0"
        && (digits.len() == 1 || !digits.starts_with('0'))
}

fn invalid() -> serde_json::Error {
    <serde_json::Error as serde::de::Error>::custom("Ambiguous secret-chat custody JSON")
}
