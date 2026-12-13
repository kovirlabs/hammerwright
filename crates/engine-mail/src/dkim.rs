//! DKIM signatures on outgoing mail (RFC 6376): `rsa-sha256` with
//! `relaxed/relaxed` canonicalisation, the RSA from `ring` (constant time;
//! no `rsa` crate, DECISIONS.md "Mail: DKIM signing").
//!
//! A [`Signer`] takes the finished message, the very bytes handed to the
//! relay, and returns it with a `DKIM-Signature` field on top; nothing may
//! touch the message after that.
//!
//! The key is the owner's: [`Key::from_pem`] reads what `openssl genpkey`
//! wrote (the engine makes no keys). It never prints, and no error quotes
//! it.

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair, RsaPublicKeyComponents};

/// Makes a key [`Key::from_pem`] takes; printed, never run, by the engine.
pub const OPENSSL_COMMAND: &str =
    "openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out dkim.pem";

/// The smallest key accepted, in bits.
pub const MIN_BITS: usize = 2048;

/// The header fields signed when the message has them (every instance of
/// each). `From` is always signed, and listed once more than it occurs, so
/// a second `From` added on the way breaks the signature.
const SIGNED: [&str; 12] = [
    "From",
    "To",
    "Cc",
    "Subject",
    "Date",
    "Message-ID",
    "Reply-To",
    "MIME-Version",
    "Content-Type",
    "Content-Transfer-Encoding",
    "List-Unsubscribe",
    "List-Unsubscribe-Post",
];

/// The site's RSA private key.
pub struct Key {
    pair: RsaKeyPair,
    pem: String,
}

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("dkim::Key(***)")
    }
}

impl Key {
    /// Read a PEM private key: PKCS#8 (`BEGIN PRIVATE KEY`) or PKCS#1
    /// (`BEGIN RSA PRIVATE KEY`), RSA, 2048 to 4096 bits. Text around the
    /// PEM block is ignored.
    pub fn from_pem(text: &str) -> Result<Key> {
        let (label, body) = pem_block(text)?;
        let pkcs8 = match label {
            "PRIVATE KEY" => true,
            "RSA PRIVATE KEY" => false,
            "ENCRYPTED PRIVATE KEY" => bail!(
                "the key is protected by a passphrase: write it without one (it is stored encrypted \
                 with the site key)"
            ),
            "PUBLIC KEY" | "RSA PUBLIC KEY" => {
                bail!("this is a public key: the private key signs")
            }
            "EC PRIVATE KEY" | "DSA PRIVATE KEY" | "OPENSSH PRIVATE KEY" => {
                bail!("not an RSA key in PEM form: make one with `{OPENSSL_COMMAND}`")
            }
            _ => bail!("not a private key: make one with `{OPENSSL_COMMAND}`"),
        };
        if body.contains(':') {
            bail!(
                "the key is protected by a passphrase: write it without one (it is stored encrypted \
                 with the site key)"
            );
        }
        let b64: String = body.split_ascii_whitespace().collect();
        // Not the decoder's own error: it quotes a byte of the key.
        let der = B64
            .decode(&b64)
            .map_err(|_| anyhow!("the PEM block is damaged (not base64)"))?;
        let pair = if pkcs8 {
            RsaKeyPair::from_pkcs8(&der)
        } else {
            RsaKeyPair::from_der(&der)
        }
        .map_err(|e| match e.to_string().as_str() {
            "WrongAlgorithm" => {
                anyhow!("not an RSA key: make one with `{OPENSSL_COMMAND}`")
            }
            "TooSmall" => anyhow!(
                "the key is too small: DKIM keys here are RSA of {MIN_BITS} bits or more (public \
                 exponent 65537); make one with `{OPENSSL_COMMAND}`"
            ),
            "TooLarge" => anyhow!("the key is too large: at most 4096 bits"),
            // ring's word for what is wrong; never key material.
            other => anyhow!("the key cannot be used ({other})"),
        })?;
        let bits = modulus_bits(&pair);
        if bits < MIN_BITS {
            bail!(
                "the key is too small ({bits} bits): DKIM keys here are RSA of {MIN_BITS} bits or \
                 more; make one with `{OPENSSL_COMMAND}`"
            );
        }
        let key = Key {
            pair,
            pem: format!("-----BEGIN {label}-----\n{}-----END {label}-----\n", {
                let mut s = String::with_capacity(b64.len() + b64.len() / 64 + 1);
                for line in b64.as_bytes().chunks(64) {
                    s.push_str(std::str::from_utf8(line).expect("base64"));
                    s.push('\n');
                }
                s
            }),
        };
        // ring checks some parts of a key only when it signs.
        key.sign(b"")
            .context("the key cannot be used (its parts do not belong together)")?;
        Ok(key)
    }

    /// The key as it is stored (the PEM block alone). Secret.
    pub fn expose_pem(&self) -> &str {
        &self.pem
    }

    /// The DNS record that publishes the public half:
    /// `v=DKIM1; k=rsa; p=...`.
    pub fn record(&self) -> String {
        let spki = spki(self.pair.public().as_ref());
        format!("v=DKIM1; k=rsa; p={}", B64.encode(spki))
    }

