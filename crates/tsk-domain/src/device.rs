//! What a board knows a paired device by: its role, and the secret both sides hold a part of.

use serde::{de, Deserialize, Deserializer, Serialize, Serializer};

/// What a device may do on the board, from least to most: each may do what the one before it may.
/// Home decides it when it makes the pairing code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    ReadOnly,
    Worker,
    Editor,
    Owner,
}

impl Role {
    pub const ALL: [Self; 4] = [Self::ReadOnly, Self::Worker, Self::Editor, Self::Owner];

    pub fn key(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::Worker => "worker",
            Self::Editor => "editor",
            Self::Owner => "owner",
        }
    }

    pub fn parse(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|role| role.key() == word)
    }
}

/// 256 bits that never show in a log or an error: `Debug` hides them, there is no `Display`, and
/// a text that does not read as one is not quoted back.
#[derive(Clone)]
pub struct Secret([u8; 32]);

impl Secret {
    pub fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// 64 lower case hex digits, for a private file or a message.
    pub fn to_hex(&self) -> String {
        self.0.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    pub fn from_hex(text: &str) -> Option<Self> {
        let digits = text.as_bytes();
        if digits.len() != 64 {
            return None;
        }
        let digit = |byte: u8| char::from(byte).to_digit(16).map(|digit| digit as u8);
        let mut bytes = [0; 32];
        for (byte, pair) in bytes.iter_mut().zip(digits.chunks_exact(2)) {
            *byte = digit(pair[0])? << 4 | digit(pair[1])?;
        }
        Some(Self(bytes))
    }
}

/// Every byte is looked at, so the time taken says nothing about where two differ.
impl PartialEq for Secret {
    fn eq(&self, other: &Self) -> bool {
        let pairs = self.0.iter().zip(&other.0);
        std::hint::black_box(pairs.fold(0, |differs, (a, b)| differs | (a ^ b))) == 0
    }
}

impl Eq for Secret {}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

impl Serialize for Secret {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::from_hex(&text).ok_or_else(|| de::Error::custom("not 64 hex digits"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_role_reads_back_from_its_own_name_only() {
        for role in Role::ALL {
            assert_eq!(Role::parse(role.key()), Some(role));
            assert_eq!(
                serde_json::to_value(role).expect("json"),
                serde_json::json!(role.key())
            );
        }
        for word in ["", "Owner", "admin", "read_only"] {
            assert_eq!(Role::parse(word), None, "{word}");
        }
    }

    #[test]
    fn a_secret_reads_back_and_shows_nowhere() {
        let secret = Secret::new(std::array::from_fn(|at| at as u8 * 7));
        let hex = secret.to_hex();
        assert_eq!(Secret::from_hex(&hex), Some(secret.clone()));
        let json = serde_json::to_string(&secret).expect("json");
        assert_eq!(json, format!("\"{hex}\""));
        assert_eq!(serde_json::from_str::<Secret>(&json).expect("read"), secret);
        assert_eq!(format!("{secret:?}"), "Secret(..)");
        assert_ne!(secret, Secret::new([0; 32]));

        for bad in ["", &hex[1..], &format!("{hex}0"), &hex.replace('0', "g")] {
            assert_eq!(Secret::from_hex(bad), None);
            let quoted = serde_json::to_string(bad).expect("json");
            let error = serde_json::from_str::<Secret>(&quoted).expect_err("refused");
            assert!(bad.is_empty() || !error.to_string().contains(bad));
        }
    }
}
