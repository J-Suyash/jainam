//! New commercial hashes only; legacy revision/command hashes are untouched.
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{CommercialError, Result};

/// Plain JSON, recursively sorted object keys, retained array order; floats
/// reject. Typed exact decimals are strings. No whitespace or Unicode rewrite.
pub fn canonical<T: Serialize>(value: &T) -> Result<String> {
    fn ordered(value: Value) -> Result<Value> {
        Ok(match value {
            Value::Object(map) => {
                let sorted = map
                    .into_iter()
                    .collect::<std::collections::BTreeMap<_, _>>();
                Value::Object(
                    sorted
                        .into_iter()
                        .map(|(key, value)| Ok((key, ordered(value)?)))
                        .collect::<Result<serde_json::Map<_, _>>>()?,
                )
            }
            Value::Array(values) => {
                Value::Array(values.into_iter().map(ordered).collect::<Result<_>>()?)
            }
            Value::Number(ref number) if !number.is_i64() && !number.is_u64() => {
                return Err(CommercialError::Invalid(
                    "floating-point JSON is forbidden in commercial actions",
                ));
            }
            other => other,
        })
    }
    Ok(serde_json::to_string(&ordered(serde_json::to_value(
        value,
    )?)?)?)
}

/// SHA-256(domain length LE u64 || domain || canonical length LE u64 || JSON).
/// Hash fields are outside the hashed DTO, preventing recursive identity.
pub fn content_hash<T: Serialize>(domain: &str, value: &T) -> Result<String> {
    let canonical = canonical(value)?;
    let mut hasher = Sha256::new();
    for part in [domain.as_bytes(), canonical.as_bytes()] {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}
