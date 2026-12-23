//! Client certificates (mTLS), as JetBrains HTTP Client reads them from an environment's
//! `SSLConfiguration`.
//!
//! The rule: `clientCertificate` names a PEM certificate file and `clientCertificateKey`
//! its PEM private key; with no key file, the key must sit in the certificate file. A path
//! is relative to the folder of the env file that names it. Every request sent in that
//! environment presents the certificate.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// Where an environment's client certificate and key are.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ClientCertificate {
    pub certificate: String,
    /// None: the key is in the certificate file.
    pub key: Option<String>,
}

/// `path` taken from `dir` when it is relative, as written when it is absolute.
pub fn rooted(dir: &Path, path: &str) -> String {
    dir.join(path).to_string_lossy().into_owned()
}

/// A PEM file as read: where it is, and its bytes.
#[derive(Debug, Clone, Copy)]
pub struct Pem<'a> {
    pub path: &'a str,
    pub bytes: &'a [u8],
}

/// Why a certificate or key file can't be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    NotPem,
    NoCertificate,
    NoKey,
    EncryptedKey,
}

impl Problem {
    fn words(self) -> &'static str {
        match self {
            Problem::NotPem => {
                "not a PEM file (PKCS#12 .p12/.pfx bundles aren't read; convert with `openssl pkcs12 -nodes`)"
            }
            Problem::NoCertificate => "no \"BEGIN CERTIFICATE\" block",
            Problem::NoKey => "no \"BEGIN ... PRIVATE KEY\" block",
            Problem::EncryptedKey => {
                "the key is protected by a passphrase, which isn't supported yet"
            }
        }
    }
}

/// A certificate or key file that can't be used: the file and the problem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertError {
    pub file: String,
    pub problem: Problem,
}

impl std::fmt::Display for CertError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.file, self.problem.words())
    }
}

impl std::error::Error for CertError {}

/// The PEM a TLS client presents: the `certificate` file's certificates, then the private
/// key from `key`, or from the certificate file when there is no key file.
pub fn identity(certificate: Pem, key: Option<Pem>) -> Result<Vec<u8>, CertError> {
    let fail = |pem: Pem, problem| CertError {
        file: pem.path.to_string(),
        problem,
    };
    let key_pem = key.unwrap_or(certificate);
    for pem in [certificate, key_pem] {
        if !is_pem(pem.bytes) {
            return Err(fail(pem, Problem::NotPem));
        }
    }
    if !has(certificate.bytes, "CERTIFICATE") {
        return Err(fail(certificate, Problem::NoCertificate));
    }
    match key_kind(key_pem.bytes) {
        None => Err(fail(key_pem, Problem::NoKey)),
        Some(KeyKind::Encrypted) => Err(fail(key_pem, Problem::EncryptedKey)),
        Some(KeyKind::Plain) => Ok(joined(certificate.bytes, key.map(|k| k.bytes))),
    }
}

/// Whether `bytes` read as PEM text: some `-----BEGIN` block.
fn is_pem(bytes: &[u8]) -> bool {
    contains(bytes, "-----BEGIN")
}

/// Whether `bytes` hold a `-----BEGIN <label>-----` block.
fn has(bytes: &[u8], label: &str) -> bool {
    contains(bytes, &format!("-----BEGIN {label}-----"))
}

/// Whether `bytes` hold `text` anywhere. Empty text is in everything; it is checked first
/// as `windows(0)` panics.
fn contains(bytes: &[u8], text: &str) -> bool {
    text.is_empty() || bytes.windows(text.len()).any(|w| w == text.as_bytes())
}

enum KeyKind {
    Plain,
    Encrypted,
}

/// The private key labels a PEM file may use, and whether each is protected.
const KEY_LABELS: [(&str, KeyKind); 4] = [
    ("PRIVATE KEY", KeyKind::Plain),
    ("RSA PRIVATE KEY", KeyKind::Plain),
    ("EC PRIVATE KEY", KeyKind::Plain),
    ("ENCRYPTED PRIVATE KEY", KeyKind::Encrypted),
];

/// The kind of the first private key `bytes` hold; an old-style `Proc-Type: 4,ENCRYPTED`
/// header marks a protected key too.
fn key_kind(bytes: &[u8]) -> Option<KeyKind> {
    let (_, kind) = KEY_LABELS.iter().find(|(label, _)| has(bytes, label))?;
    let old_style = contains(bytes, "Proc-Type: 4,ENCRYPTED");
    Some(match (kind, old_style) {
        (KeyKind::Plain, false) => KeyKind::Plain,
        _ => KeyKind::Encrypted,
    })
}

