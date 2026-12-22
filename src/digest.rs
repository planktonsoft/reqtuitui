//! Hashes and HMACs, for the `crypto` object JetBrains gives pre-request scripts.
//!
//! The rule: a digest is the hash (or, given a secret, the HMAC) of the bytes of its parts,
//! in order, read as UTF-8 text, hex or base64 as each says; it is shown as lowercase hex,
//! base64, and URL-safe base64 (padded, as Java's URL encoder writes it).

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE};
use hmac::{Hmac, KeyInit, Mac};
use md5::Md5;
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha384, Sha512};

/// A hash function of bytes.
type Hash = fn(&[u8]) -> Vec<u8>;
/// An HMAC of bytes with a key.
type Keyed = fn(&[u8], &[u8]) -> Vec<u8>;

/// The algorithms by the names scripts call them.
const ALGORITHMS: [(&str, Hash, Keyed); 5] = [
    ("md5", hashed::<Md5>, keyed::<Hmac<Md5>>),
    ("sha1", hashed::<Sha1>, keyed::<Hmac<Sha1>>),
    ("sha256", hashed::<Sha256>, keyed::<Hmac<Sha256>>),
    ("sha384", hashed::<Sha384>, keyed::<Hmac<Sha384>>),
    ("sha512", hashed::<Sha512>, keyed::<Hmac<Sha512>>),
];

fn hashed<D: Digest>(data: &[u8]) -> Vec<u8> {
    D::digest(data).to_vec()
}

fn keyed<M: Mac + KeyInit>(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = <M as KeyInit>::new_from_slice(key).expect("HMAC takes a key of any length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// What to digest, as a script's `crypto` builder collects it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Order {
    pub algorithm: String,
    /// `(encoding, text)` pairs: `text`, `hex` or `base64`.
    pub parts: Vec<(String, String)>,
    /// The HMAC key as an `(encoding, text)` pair; `None` for a plain hash.
    pub secret: Option<(String, String)>,
}

/// A digest in the forms a script can ask for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Digested {
    pub hex: String,
    pub base64: String,
    pub base64url: String,
}

/// The digest `order` asks for, or why it can't be made.
pub fn digest(order: &Order) -> Result<Digested, String> {
    let (_, hash, keyed) = ALGORITHMS
        .iter()
        .find(|(name, _, _)| *name == order.algorithm)
        .ok_or_else(|| format!("no hash algorithm {:?}", order.algorithm))?;
    let mut data = vec![];
    for (encoding, text) in &order.parts {
        data.extend(bytes(encoding, text)?);
    }
    let bytes = match &order.secret {
        Some((encoding, text)) => keyed(&bytes(encoding, text)?, &data),
        None => hash(&data),
    };
    Ok(Digested {
        hex: bytes.iter().map(|b| format!("{b:02x}")).collect(),
        base64: STANDARD.encode(&bytes),
        base64url: URL_SAFE.encode(&bytes),
    })
}

/// The bytes `text` stands for in `encoding`.
fn bytes(encoding: &str, text: &str) -> Result<Vec<u8>, String> {
    match encoding {
        "text" => Ok(text.as_bytes().to_vec()),
        "hex" => from_hex(text),
        "base64" => STANDARD
            .decode(text)
            .map_err(|e| format!("{text:?} is not base64: {e}")),
        other => Err(format!("no encoding {other:?}")),
    }
}

