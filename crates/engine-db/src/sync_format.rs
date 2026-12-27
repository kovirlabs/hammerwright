//! The sync record (D004): one records-table row as it travels between
//! cells, in a versioned, signed envelope. No network sync yet; this is
//! the format and its checks.
//!
//! * The **record** carries the row's identity and clock (`record_id`,
//!   `origin_cell`, `hlc`), its `deleted`, `owner` and `published`, the
//!   row's fields as JSON (`payload`, absent on a delete marker: a marker
//!   never carries content) and `payload_hash`, the SHA-256 of the
//!   payload's canonical JSON (object keys sorted, no spaces).
//! * The **envelope** adds the format version, the sending cell and an
//!   Ed25519 signature by that cell's key over the envelope's canonical
//!   JSON without the signature.
//!
//! A receiver refuses an unknown format version, a payload that does not
//! match its hash, a marker with a payload, and a bad signature.

use std::fmt::Write as _;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::records::{CellId, Hlc};

/// The format this build writes and reads.
pub const FORMAT_VERSION: u32 = 1;

/// One row of a records table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncRecord {
    /// The records table, e.g. `engine_terms`, `content_post`.
    pub table: String,
    pub record_id: String,
    pub origin_cell: String,
    pub hlc: i64,
    pub deleted: bool,
    pub owner: Option<i64>,
    pub published: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    /// Hex SHA-256 of the canonical payload; empty on a delete marker.
    pub payload_hash: String,
}

impl SyncRecord {
    /// A live row with its fields.
    #[allow(clippy::too_many_arguments)]
    pub fn row(
        table: &str,
        record_id: &str,
        origin: CellId,
        hlc: Hlc,
        owner: Option<i64>,
        published: bool,
        payload: Value,
    ) -> Self {
        Self {
            table: table.into(),
            record_id: record_id.into(),
            origin_cell: origin.to_string(),
            hlc: hlc.0,
            deleted: false,
            owner,
            published,
            payload_hash: payload_hash(&payload),
            payload: Some(payload),
        }
    }

    /// A delete marker: identity, origin, clock and owner only.
    pub fn marker(
        table: &str,
        record_id: &str,
        origin: CellId,
        hlc: Hlc,
        owner: Option<i64>,
    ) -> Self {
        Self {
            table: table.into(),
            record_id: record_id.into(),
            origin_cell: origin.to_string(),
            hlc: hlc.0,
            deleted: true,
            owner,
            published: false,
            payload: None,
            payload_hash: String::new(),
        }
    }

    /// The record's own checks (identity, marker shape, payload hash).
    pub fn check(&self) -> Result<()> {
        if CellId::parse(&self.record_id).is_none() || CellId::parse(&self.origin_cell).is_none() {
            bail!("sync record: record_id and origin_cell must be UUIDs");
        }
        match (&self.payload, self.deleted) {
            (Some(_), true) => bail!("sync record: a delete marker carries no payload"),
            (None, false) => bail!("sync record: a live record needs its payload"),
            (None, true) if self.payload_hash.is_empty() => Ok(()),
            (None, true) => bail!("sync record: a delete marker has no payload hash"),
            (Some(p), false) if payload_hash(p) == self.payload_hash => Ok(()),
            (Some(_), false) => bail!("sync record: the payload does not match its hash"),
        }
    }

    /// The ordering key of last-writer-wins: clock, then origin, then id.
    pub fn order_key(&self) -> (Hlc, &str, &str) {
        (Hlc(self.hlc), &self.origin_cell, &self.record_id)
    }
}

/// A signed record from one cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Envelope {
    pub format: u32,
    /// The sending cell (whose key signed it).
    pub cell: String,
    pub record: SyncRecord,
    /// Hex Ed25519 signature over [`Envelope::signed_bytes`].
    #[serde(default)]
    pub signature: String,
}

/// What signs for a cell (its key stays with the caller).
pub trait CellSigner {
    fn cell(&self) -> CellId;
    fn sign(&self, message: &[u8]) -> Vec<u8>;
}

impl Envelope {
    /// Seals a record: format, cell, signature.
    pub fn seal(record: SyncRecord, signer: &dyn CellSigner) -> Result<Self> {
        record.check()?;
        let mut e = Self {
            format: FORMAT_VERSION,
            cell: signer.cell().to_string(),
            record,
            signature: String::new(),
        };
        e.signature = hex(&signer.sign(&e.signed_bytes()));
        Ok(e)
    }

    /// The canonical JSON of the envelope without its signature.
    pub fn signed_bytes(&self) -> Vec<u8> {
        let mut v = serde_json::to_value(self).expect("an envelope serialises");
        if let Value::Object(m) = &mut v {
            m.remove("signature");
        }
        canonical(&v).into_bytes()
    }

    /// Reads an envelope from its JSON and checks it with the sending
    /// cell's Ed25519 public key.
    pub fn open(json: &[u8], public_key: &[u8]) -> Result<Self> {
        let e: Self = serde_json::from_slice(json)?;
        if e.format != FORMAT_VERSION {
            bail!(
                "sync envelope: format {} is not supported (this build reads {FORMAT_VERSION})",
                e.format
            );
        }
        e.record.check()?;
        let sig = unhex(&e.signature)
            .ok_or_else(|| anyhow::anyhow!("sync envelope: bad signature encoding"))?;
        ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, public_key)
            .verify(&e.signed_bytes(), &sig)
            .map_err(|_| {
                anyhow::anyhow!("sync envelope: the signature does not match the cell's key")
            })?;
        Ok(e)
    }

    pub fn to_json(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("an envelope serialises")
    }
}

