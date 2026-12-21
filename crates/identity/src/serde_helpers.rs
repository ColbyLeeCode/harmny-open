//! Serde helpers for byte-array types that don't have built-in serde support.

fn hex_val(c: u8) -> Result<u8, &'static str> {
    match c {
        b'0'..=b'9' => Ok(c - b'0'),
        b'a'..=b'f' => Ok(c - b'a' + 10),
        b'A'..=b'F' => Ok(c - b'A' + 10),
        _ => Err("invalid hex character"),
    }
}

fn decode_hex(hex: &str, out: &mut [u8]) -> Result<(), String> {
    if hex.len() != out.len() * 2 {
        return Err(format!(
            "expected {} hex chars, got {}",
            out.len() * 2,
            hex.len()
        ));
    }
    for (i, chunk) in hex.as_bytes().chunks(2).enumerate() {
        let hi = hex_val(chunk[0]).map_err(|e| e.to_string())?;
        let lo = hex_val(chunk[1]).map_err(|e| e.to_string())?;
        out[i] = (hi << 4) | lo;
    }
    Ok(())
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

/// Serialize/deserialize `[u8; 12]` as a hex string.
pub mod hex_12 {
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(bytes: &[u8; 12], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&super::encode_hex(bytes))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 12], D::Error> {
        let hex = String::deserialize(d)?;
        let mut out = [0u8; 12];
        super::decode_hex(&hex, &mut out).map_err(serde::de::Error::custom)?;
        Ok(out)
    }
}

/// Serialize/deserialize `[u8; 8]` as a hex string.
pub mod hex_8 {
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(bytes: &[u8; 8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&super::encode_hex(bytes))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 8], D::Error> {
        let hex = String::deserialize(d)?;
        let mut out = [0u8; 8];
        super::decode_hex(&hex, &mut out).map_err(serde::de::Error::custom)?;
        Ok(out)
    }
}

/// Serialize/deserialize `[u8; 32]` as a hex string.
pub mod hex_32 {
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(bytes: &[u8; 32], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&super::encode_hex(bytes))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 32], D::Error> {
        let hex = String::deserialize(d)?;
        let mut out = [0u8; 32];
        super::decode_hex(&hex, &mut out).map_err(serde::de::Error::custom)?;
        Ok(out)
    }
}

/// Serialize/deserialize `[u8; 64]` as a hex string.
pub mod hex_64 {
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(bytes: &[u8; 64], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&super::encode_hex(bytes))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 64], D::Error> {
        let hex = String::deserialize(d)?;
        let mut out = [0u8; 64];
        super::decode_hex(&hex, &mut out).map_err(serde::de::Error::custom)?;
        Ok(out)
    }
}

/// Serialize/deserialize `Option<[u8; 32]>` as an optional hex string.
pub mod hex_32_opt {
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(val: &Option<[u8; 32]>, s: S) -> Result<S::Ok, S::Error> {
        match val {
            Some(bytes) => s.serialize_some(&super::encode_hex(bytes)),
            None => s.serialize_none(),
        }
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<[u8; 32]>, D::Error> {
        let opt: Option<String> = Option::deserialize(d)?;
        match opt {
            None => Ok(None),
            Some(hex) => {
                let mut out = [0u8; 32];
                super::decode_hex(&hex, &mut out).map_err(serde::de::Error::custom)?;
                Ok(Some(out))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn hex_64_roundtrip() {
        let mut bytes = [0u8; 64];
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = i as u8;
        }
        #[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
        struct W {
            #[serde(with = "super::hex_64")]
            data: [u8; 64],
        }
        let w = W { data: bytes };
        let json = serde_json::to_string(&w).unwrap();
        let restored: W = serde_json::from_str(&json).unwrap();
        assert_eq!(w, restored);
    }

    #[test]
    fn hex_32_roundtrip() {
        let bytes = [42u8; 32];
        #[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
        struct W {
            #[serde(with = "super::hex_32")]
            data: [u8; 32],
        }
        let w = W { data: bytes };
        let json = serde_json::to_string(&w).unwrap();
        let restored: W = serde_json::from_str(&json).unwrap();
        assert_eq!(w, restored);
    }

    #[test]
    fn hex_8_roundtrip() {
        let bytes = [7u8; 8];
        #[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
        struct W {
            #[serde(with = "super::hex_8")]
            data: [u8; 8],
        }
        let w = W { data: bytes };
        let json = serde_json::to_string(&w).unwrap();
        let restored: W = serde_json::from_str(&json).unwrap();
        assert_eq!(w, restored);
    }

    #[test]
    fn hex_32_opt_roundtrip() {
        #[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
        struct W {
            #[serde(with = "super::hex_32_opt")]
            data: Option<[u8; 32]>,
        }
        let w1 = W {
            data: Some([1u8; 32]),
        };
        let json1 = serde_json::to_string(&w1).unwrap();
        let r1: W = serde_json::from_str(&json1).unwrap();
        assert_eq!(w1, r1);

        let w2 = W { data: None };
        let json2 = serde_json::to_string(&w2).unwrap();
        let r2: W = serde_json::from_str(&json2).unwrap();
        assert_eq!(w2, r2);
    }
}