fn from_hex(text: &str) -> Result<Vec<u8>, String> {
    let not_hex = || format!("{text:?} is not hex");
    if !text.len().is_multiple_of(2) {
        return Err(not_hex());
    }
    (0..text.len())
        .step_by(2)
        .map(|i| {
            text.get(i..i + 2)
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                .ok_or_else(not_hex)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn order(algorithm: &str, parts: &[(&str, &str)], secret: Option<(&str, &str)>) -> Order {
        let pair = |(e, t): (&str, &str)| (e.to_string(), t.to_string());
        Order {
            algorithm: algorithm.into(),
            parts: parts.iter().copied().map(pair).collect(),
            secret: secret.map(pair),
        }
    }

    fn hex(algorithm: &str, parts: &[(&str, &str)], secret: Option<(&str, &str)>) -> String {
        digest(&order(algorithm, parts, secret)).unwrap().hex
    }

    #[test]
    fn hashes_match_the_published_values() {
        let abc = [("text", "abc")];
        assert_eq!(hex("md5", &abc, None), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            hex("sha1", &abc, None),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            hex("sha256", &abc, None),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex("sha384", &abc, None),
            "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7"
        );
        assert_eq!(
            hex("sha512", &abc, None),
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
    }

    #[test]
    fn hmacs_match_rfc_4231_and_2202() {
        // RFC 4231 test case 2 and RFC 2202 test case 2: key "Jefe".
        let data = [("text", "what do ya want for nothing?")];
        assert_eq!(
            hex("sha256", &data, Some(("text", "Jefe"))),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert_eq!(
            hex("md5", &data, Some(("hex", "4a656665"))),
            "750c783e6ab0b503eaa86e310a5db738"
        );
        assert_eq!(
            hex("sha1", &data, Some(("base64", "SmVmZQ=="))),
            "effcdf6ae5eb2fa2d27416d5f184df9c259a7c79"
        );
    }

    #[test]
    fn the_digest_is_also_given_as_base64_and_url_safe_base64() {
        let empty = digest(&order("md5", &[("text", "")], None)).unwrap();
        assert_eq!(empty.base64, "1B2M2Y8AsgTpgAmY7PhCfg==");
        // SHA-1 of the byte 0x00 has a `+`, which the URL-safe form writes `-`.
        let zero = digest(&order("sha1", &[("hex", "00")], None)).unwrap();
        assert_eq!(zero.base64, "W6k8nbDP+T9StSHXQg5D9u2ieE8=");
        assert_eq!(zero.base64url, "W6k8nbDP-T9StSHXQg5D9u2ieE8=");
    }

    #[test]
    fn a_bad_algorithm_or_encoding_is_an_error_naming_it() {
        let bad = |o: Order| digest(&o).unwrap_err();
        assert_eq!(bad(order("sha3", &[], None)), "no hash algorithm \"sha3\"");
        assert_eq!(
            bad(order("md5", &[("utf16", "a")], None)),
            "no encoding \"utf16\""
        );
        assert_eq!(
            bad(order("md5", &[("hex", "abc")], None)),
            "\"abc\" is not hex"
        );
        assert_eq!(
            bad(order("md5", &[("hex", "zz")], None)),
            "\"zz\" is not hex"
        );
        assert_eq!(
            bad(order("md5", &[("hex", "é0")], None)),
            "\"é0\" is not hex"
        );
        assert!(bad(order("md5", &[], Some(("base64", "!")))).starts_with("\"!\" is not base64: "));
    }

    proptest! {
        /// Parts are joined before hashing: splitting the text anywhere gives the same digest.
        #[test]
        fn parts_digest_as_their_concatenation(text in "[ -~]{0,20}", cut in 0usize..21) {
            let cut = cut.min(text.len());
            let (a, b) = text.split_at(cut);
            prop_assert_eq!(
                hex("sha256", &[("text", a), ("text", b)], None),
                hex("sha256", &[("text", &text)], None)
            );
        }

        /// The URL-safe form is base64 with `-` for `+` and `_` for `/`.
        #[test]
        fn url_safe_base64_swaps_two_characters(text in "[ -~]{0,20}") {
            let got = digest(&order("sha512", &[("text", &text)], None)).unwrap();
            prop_assert_eq!(got.base64url, got.base64.replace('+', "-").replace('/', "_"));
        }

        /// Hex and base64 of the same bytes digest as the text does.
        #[test]
        fn every_encoding_of_the_same_bytes_digests_the_same(text in "[ -~]{0,20}") {
            let as_hex: String = text.bytes().map(|b| format!("{b:02X}")).collect();
            let as_base64 = STANDARD.encode(&text);
            let want = hex("sha1", &[("text", &text)], Some(("text", "k")));
            prop_assert_eq!(hex("sha1", &[("hex", &as_hex)], Some(("hex", "6b"))), want.clone());
            prop_assert_eq!(hex("sha1", &[("base64", &as_base64)], Some(("text", "k"))), want);
        }
    }
}