/// The certificate's bytes, then the key file's on a line of its own.
fn joined(certificate: &[u8], key: Option<&[u8]>) -> Vec<u8> {
    let mut out = certificate.to_vec();
    if let Some(key) = key {
        if !out.ends_with(b"\n") {
            out.push(b'\n');
        }
        out.extend_from_slice(key);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const CERT: &str = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----";
    const KEY: &str = "-----BEGIN PRIVATE KEY-----\nMIIE\n-----END PRIVATE KEY-----\n";

    fn pem<'a>(path: &'a str, text: &'a str) -> Pem<'a> {
        Pem {
            path,
            bytes: text.as_bytes(),
        }
    }

    fn problem(certificate: Pem, key: Option<Pem>) -> (String, Problem) {
        let err = identity(certificate, key).unwrap_err();
        (err.file, err.problem)
    }

    #[test]
    fn a_certificate_and_its_key_file_are_presented_together() {
        let both = identity(pem("c.pem", CERT), Some(pem("k.pem", KEY))).unwrap();
        assert_eq!(String::from_utf8(both).unwrap(), format!("{CERT}\n{KEY}"));
    }

    #[test]
    fn a_certificate_file_holding_its_key_is_presented_as_it_is() {
        let combined = format!("{CERT}\n{KEY}");
        let both = identity(pem("c.pem", &combined), None).unwrap();
        assert_eq!(both, combined.as_bytes());
    }

    #[test]
    fn each_plain_key_label_is_read() {
        for label in ["PRIVATE KEY", "RSA PRIVATE KEY", "EC PRIVATE KEY"] {
            let key = format!("-----BEGIN {label}-----\nx\n-----END {label}-----\n");
            assert!(
                identity(pem("c", CERT), Some(pem("k", &key))).is_ok(),
                "{label}"
            );
        }
    }

    #[test]
    fn what_cant_be_used_names_the_file_and_why() {
        let encrypted = "-----BEGIN ENCRYPTED PRIVATE KEY-----\nx\n";
        let old_style =
            "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\nDEK-Info: x\n\nx\n";
        let cases = [
            (
                pem("c.p12", "\u{30}\u{82}binary"),
                None,
                ("c.p12", Problem::NotPem),
            ),
            (
                pem("c", CERT),
                Some(pem("k.der", "binary")),
                ("k.der", Problem::NotPem),
            ),
            (
                pem("c", KEY),
                Some(pem("k", KEY)),
                ("c", Problem::NoCertificate),
            ),
            (pem("c", CERT), None, ("c", Problem::NoKey)),
            (pem("c", CERT), Some(pem("k", CERT)), ("k", Problem::NoKey)),
            (
                pem("c", CERT),
                Some(pem("k", encrypted)),
                ("k", Problem::EncryptedKey),
            ),
            (
                pem("c", CERT),
                Some(pem("k", old_style)),
                ("k", Problem::EncryptedKey),
            ),
        ];
        for (certificate, key, (file, want)) in cases {
            assert_eq!(
                problem(certificate, key),
                (file.to_string(), want),
                "{file}"
            );
        }
    }

    #[test]
    fn an_error_reads_as_the_file_then_the_problem() {
        let err = identity(pem("certs/me.p12", "x"), None).unwrap_err();
        assert_eq!(
            err.to_string(),
            "\"certs/me.p12\": not a PEM file (PKCS#12 .p12/.pfx bundles aren't read; convert with `openssl pkcs12 -nodes`)"
        );
    }

    #[test]
    fn empty_text_is_in_any_bytes_and_text_is_found_only_whole() {
        assert!(contains(b"", ""));
        assert!(contains(b"abc", ""));
        assert!(contains(b"xabcx", "abc"));
        assert!(!contains(b"ab", "abc"));
    }

    #[test]
    fn relative_paths_are_taken_from_the_folder_and_absolute_ones_kept() {
        let dir = Path::new("/work/http");
        // Compared as paths, which read `\\` and `/` alike on Windows.
        assert_eq!(
            Path::new(&rooted(dir, "certs/me.crt")),
            Path::new("/work/http/certs/me.crt")
        );
        assert_eq!(rooted(dir, "/keys/me.key"), "/keys/me.key");
    }

    proptest! {
        /// Whatever surrounds them, a certificate and a plain key are presented whole: the
        /// result starts with the certificate file and ends with the key file.
        #[test]
        fn a_usable_pair_keeps_both_files_whole(
            before in "[a-z \n]{0,20}",
            after in "[a-z \n]{0,20}",
        ) {
            let certificate = format!("{before}{CERT}{after}");
            let both = identity(pem("c", &certificate), Some(pem("k", KEY))).unwrap();
            prop_assert!(both.starts_with(certificate.as_bytes()));
            prop_assert!(both.ends_with(KEY.as_bytes()));
            prop_assert!(both.len() <= certificate.len() + KEY.len() + 1);
        }

        /// Text with no PEM block is never presented, and the error names the file.
        #[test]
        fn text_without_pem_blocks_is_refused(text in "[^-]{0,40}") {
            let (file, problem) = problem(pem("x", &text), None);
            prop_assert_eq!(file, "x");
            prop_assert_eq!(problem, Problem::NotPem);
        }
    }
}
