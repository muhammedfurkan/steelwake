//! Minimal PEM/DER reading for operator-supplied keys.
//!
//! `jsonwebtoken`'s own PEM support pulls in `simple_asn1` → `time`, and the `time` versions that fix
//! RUSTSEC-2026-0009 need a newer compiler than this workspace's MSRV. Operator keys are trusted configuration, so a
//! few dozen lines of bounds-checked DER reading are the smaller risk. This module does **no cryptography**: it
//! only finds the key bytes inside a `PUBLIC KEY` (SPKI) or `PRIVATE KEY` (PKCS#8) container and checks that the
//! container really holds the key type the algorithm needs; `ring` (through `jsonwebtoken`) does the rest.

use base64::Engine as _;

/// What a key must be for an algorithm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyKind {
    Rsa,
    EcP256,
    EcP384,
    Ed25519,
}

const OID_RSA: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x01];
const OID_EC: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01];
const OID_P256: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07];
const OID_P384: &[u8] = &[0x2B, 0x81, 0x04, 0x00, 0x22];
const OID_ED25519: &[u8] = &[0x2B, 0x65, 0x70];

const SEQUENCE: u8 = 0x30;
const INTEGER: u8 = 0x02;
const BIT_STRING: u8 = 0x03;
const OID: u8 = 0x06;
const OCTET_STRING: u8 = 0x04;

/// Reads one DER element: `(tag, content, rest)`. Definite lengths only, at most 4 length bytes, never out of bounds.
fn element(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = input.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (len, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let count = usize::from(first & 0x7F);
        if count == 0 || count > 4 || rest.len() < count {
            return None;
        }
        let len = rest[..count]
            .iter()
            .fold(0usize, |acc, &b| (acc << 8) | usize::from(b));
        (len, &rest[count..])
    };
    (rest.len() >= len).then(|| (tag, &rest[..len], &rest[len..]))
}

fn expect(input: &[u8], tag: u8) -> Option<(&[u8], &[u8])> {
    let (found, content, rest) = element(input)?;
    (found == tag).then_some((content, rest))
}

/// The base64 body of the first PEM block labelled `label`, decoded.
fn decode_pem(pem: &[u8], label: &str) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(pem).ok()?;
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let start = text.find(&begin)? + begin.len();
    let stop = text[start..].find(&end)? + start;
    let body: String = text[start..stop]
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    base64::engine::general_purpose::STANDARD.decode(body).ok()
}

/// Checks the `AlgorithmIdentifier` content (`OID [, parameters]`) against `kind`.
fn algorithm_matches(alg: &[u8], kind: KeyKind) -> bool {
    let Some((oid, rest)) = expect(alg, OID) else {
        return false;
    };
    match kind {
        KeyKind::Rsa => oid == OID_RSA,
        KeyKind::Ed25519 => oid == OID_ED25519,
        KeyKind::EcP256 | KeyKind::EcP384 => {
            let Some((curve, _)) = expect(rest, OID) else {
                return false;
            };
            oid == OID_EC
                && curve
                    == if kind == KeyKind::EcP256 {
                        OID_P256
                    } else {
                        OID_P384
                    }
        }
    }
}

/// The public key bytes `jsonwebtoken` expects, from a PEM `PUBLIC KEY` (SPKI) for `kind`
/// (RSA also accepts a PKCS#1 `RSA PUBLIC KEY`).
pub(crate) fn public_key(pem: &[u8], kind: KeyKind) -> Option<Vec<u8>> {
    if kind == KeyKind::Rsa {
        if let Some(der) = decode_pem(pem, "RSA PUBLIC KEY") {
            let valid = expect(&der, SEQUENCE).is_some();
            return valid.then_some(der);
        }
    }
    let der = decode_pem(pem, "PUBLIC KEY")?;
    let (spki, trailing) = expect(&der, SEQUENCE)?;
    if !trailing.is_empty() {
        return None;
    }
    let (alg, rest) = expect(spki, SEQUENCE)?;
    let (bits, trailing) = expect(rest, BIT_STRING)?;
    if !trailing.is_empty() || !algorithm_matches(alg, kind) {
        return None;
    }
    let (&unused, key) = bits.split_first()?;
    (unused == 0 && !key.is_empty()).then(|| key.to_vec())
}

/// The PKCS#8 DER of a PEM `PRIVATE KEY` for `kind` (RSA also accepts a PKCS#1 `RSA PRIVATE KEY`).
/// SEC1 `EC PRIVATE KEY` is not accepted: convert it with `openssl pkcs8 -topk8 -nocrypt`.
pub(crate) fn private_key(pem: &[u8], kind: KeyKind) -> Option<Vec<u8>> {
    if kind == KeyKind::Rsa {
        if let Some(der) = decode_pem(pem, "RSA PRIVATE KEY") {
            let valid = expect(&der, SEQUENCE).is_some();
            return valid.then_some(der);
        }
    }
    let der = decode_pem(pem, "PRIVATE KEY")?;
    let (pkcs8, trailing) = expect(&der, SEQUENCE)?;
    if !trailing.is_empty() {
        return None;
    }
    let (_version, rest) = expect(pkcs8, INTEGER)?;
    let (alg, rest) = expect(rest, SEQUENCE)?;
    if !algorithm_matches(alg, kind) {
        return None;
    }
    if kind == KeyKind::Rsa {
        // `ring` loads RSA keys from PKCS#1, so unwrap the PKCS#8 envelope: the OCTET STRING holds the RSAPrivateKey.
        let (inner, _) = expect(rest, OCTET_STRING)?;
        return expect(inner, SEQUENCE).map(|_| inner.to_vec());
    }
    Some(der)
}