    fn sign(&self, data: &[u8]) -> Result<Vec<u8>> {
        let mut sig = vec![0u8; self.pair.public().modulus_len()];
        self.pair
            .sign(
                &RSA_PKCS1_SHA256,
                &ring::rand::SystemRandom::new(),
                data,
                &mut sig,
            )
            .map_err(|_| anyhow!("RSA signing failed"))?;
        Ok(sig)
    }
}

fn modulus_bits(pair: &RsaKeyPair) -> usize {
    let c: RsaPublicKeyComponents<Vec<u8>> = pair.public().into();
    c.n.iter()
        .position(|b| *b != 0)
        .map(|i| (c.n.len() - i) * 8 - c.n[i].leading_zeros() as usize)
        .unwrap_or(0)
}

/// The first PEM block: its label and the text between its lines.
fn pem_block(text: &str) -> Result<(&str, &str)> {
    let none = || anyhow!("no PEM key found: the file starts with `-----BEGIN PRIVATE KEY-----`");
    let (_, rest) = text.split_once("-----BEGIN ").ok_or_else(none)?;
    let (label, rest) = rest.split_once("-----").ok_or_else(none)?;
    let (body, _) = rest
        .split_once(&format!("-----END {label}-----"))
        .ok_or_else(|| anyhow!("the PEM block has no end line: the file is cut short"))?;
    Ok((label, body))
}

/// A PKCS#1 `RSAPublicKey` as the `SubjectPublicKeyInfo` that `p=` holds.
fn spki(pkcs1: &[u8]) -> Vec<u8> {
    // SEQUENCE { OID rsaEncryption, NULL }
    const ALGORITHM: [u8; 15] = [
        0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00,
    ];
    fn tlv(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
        let len: usize = parts.iter().map(|p| p.len()).sum();
        let mut out = vec![tag];
        if len < 0x80 {
            out.push(len as u8);
        } else {
            let be = len.to_be_bytes();
            let be = &be[be.iter().position(|b| *b != 0).unwrap_or(0)..];
            out.push(0x80 | be.len() as u8);
            out.extend_from_slice(be);
        }
        for p in parts {
            out.extend_from_slice(p);
        }
        out
    }
    // BIT STRING with no unused bits.
    let bits = tlv(0x03, &[&[0], pkcs1]);
    tlv(0x30, &[&ALGORITHM, &bits])
}

/// Signs a site's mail: its key, under one selector, for one domain.
pub struct Signer {
    key: Key,
    domain: String,
    selector: String,
}

impl std::fmt::Debug for Signer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Signer")
            .field("domain", &self.domain)
            .field("selector", &self.selector)
            .finish_non_exhaustive()
    }
}

impl Signer {
    /// `domain` is the domain of `From` (`d=`), `selector` names the key
    /// in its DNS (`s=`).
    pub fn new(key: Key, domain: &str, selector: &str) -> Result<Signer> {
        // Both go into a header field as they are.
        let ok = |s: &str| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
        };
        if !ok(domain) {
            bail!(
                "DKIM needs [mail] from's domain in its ASCII form (`xn--...` for an \
                 internationalised name): {domain:?}"
            );
        }
        if !ok(selector) {
            bail!("not a DKIM selector: {selector:?}");
        }
        Ok(Signer {
            key,
            domain: domain.to_ascii_lowercase(),
            selector: selector.to_string(),
        })
    }

    /// `message` (complete, CRLF line endings) with its signature on top.
    pub fn sign(&self, message: &[u8]) -> Result<Vec<u8>> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .context("the clock is before 1970")?;
        self.sign_at(message, now.as_secs())
    }

    fn sign_at(&self, message: &[u8], unix: u64) -> Result<Vec<u8>> {
        let (head, body) = split(message);
        let fields = fields(head)?;
        let mut names: Vec<&str> = Vec::with_capacity(SIGNED.len() + 1);
        for n in SIGNED {
            let count = fields.iter().filter(|f| f.is(n)).count();
            if n == "From" {
                if count == 0 {
                    bail!("a message without a From field cannot be signed");
                }
                names.push(n);
            }
            names.extend(std::iter::repeat_n(n, count));
        }
        let bh = ring::digest::digest(&ring::digest::SHA256, &relaxed_body(body));
        let mut sig = format!(
            "DKIM-Signature: v=1; a=rsa-sha256; c=relaxed/relaxed;\r\n\td={};\r\n\ts={}; t={unix};\r\n\th=",
            self.domain, self.selector
        );
        let mut width = 10;
        for (i, n) in names.iter().enumerate() {
            if i > 0 {
                sig.push(':');
                if width + n.len() > 72 {
                    sig.push_str("\r\n\t ");
                    width = 9;
                }
            }
            sig.push_str(n);
            width += n.len() + 1;
        }
        sig.push_str(&format!(";\r\n\tbh={};\r\n\tb=", B64.encode(bh)));
        let value = self
            .key
            .sign(&signed_data(&fields, &names, sig.as_bytes())?)?;
        for (i, line) in B64.encode(value).as_bytes().chunks(70).enumerate() {
            if i > 0 {
                sig.push_str("\r\n\t ");
            }
            sig.push_str(std::str::from_utf8(line).expect("base64"));
        }
        sig.push_str("\r\n");
        let mut out = Vec::with_capacity(sig.len() + message.len());
        out.extend_from_slice(sig.as_bytes());
        out.extend_from_slice(message);
        Ok(out)
    }
}

