//! The public key of an identity provider's signing certificate.
//!
//! The certificate only carries the key, as is usual with SAML: the site's
//! operator put it in `site.toml`, so its issuer, dates and extensions say
//! nothing more and are not checked.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ring::signature::{self, UnparsedPublicKey, VerificationAlgorithm};

/// What a signature in a response may be made with (SHA-256 or stronger).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Algorithm {
    RsaSha256,
    RsaSha384,
    RsaSha512,
    EcdsaSha256,
    EcdsaSha384,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Rsa,
    P256,
    P384,
}

/// A provider's public key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    kind: Kind,
    /// RSA: PKCS #1 `RSAPublicKey`; EC: the uncompressed point.
    bytes: Vec<u8>,
}

const RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
const EC: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
const P384: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x22];

const INTEGER: u8 = 0x02;
const BIT_STRING: u8 = 0x03;
const OID: u8 = 0x06;
const SEQUENCE: u8 = 0x30;

/// Take a DER value with this tag off the front of `rest`.
fn take<'a>(rest: &mut &'a [u8], tag: u8) -> Option<&'a [u8]> {
    let (&t, after) = rest.split_first()?;
    let (&l, mut after) = after.split_first()?;
    let len = if l < 0x80 {
        usize::from(l)
    } else {
        let n = usize::from(l & 0x7f);
        if n == 0 || n > 3 {
            return None;
        }
        let (digits, a) = after.split_at_checked(n)?;
        after = a;
        digits.iter().fold(0, |len, b| (len << 8) | usize::from(*b))
    };
    let (value, after) = after.split_at_checked(len)?;
    if t != tag {
        return None;
    }
    *rest = after;
    Some(value)
}

/// `SubjectPublicKeyInfo` of a DER certificate: the algorithm's fields and
/// the key's bits.
fn public_key(der: &[u8]) -> Option<(&[u8], &[u8])> {
    let mut rest = der;
    let mut certificate = take(&mut rest, SEQUENCE)?;
    if !rest.is_empty() {
        return None;
    }
    let mut tbs = take(&mut certificate, SEQUENCE)?;
    // The version is optional.
    let _ = take(&mut tbs, 0xa0);
    take(&mut tbs, INTEGER)?;
    // Signature algorithm, issuer, validity, subject.
    for _ in 0..4 {
        take(&mut tbs, SEQUENCE)?;
    }
    let mut info = take(&mut tbs, SEQUENCE)?;
    let algorithm = take(&mut info, SEQUENCE)?;
    let bits = take(&mut info, BIT_STRING)?;
    // No unused bits.
    Some((algorithm, bits.strip_prefix(&[0])?))
}

impl Key {
    /// From a certificate: PEM, or only its base64 as in SAML metadata.
    pub fn from_certificate(text: &str) -> Result<Key, String> {
        let body = match text.split_once("-----BEGIN CERTIFICATE-----") {
            Some((_, after)) => {
                let (body, after) = after
                    .split_once("-----END CERTIFICATE-----")
                    .ok_or("the certificate has no END line")?;
                if after.contains("-----BEGIN") {
                    return Err("one certificate in each entry, please".into());
                }
                body
            }
            None if text.contains("-----") => {
                return Err("not a certificate (it must say BEGIN CERTIFICATE)".into());
            }
            None => text,
        };
        let der = STANDARD
            .decode(body.split_ascii_whitespace().collect::<String>())
            .map_err(|_| "the certificate is not base64")?;
        let (mut algorithm, bits) = public_key(&der).ok_or("not an X.509 certificate")?;
        let oid = take(&mut algorithm, OID).ok_or("not an X.509 certificate")?;
        let kind = if oid == RSA {
            let mut key = bits;
            let modulus = take(&mut key, SEQUENCE)
                .and_then(|mut k| take(&mut k, INTEGER))
                .ok_or("not an RSA key")?;
            let size = modulus.iter().skip_while(|b| **b == 0).count() * 8;
            if !(2048..=8192).contains(&size) {
                return Err(format!(
                    "an RSA key of {size} bits (2048 to 8192 are accepted)"
                ));
            }
            Kind::Rsa
        } else if oid == EC {
            match take(&mut algorithm, OID) {
                Some(P256) if bits.len() == 65 => Kind::P256,
                Some(P384) if bits.len() == 97 => Kind::P384,
                _ => return Err("an elliptic curve other than P-256 and P-384".into()),
            }
        } else {
            return Err("a key that is neither RSA nor ECDSA".into());
        };
        Ok(Key {
            kind,
            bytes: bits.to_vec(),
        })
    }

    /// As the database keeps the key of a federation's member.
    pub fn to_text(&self) -> String {
        let kind = match self.kind {
            Kind::Rsa => "rsa",
            Kind::P256 => "p256",
            Kind::P384 => "p384",
        };
        format!("{kind}:{}", STANDARD.encode(&self.bytes))
    }

    /// From [`Key::to_text`].
    pub fn from_text(text: &str) -> Option<Key> {
        let (kind, bytes) = text.split_once(':')?;
        Some(Key {
            kind: match kind {
                "rsa" => Kind::Rsa,
                "p256" => Kind::P256,
                "p384" => Kind::P384,
                _ => return None,
            },
            bytes: STANDARD.decode(bytes).ok()?,
        })
    }

    /// Whether `sig` is this key's signature of `message`. A key of another
    /// kind than the algorithm's never is.
    pub fn verifies(&self, algorithm: Algorithm, message: &[u8], sig: &[u8]) -> bool {
        let with: &'static dyn VerificationAlgorithm = match (algorithm, self.kind) {
            (Algorithm::RsaSha256, Kind::Rsa) => &signature::RSA_PKCS1_2048_8192_SHA256,
            (Algorithm::RsaSha384, Kind::Rsa) => &signature::RSA_PKCS1_2048_8192_SHA384,
            (Algorithm::RsaSha512, Kind::Rsa) => &signature::RSA_PKCS1_2048_8192_SHA512,
            (Algorithm::EcdsaSha256, Kind::P256) => &signature::ECDSA_P256_SHA256_FIXED,
            (Algorithm::EcdsaSha384, Kind::P384) => &signature::ECDSA_P384_SHA384_FIXED,
            _ => return false,
        };
        UnparsedPublicKey::new(with, &self.bytes)
            .verify(message, sig)
            .is_ok()
    }
}