/// Hex SHA-256 of a payload's canonical JSON.
pub fn payload_hash(payload: &Value) -> String {
    hex(&Sha256::digest(canonical(payload).as_bytes()))
}

/// JSON with object keys sorted and no spaces, whatever the map order of
/// the build (`serde_json`'s `preserve_order` may be on).
pub fn canonical(v: &Value) -> String {
    let mut out = String::new();
    write_canonical(v, &mut out);
    out
}

fn write_canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(k.clone()).to_string());
                out.push(':');
                write_canonical(&m[k], out);
            }
            out.push('}');
        }
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(x, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

pub(crate) fn hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        let _ = write!(s, "{x:02x}");
    }
    s
}

pub(crate) fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use serde_json::json;

    /// A throwaway key made in memory for the test.
    struct TestCell(CellId, Ed25519KeyPair);

    impl CellSigner for TestCell {
        fn cell(&self) -> CellId {
            self.0
        }
        fn sign(&self, message: &[u8]) -> Vec<u8> {
            self.1.sign(message).as_ref().to_vec()
        }
    }

    fn cell() -> TestCell {
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        TestCell(
            CellId::parse("0190a1b2-c3d4-7e5f-8a6b-7c8d9e0f1a2b").unwrap(),
            Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap(),
        )
    }

    const ID: &str = "0190a1b2-c3d4-7e5f-8a6b-000000000001";

    #[test]
    fn a_row_round_trips_and_verifies() {
        let c = cell();
        let rec = SyncRecord::row(
            "content_post",
            ID,
            c.0,
            Hlc::new(1_770_000_000_000, 3),
            Some(42),
            true,
            json!({"title": "Hello", "slug": "hello", "tags": [1, 2]}),
        );
        let e = Envelope::seal(rec.clone(), &c).unwrap();
        let json = e.to_json();
        let back = Envelope::open(&json, c.1.public_key().as_ref()).unwrap();
        assert_eq!(back, e);
        assert_eq!(back.record, rec);
        assert_eq!(back.format, FORMAT_VERSION);
    }

    #[test]
    fn the_hash_ignores_key_order() {
        let a = json!({"a": 1, "b": {"y": 2, "x": [true, null]}});
        let b: Value = serde_json::from_str(r#"{"b":{"x":[true,null],"y":2},"a":1}"#).unwrap();
        assert_eq!(payload_hash(&a), payload_hash(&b));
        assert_eq!(canonical(&a), r#"{"a":1,"b":{"x":[true,null],"y":2}}"#);
    }

    #[test]
    fn a_marker_carries_no_content() {
        let c = cell();
        let m = SyncRecord::marker("engine_terms", ID, c.0, Hlc::new(1, 0), None);
        let e = Envelope::seal(m, &c).unwrap();
        let text = String::from_utf8(e.to_json()).unwrap();
        assert!(!text.contains("payload\":{"), "{text}");
        Envelope::open(text.as_bytes(), c.1.public_key().as_ref()).unwrap();

        let mut bad = SyncRecord::marker("engine_terms", ID, c.0, Hlc::new(1, 0), None);
        bad.payload = Some(json!({"name": "secret"}));
        assert!(Envelope::seal(bad, &c).is_err());
    }

    #[test]
    fn tampering_and_unknown_versions_are_refused() {
        let c = cell();
        let rec = SyncRecord::row(
            "engine_media",
            ID,
            c.0,
            Hlc::new(5, 0),
            None,
            true,
            json!({"alt": "a"}),
        );
        let e = Envelope::seal(rec, &c).unwrap();
        let key = c.1.public_key().as_ref().to_vec();

        let mut v: Value = serde_json::from_slice(&e.to_json()).unwrap();
        v["record"]["payload"]["alt"] = json!("b");
        assert!(
            Envelope::open(v.to_string().as_bytes(), &key).is_err(),
            "payload changed"
        );

        let mut v: Value = serde_json::from_slice(&e.to_json()).unwrap();
        v["record"]["hlc"] = json!(6);
        assert!(
            Envelope::open(v.to_string().as_bytes(), &key).is_err(),
            "clock changed"
        );

        let mut v: Value = serde_json::from_slice(&e.to_json()).unwrap();
        v["format"] = json!(FORMAT_VERSION + 1);
        assert!(
            Envelope::open(v.to_string().as_bytes(), &key).is_err(),
            "future format"
        );

        let other = cell();
        assert!(
            Envelope::open(&e.to_json(), other.1.public_key().as_ref()).is_err(),
            "other key"
        );
    }

    #[test]
    fn last_writer_wins_order() {
        let c = cell();
        let a = SyncRecord::marker("t", ID, c.0, Hlc::new(10, 1), None);
        let b = SyncRecord::marker("t", ID, c.0, Hlc::new(10, 2), None);
        let d = SyncRecord::marker("t", ID, c.0, Hlc::new(11, 0), None);
        assert!(a.order_key() < b.order_key() && b.order_key() < d.order_key());
    }
}