/// One header field as it stands in the message, without its last CRLF.
struct Field<'a> {
    name: &'a [u8],
    value: &'a [u8],
}

impl Field<'_> {
    fn is(&self, name: &str) -> bool {
        self.name.eq_ignore_ascii_case(name.as_bytes())
    }
}

fn is_wsp(b: u8) -> bool {
    b == b' ' || b == b'\t'
}

fn crlf(b: &[u8]) -> Option<usize> {
    b.windows(2).position(|w| w == b"\r\n")
}

/// The header (without the empty line) and the body.
fn split(message: &[u8]) -> (&[u8], &[u8]) {
    if let Some(body) = message.strip_prefix(b"\r\n") {
        return (&[], body);
    }
    match message.windows(4).position(|w| w == b"\r\n\r\n") {
        Some(i) => (&message[..i], &message[i + 4..]),
        None => (message.strip_suffix(b"\r\n").unwrap_or(message), &[]),
    }
}

/// The header's fields, folded lines kept with their field.
fn fields(head: &[u8]) -> Result<Vec<Field<'_>>> {
    let mut out = Vec::new();
    let mut rest = head;
    while !rest.is_empty() {
        let mut end = 0;
        let next = loop {
            match crlf(&rest[end..]) {
                // A line starting with a space or tab continues the field.
                Some(i) if rest.get(end + i + 2).is_some_and(|b| is_wsp(*b)) => end += i + 2,
                Some(i) => {
                    end += i;
                    break end + 2;
                }
                None => {
                    end = rest.len();
                    break end;
                }
            }
        };
        out.push(field(&rest[..end])?);
        rest = &rest[next..];
    }
    Ok(out)
}

fn field(raw: &[u8]) -> Result<Field<'_>> {
    let colon = raw
        .iter()
        .position(|b| *b == b':')
        .context("a header line of the message has no colon")?;
    Ok(Field {
        name: raw[..colon].trim_ascii_end(),
        value: &raw[colon + 1..],
    })
}

/// Append `text` with every run of spaces and tabs as one space.
fn collapse(text: impl Iterator<Item = u8>, out: &mut Vec<u8>) {
    let mut gap = false;
    for b in text {
        if is_wsp(b) {
            gap = true;
            continue;
        }
        if std::mem::take(&mut gap) {
            out.push(b' ');
        }
        out.push(b);
    }
}

/// RFC 6376, 3.4.2: name in lower case, unfolded, white space collapsed,
/// none around the colon or at the end. Without the final CRLF.
fn relaxed_field(f: &Field<'_>, out: &mut Vec<u8>) {
    out.extend(f.name.iter().map(u8::to_ascii_lowercase));
    out.push(b':');
    let v = f.value;
    let unfolded = (0..v.len())
        .filter(|&i| {
            !(v[i..].starts_with(b"\r\n") || (v[i] == b'\n' && i > 0 && v[i - 1] == b'\r'))
        })
        .map(|i| v[i])
        .skip_while(|b| is_wsp(*b));
    collapse(unfolded, out);
}

/// RFC 6376, 3.4.4: white space collapsed within lines and gone at their
/// ends, empty lines at the end gone, a CRLF after the last line; an empty
/// body stays empty.
fn relaxed_body(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 2);
    let mut empty = 0;
    let mut rest = body;
    while !rest.is_empty() {
        let (line, next) = match crlf(rest) {
            Some(i) => (&rest[..i], &rest[i + 2..]),
            None => (rest, &rest[rest.len()..]),
        };
        rest = next;
        if line.iter().all(|b| is_wsp(*b)) {
            empty += 1;
            continue;
        }
        // Empty lines count once another line follows them.
        for _ in 0..std::mem::take(&mut empty) {
            out.extend_from_slice(b"\r\n");
        }
        collapse(line.iter().copied(), &mut out);
        out.extend_from_slice(b"\r\n");
    }
    out
}

/// What the RSA signature covers (RFC 6376, 3.7): the fields `names`
/// lists, then the signature's own field (`b=` empty) without a CRLF. A
/// name listed again takes the next field up from the bottom; one listed
/// more often than it occurs adds nothing.
fn signed_data(fields: &[Field<'_>], names: &[&str], signature: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(1024);
    for (i, n) in names.iter().enumerate() {
        let used = names[..i]
            .iter()
            .filter(|m| m.eq_ignore_ascii_case(n))
            .count();
        if let Some(f) = fields.iter().rev().filter(|f| f.is(n)).nth(used) {
            relaxed_field(f, &mut out);
            out.extend_from_slice(b"\r\n");
        }
    }
    relaxed_field(&field(signature)?, &mut out);
    Ok(out)
}

#[cfg(test)]
mod tests;
