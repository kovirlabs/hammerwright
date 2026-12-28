//! The signed envelope of a share bundle (D055; DECISIONS.md, "Content
//! shared between sites"): which library made the bundle, for which
//! organisation, its place in the library's sequence and the bundle's
//! SHA-256, signed with the library cell's Ed25519 key.
//!
//! The private key is made and kept by the control room's process alone
//! (D017), which signs through [`CellSigner`]; a site holds only public
//! keys. The bundle travels beside the envelope, never inside it, so
//! neither end needs to parse a large document to refuse one.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::sync_format::{CellSigner, canonical, hex, unhex};

/// Inside the signature, so no other signed document of a cell (a sync
/// envelope) can be passed off as a share.
pub const KIND: &str = "hammerwright-share";
pub const FORMAT_VERSION: u32 = 1;

/// What a library's control room says about one bundle.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShareEnvelope {
    pub kind: String,
    pub format: u32,
    /// The library's cell id (whose key signed it).
    pub library: String,
    /// The organisation it is for, as the host's operator recorded it.
    pub organisation: String,
    /// Grows by one with each bundle of this library.
    pub seq: i64,
    /// Hex SHA-256 of the bundle.
    pub sha256: String,
    /// The bundle's length.
    pub bytes: u64,
    /// Hex Ed25519 signature over [`ShareEnvelope::signed_bytes`].
    #[serde(default)]
    pub signature: String,
}

impl ShareEnvelope {
    /// Seal a bundle's description with its library's key.
    pub fn seal(
        organisation: &str,
        seq: i64,
        sha256: &str,
        bytes: u64,
        signer: &dyn CellSigner,
    ) -> Self {
        let mut e = Self {
            kind: KIND.into(),
            format: FORMAT_VERSION,
            library: signer.cell().to_string(),
            organisation: organisation.into(),
            seq,
            sha256: sha256.into(),
            bytes,
            signature: String::new(),
        };
        e.signature = hex(&signer.sign(&e.signed_bytes()));
        e
    }

    /// The canonical JSON of the envelope without its signature.
    pub fn signed_bytes(&self) -> Vec<u8> {
        let mut v = serde_json::to_value(self).expect("an envelope serialises");
        if let Value::Object(m) = &mut v {
            m.remove("signature");
        }
        canonical(&v).into_bytes()
    }

    /// Check the kind, format and signature with the library's public key
    /// (hex). Whether the library, organisation, sequence and bundle are
    /// the expected ones is the caller's to check, after this.
    pub fn verify(&self, public_key: &str) -> Result<()> {
        if self.kind != KIND {
            bail!("not a share envelope");
        }
        if self.format != FORMAT_VERSION {
            bail!(
                "share envelope: format {} is not supported (this build reads {FORMAT_VERSION})",
                self.format
            );
        }
        let (Some(key), Some(sig)) = (unhex(public_key), unhex(&self.signature)) else {
            bail!("share envelope: bad key or signature encoding");
        };
        if sig.is_empty() {
            bail!("share envelope: it is not signed");
        }
        ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, key)
            .verify(&self.signed_bytes(), &sig)
            .map_err(|_| {
                anyhow::anyhow!("share envelope: the signature does not match the library's key")
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::records::CellId;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    struct TestCell(CellId, Ed25519KeyPair);
    impl CellSigner for TestCell {
        fn cell(&self) -> CellId {
            self.0
        }
        fn sign(&self, m: &[u8]) -> Vec<u8> {
            self.1.sign(m).as_ref().to_vec()
        }
    }
    fn cell(n: u8) -> (TestCell, String) {
        // A fixed test seed, never a real key.
        let k = Ed25519KeyPair::from_seed_unchecked(&[n; 32]).unwrap();
        let public = hex(k.public_key().as_ref());
        (TestCell(CellId([n; 16]), k), public)
    }

    #[test]
    fn only_the_library_s_own_signature_opens_it() {
        let (a, key_a) = cell(1);
        let (_, key_b) = cell(2);
        let e = ShareEnvelope::seal("acme", 3, "ab", 2, &a);
        e.verify(&key_a).unwrap();
        assert!(e.verify(&key_b).is_err(), "another cell's key");
        assert!(e.verify("").is_err(), "no key");
        // Every field is under the signature.
        type Change = fn(&mut ShareEnvelope);
        let changes: [Change; 7] = [
            |e| e.organisation = "other".into(),
            |e| e.library = CellId([2; 16]).to_string(),
            |e| e.seq = 4,
            |e| e.sha256 = "cd".into(),
            |e| e.bytes = 3,
            |e| e.kind = "x".into(),
            |e| e.signature = String::new(),
        ];
        for c in changes {
            let mut f = e.clone();
            c(&mut f);
            assert!(f.verify(&key_a).is_err(), "{f:?}");
        }
    }
}
