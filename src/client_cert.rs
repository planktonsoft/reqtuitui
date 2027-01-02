//! Client certificates (mTLS), as JetBrains HTTP Client reads them from an environment's
//! `SSLConfiguration`.
//!
//! The rule: `clientCertificate` names a PEM certificate file and `clientCertificateKey`
//! its PEM private key; with no key file, the key must sit in the certificate file. A path
//! is relative to the folder of the env file that names it. Every request sent in that
//! environment presents the certificate.
//!
//! A key protected by a passphrase is read once the passphrase is given: an encrypted
//! PKCS#8 key (`BEGIN ENCRYPTED PRIVATE KEY`), or a PKCS#12 bundle (.p12/.pfx) named as the
//! certificate, holding both. The passphrase lives only in memory: it is never saved,
//! printed or put in an exported command.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// Where an environment's client certificate and key are, with the key's passphrase once
/// it is known.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ClientCertificate {
    pub certificate: String,
    /// None: the key is in the certificate file.
    pub key: Option<String>,
    /// Skipped by serde so that no save, of the environment or anything holding it, can
    /// write the passphrase to disk.
    #[serde(skip)]
    pub passphrase: Option<Passphrase>,
}

/// A key's passphrase. Its `Debug` hides the text, so no log or error dump shows it.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Passphrase(String);

impl Passphrase {
    pub fn new(text: impl Into<String>) -> Passphrase {
        Passphrase(text.into())
    }

    fn text(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Passphrase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Passphrase(..)")
    }
}

/// The environment variable that holds `environment`'s key passphrase: its name in capitals,
/// each character other than a letter or digit as `_` (`dev-eu` reads
/// `REQTUITUI_CERT_PASSPHRASE_DEV_EU`).
pub fn passphrase_variable(environment: &str) -> String {
    let name: String = environment
        .chars()
        .map(|c| match c.is_ascii_alphanumeric() {
            true => c.to_ascii_uppercase(),
            false => '_',
        })
        .collect();
    format!("REQTUITUI_CERT_PASSPHRASE_{name}")
}

/// `envs`, each client certificate with its passphrase from [`with_variable`].
pub fn with_variables(
    envs: Vec<crate::models::Environment>,
    variable: impl Fn(&str) -> Option<String>,
) -> Vec<crate::models::Environment> {
    let each = |env: crate::models::Environment| crate::models::Environment {
        client_certificate: (env.client_certificate.clone())
            .map(|cert| with_variable(cert, &env.name, &variable)),
        ..env
    };
    envs.into_iter().map(each).collect()
}

/// `certificate` with its passphrase taken from the environment variable for
/// `environment`, which wins over one the private env file gave.
fn with_variable(
    certificate: ClientCertificate,
    environment: &str,
    variable: impl Fn(&str) -> Option<String>,
) -> ClientCertificate {
    let passphrase = variable(&passphrase_variable(environment)).map(Passphrase::new);
    ClientCertificate {
        passphrase: passphrase.or(certificate.passphrase),
        ..certificate
    }
}

/// `path` taken from `dir` when it is relative, as written when it is absolute.
pub fn rooted(dir: &Path, path: &str) -> String {
    dir.join(path).to_string_lossy().into_owned()
}

/// A PEM file as read: its path with its bytes.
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
    OldStyleKey,
    NeedsPassphrase,
    WrongPassphrase,
}

impl Problem {
    fn words(self) -> &'static str {
        match self {
            Problem::NotPem => "neither a PEM file nor a PKCS#12 (.p12/.pfx) bundle",
            Problem::NoCertificate => "no \"BEGIN CERTIFICATE\" block",
            Problem::NoKey => "no \"BEGIN ... PRIVATE KEY\" block",
            Problem::OldStyleKey => {
                "an old-style encrypted key (Proc-Type: 4,ENCRYPTED), which isn't read; convert it with `openssl pkcs8 -topk8 -in old.key -out new.key`"
            }
            Problem::NeedsPassphrase => "the key is protected by a passphrase, and none was given",
            Problem::WrongPassphrase => "the passphrase doesn't open the key",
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

impl CertError {
    /// Whether a passphrase, or another one, would open the key.
    pub fn wants_passphrase(&self) -> bool {
        matches!(
            self.problem,
            Problem::NeedsPassphrase | Problem::WrongPassphrase
        )
    }
}

/// A client certificate an environment couldn't present: the environment, the file and why.
/// Where a passphrase is missing or wrong, it says where one is looked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvCertError {
    pub environment: String,
    pub source: CertError,
}

impl std::fmt::Display for EnvCertError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the {:?} environment's client certificate",
            self.environment
        )?;
        if self.source.wants_passphrase() {
            write!(
                f,
                ", whose passphrase is read from {} or from \"clientCertificatePassphrase\" in its SSLConfiguration in {}",
                passphrase_variable(&self.environment),
                crate::env_file::PRIVATE_FILE
            )?;
        }
        write!(f, ": {}", self.source)
    }
}

impl std::error::Error for EnvCertError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// An environment's key that a passphrase would open: the environment, the key's file, and
/// whether the passphrase it has is the wrong one (else it has none).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lock {
    pub environment: String,
    pub file: String,
    pub wrong: bool,
}

impl Lock {
    /// The key file's own name, without its folder, for a line too narrow for the path.
    pub fn file_name(&self) -> std::borrow::Cow<'_, str> {
        let name = Path::new(&self.file).file_name();
        name.map_or(self.file.as_str().into(), |name| name.to_string_lossy())
    }
}

/// The lock on `env`'s client certificate key, if it wants a passphrase it wasn't given or
/// was given the wrong one. A file `read` can't give is left for the send to report.
pub fn lock(
    env: &crate::models::Environment,
    read: impl Fn(&str) -> Option<Vec<u8>>,
) -> Option<Lock> {
    let cert = env.client_certificate.as_ref()?;
    let certificate = read(&cert.certificate)?;
    let key = match &cert.key {
        Some(path) => Some((path.as_str(), read(path)?)),
        None => None,
    };
    let key = key.as_ref().map(|(path, bytes)| Pem { path, bytes });
    let certificate = Pem {
        path: &cert.certificate,
        bytes: &certificate,
    };
    let err = identity(certificate, key, cert.passphrase.as_ref()).err()?;
    err.wants_passphrase().then(|| Lock {
        environment: env.name.clone(),
        wrong: err.problem == Problem::WrongPassphrase,
        file: err.file,
    })
}

/// The PEM a TLS client presents: the `certificate` file's certificates, then the private
/// key from `key`, or from the certificate file when there is no key file. A protected key
/// is opened with `passphrase`; a certificate file that isn't PEM, with no key file, is read
/// as a PKCS#12 bundle holding both.
pub fn identity(
    certificate: Pem,
    key: Option<Pem>,
    passphrase: Option<&Passphrase>,
) -> Result<Vec<u8>, CertError> {
    match (is_pem(certificate.bytes), key) {
        (false, None) => bundle(certificate, passphrase),
        _ => pem_identity(certificate, key, passphrase),
    }
}

fn fail(pem: Pem, problem: Problem) -> CertError {
    CertError {
        file: pem.path.to_string(),
        problem,
    }
}

/// [`identity`] for PEM files.
fn pem_identity(
    certificate: Pem,
    key: Option<Pem>,
    passphrase: Option<&Passphrase>,
) -> Result<Vec<u8>, CertError> {
    let key_pem = key.unwrap_or(certificate);
    readable(certificate, key_pem)?;
    match key_kind(key_pem.bytes) {
        None => Err(fail(key_pem, Problem::NoKey)),
        Some(KeyKind::OldStyle) => Err(fail(key_pem, Problem::OldStyleKey)),
        Some(KeyKind::Plain) => Ok(joined(certificate.bytes, key.map(|k| k.bytes))),
        Some(KeyKind::Encrypted) => {
            let opened = decrypted(key_pem, passphrase)?;
            let certificates = blocks(certificate.bytes, "CERTIFICATE");
            Ok(joined(certificates.as_bytes(), Some(opened.as_bytes())))
        }
    }
}

/// Fails unless both files are PEM and `certificate` holds a certificate.
fn readable(certificate: Pem, key: Pem) -> Result<(), CertError> {
    if let Some(pem) = [certificate, key]
        .into_iter()
        .find(|pem| !is_pem(pem.bytes))
    {
        return Err(fail(pem, Problem::NotPem));
    }
    match has(certificate.bytes, "CERTIFICATE") {
        true => Ok(()),
        false => Err(fail(certificate, Problem::NoCertificate)),
    }
}

/// The plain PKCS#8 PEM of the encrypted key in `pem`, opened with `passphrase`.
fn decrypted(pem: Pem, passphrase: Option<&Passphrase>) -> Result<String, CertError> {
    let passphrase = passphrase.ok_or_else(|| fail(pem, Problem::NeedsPassphrase))?;
    let block = blocks(pem.bytes, "ENCRYPTED PRIVATE KEY");
    let unreadable = |_| fail(pem, Problem::NotPem);
    let (_, document) = pkcs8::der::Document::from_pem(&block).map_err(unreadable)?;
    let info = pkcs8::EncryptedPrivateKeyInfoRef::try_from(document.as_bytes())
        .map_err(|_| fail(pem, Problem::NotPem))?;
    let key = (info.decrypt(passphrase.text())).map_err(|_| fail(pem, Problem::WrongPassphrase))?;
    let text = key.to_pem("PRIVATE KEY", pkcs8::LineEnding::LF);
    Ok(text.map_err(|_| fail(pem, Problem::NotPem))?.to_string())
}

/// The PEM of the certificates and key in the PKCS#12 bundle `pem`, opened with
/// `passphrase`, or with no passphrase (the empty one) when none is given. A bundle whose
/// integrity check fails was opened with the wrong passphrase, or wants one.
fn bundle(pem: Pem, passphrase: Option<&Passphrase>) -> Result<Vec<u8>, CertError> {
    use p12_keystore::{KeyStore, Pkcs12ImportPolicy, error::Error};
    let text = passphrase.map_or("", Passphrase::text);
    let store = KeyStore::from_pkcs12(pem.bytes, text, Pkcs12ImportPolicy::Relaxed);
    let store = store.map_err(|e| match (e, passphrase) {
        (Error::MacError(_), None) => fail(pem, Problem::NeedsPassphrase),
        (Error::MacError(_), Some(_)) => fail(pem, Problem::WrongPassphrase),
        _ => fail(pem, Problem::NotPem),
    })?;
    let (_, chain) = store
        .private_key_chain()
        .ok_or_else(|| fail(pem, Problem::NoKey))?;
    if chain.certs().is_empty() {
        return Err(fail(pem, Problem::NoCertificate));
    }
    let mut out: String = chain
        .certs()
        .iter()
        .map(|c| pem_block("CERTIFICATE", c.as_der()))
        .collect();
    out.push_str(&pem_block("PRIVATE KEY", chain.key().as_der()));
    Ok(out.into_bytes())
}

/// `der` as a PEM block labelled `label`, its base64 in lines of 64.
fn pem_block(label: &str, der: &[u8]) -> String {
    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode(der);
    let lines: Vec<&str> = (encoded.as_bytes().chunks(64))
        .map(|line| std::str::from_utf8(line).unwrap_or_default())
        .collect();
    format!(
        "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
        lines.join("\n")
    )
}

/// Every `label` block in `bytes`, whole and in order, each on its own lines.
fn blocks(bytes: &[u8], label: &str) -> String {
    let text = String::from_utf8_lossy(bytes);
    let (begin, end) = (
        format!("-----BEGIN {label}-----"),
        format!("-----END {label}-----"),
    );
    let mut out = String::new();
    let mut rest = text.as_ref();
    while let Some(start) = rest.find(&begin) {
        let Some(stop) = rest[start..].find(&end) else {
            break;
        };
        let stop = start + stop + end.len();
        out.push_str(&rest[start..stop]);
        out.push('\n');
        rest = &rest[stop..];
    }
    out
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
    OldStyle,
}

/// The private key labels a PEM file may use, and whether each is protected.
const KEY_LABELS: [(&str, KeyKind); 4] = [
    ("PRIVATE KEY", KeyKind::Plain),
    ("RSA PRIVATE KEY", KeyKind::Plain),
    ("EC PRIVATE KEY", KeyKind::Plain),
    ("ENCRYPTED PRIVATE KEY", KeyKind::Encrypted),
];

/// The kind of the first private key `bytes` hold; an old-style `Proc-Type: 4,ENCRYPTED`
/// header marks a protected key in the old OpenSSL format.
fn key_kind(bytes: &[u8]) -> Option<KeyKind> {
    let (_, kind) = KEY_LABELS.iter().find(|(label, _)| has(bytes, label))?;
    let old_style = contains(bytes, "Proc-Type: 4,ENCRYPTED");
    Some(match (kind, old_style) {
        (_, true) => KeyKind::OldStyle,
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
        let err = identity(certificate, key, None).unwrap_err();
        (err.file, err.problem)
    }

    #[test]
    fn a_certificate_and_its_key_file_are_presented_together() {
        let both = identity(pem("c.pem", CERT), Some(pem("k.pem", KEY)), None).unwrap();
        assert_eq!(String::from_utf8(both).unwrap(), format!("{CERT}\n{KEY}"));
    }

    #[test]
    fn a_certificate_file_holding_its_key_is_presented_as_it_is() {
        let combined = format!("{CERT}\n{KEY}");
        let both = identity(pem("c.pem", &combined), None, None).unwrap();
        assert_eq!(both, combined.as_bytes());
    }

    #[test]
    fn each_plain_key_label_is_read() {
        for label in ["PRIVATE KEY", "RSA PRIVATE KEY", "EC PRIVATE KEY"] {
            let key = format!("-----BEGIN {label}-----\nx\n-----END {label}-----\n");
            assert!(
                identity(pem("c", CERT), Some(pem("k", &key)), None).is_ok(),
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
                ("k", Problem::NeedsPassphrase),
            ),
            (
                pem("c", CERT),
                Some(pem("k", old_style)),
                ("k", Problem::OldStyleKey),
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
        let err = identity(pem("certs/me.p12", "x"), None, None).unwrap_err();
        assert_eq!(
            err.to_string(),
            "\"certs/me.p12\": neither a PEM file nor a PKCS#12 (.p12/.pfx) bundle"
        );
    }

    /// Made by openssl 3: a self-signed EC certificate, its key encrypted as PKCS#8 with
    /// AES-256-CBC, the pair as a PKCS#12 bundle (AES-256, and `-legacy` RC2/3DES), one
    /// bundle with no passphrase, and the key in the old `Proc-Type` format. The passphrase
    /// is `s3cret`.
    const MADE: &str = "tests/client_cert";

    fn made(name: &str) -> Vec<u8> {
        std::fs::read(Path::new(MADE).join(name)).unwrap()
    }

    fn secret() -> Passphrase {
        Passphrase::new("s3cret")
    }

    /// The labels of `pem`'s blocks, in order.
    fn labels(pem: &[u8]) -> Vec<String> {
        let text = String::from_utf8(pem.to_vec()).unwrap();
        text.lines()
            .filter_map(|l| l.strip_prefix("-----BEGIN ")?.strip_suffix("-----"))
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn an_encrypted_key_opened_with_its_passphrase_is_presented_plain() {
        let (cert, key) = (made("me.crt"), made("encrypted.key"));
        let both = identity(
            Pem {
                path: "me.crt",
                bytes: &cert,
            },
            Some(Pem {
                path: "k",
                bytes: &key,
            }),
            Some(&secret()),
        )
        .unwrap();
        assert_eq!(labels(&both), ["CERTIFICATE", "PRIVATE KEY"]);
        assert!(both.starts_with(&cert[..cert.len() - 1]));
    }

    #[test]
    fn an_encrypted_key_in_the_certificate_file_is_presented_plain_once() {
        let mut combined = made("me.crt");
        combined.extend(made("encrypted.key"));
        let both = identity(
            Pem {
                path: "c",
                bytes: &combined,
            },
            None,
            Some(&secret()),
        );
        assert_eq!(labels(&both.unwrap()), ["CERTIFICATE", "PRIVATE KEY"]);
    }

    #[test]
    fn an_encrypted_key_wants_its_passphrase_and_no_other() {
        let (cert, key) = (made("me.crt"), made("encrypted.key"));
        let open = |passphrase: Option<&Passphrase>| {
            let certificate = Pem {
                path: "c",
                bytes: &cert,
            };
            let key = Some(Pem {
                path: "k",
                bytes: &key,
            });
            identity(certificate, key, passphrase).unwrap_err()
        };
        assert_eq!(open(None).problem, Problem::NeedsPassphrase);
        let wrong = open(Some(&Passphrase::new("guess")));
        assert_eq!(
            (wrong.file.as_str(), wrong.problem),
            ("k", Problem::WrongPassphrase)
        );
    }

    #[test]
    fn a_bundle_opened_with_its_passphrase_gives_its_certificate_and_key() {
        for name in ["me.p12", "legacy.p12"] {
            let bytes = made(name);
            let both = identity(
                Pem {
                    path: name,
                    bytes: &bytes,
                },
                None,
                Some(&secret()),
            );
            assert_eq!(
                labels(&both.unwrap()),
                ["CERTIFICATE", "PRIVATE KEY"],
                "{name}"
            );
        }
    }

    #[test]
    fn a_bundle_gives_the_same_certificate_as_the_pem_file() {
        let bytes = made("me.p12");
        let both = identity(
            Pem {
                path: "b",
                bytes: &bytes,
            },
            None,
            Some(&secret()),
        )
        .unwrap();
        let certificate = blocks(&both, "CERTIFICATE");
        assert_eq!(
            certificate.trim(),
            String::from_utf8(made("me.crt")).unwrap().trim()
        );
    }

    #[test]
    fn a_bundle_with_no_passphrase_opens_without_one() {
        let bytes = made("open.p12");
        let both = identity(
            Pem {
                path: "b",
                bytes: &bytes,
            },
            None,
            None,
        );
        assert_eq!(labels(&both.unwrap()), ["CERTIFICATE", "PRIVATE KEY"]);
    }

    #[test]
    fn a_bundle_wants_its_passphrase_and_no_other() {
        let bytes = made("me.p12");
        let open = |passphrase: Option<&Passphrase>| {
            identity(
                Pem {
                    path: "b.p12",
                    bytes: &bytes,
                },
                None,
                passphrase,
            )
            .unwrap_err()
        };
        assert_eq!(open(None).problem, Problem::NeedsPassphrase);
        let wrong = open(Some(&Passphrase::new("guess")));
        assert_eq!(
            (wrong.file.as_str(), wrong.problem),
            ("b.p12", Problem::WrongPassphrase)
        );
    }

    #[test]
    fn an_old_style_encrypted_key_is_refused_with_how_to_convert_it() {
        let (cert, key) = (made("me.crt"), made("old.key"));
        let err = identity(
            Pem {
                path: "c",
                bytes: &cert,
            },
            Some(Pem {
                path: "old.key",
                bytes: &key,
            }),
            Some(&secret()),
        )
        .unwrap_err();
        assert_eq!(err.problem, Problem::OldStyleKey);
        assert!(err.to_string().contains("openssl pkcs8 -topk8"), "{err}");
    }

    #[test]
    fn a_damaged_encrypted_key_is_refused_as_unreadable() {
        let key =
            "-----BEGIN ENCRYPTED PRIVATE KEY-----\nAAAA\n-----END ENCRYPTED PRIVATE KEY-----\n";
        let err = identity(pem("c", CERT), Some(pem("k", key)), Some(&secret())).unwrap_err();
        assert_eq!(err.problem, Problem::NotPem);
    }

    #[test]
    fn a_passphrase_never_shows_in_debug_output() {
        let cert = ClientCertificate {
            certificate: "c".into(),
            key: None,
            passphrase: Some(secret()),
        };
        let shown = format!("{cert:?}");
        assert!(!shown.contains("s3cret"), "{shown}");
        // It still says that there is one, so a debug print shows a passphrase was given.
        assert!(shown.contains("Some(Passphrase(..))"), "{shown}");
    }

    #[test]
    fn a_passphrase_is_never_serialized() {
        let cert = ClientCertificate {
            certificate: "c".into(),
            key: None,
            passphrase: Some(secret()),
        };
        let json = serde_json::to_string(&cert).unwrap();
        assert!(!json.contains("s3cret"), "{json}");
        let back: ClientCertificate = serde_json::from_str(&json).unwrap();
        assert_eq!(back.passphrase, None);
    }

    #[test]
    fn the_passphrase_variable_is_the_environment_in_capitals() {
        assert_eq!(passphrase_variable("dev"), "REQTUITUI_CERT_PASSPHRASE_DEV");
        assert_eq!(
            passphrase_variable("dev-eu 2"),
            "REQTUITUI_CERT_PASSPHRASE_DEV_EU_2"
        );
        assert_eq!(passphrase_variable("é"), "REQTUITUI_CERT_PASSPHRASE__");
    }

    fn env(name: &str, passphrase: Option<&str>) -> crate::models::Environment {
        crate::models::Environment {
            id: name.into(),
            name: name.into(),
            variables: vec![],
            accept_invalid_certs: false,
            auth: Default::default(),
            client_certificate: Some(ClientCertificate {
                certificate: "c".into(),
                key: None,
                passphrase: passphrase.map(Passphrase::new),
            }),
            structured: Default::default(),
        }
    }

    fn passphrase_of(env: &crate::models::Environment) -> Option<Passphrase> {
        env.client_certificate.as_ref()?.passphrase.clone()
    }

    #[test]
    fn the_variable_wins_over_the_private_file_and_the_file_is_kept_without_one() {
        let variable = |name: &str| (name == "REQTUITUI_CERT_PASSPHRASE_DEV").then(|| "v".into());
        let envs = with_variables(
            vec![
                env("dev", Some("file")),
                env("prod", Some("file")),
                env("qa", None),
            ],
            variable,
        );
        let got: Vec<Option<Passphrase>> = envs.iter().map(passphrase_of).collect();
        assert_eq!(
            got,
            [
                Some(Passphrase::new("v")),
                Some(Passphrase::new("file")),
                None
            ]
        );
    }

    #[test]
    fn an_environment_without_a_certificate_stays_without_one() {
        let mut plain = env("dev", None);
        plain.client_certificate = None;
        let envs = with_variables(vec![plain.clone()], |_| Some("v".into()));
        assert_eq!(envs, [plain]);
    }

    #[test]
    fn an_env_error_says_where_a_passphrase_is_looked_for_only_when_one_is_wanted() {
        let err = |problem| EnvCertError {
            environment: "dev".into(),
            source: CertError {
                file: "k".into(),
                problem,
            },
        };
        let wanted = err(Problem::NeedsPassphrase).to_string();
        assert!(wanted.contains("REQTUITUI_CERT_PASSPHRASE_DEV"), "{wanted}");
        assert!(wanted.contains("clientCertificatePassphrase"), "{wanted}");
        assert!(wanted.contains("http-client.private.env.json"), "{wanted}");
        assert!(
            err(Problem::WrongPassphrase)
                .to_string()
                .contains("REQTUITUI_CERT_PASSPHRASE_DEV")
        );
        assert_eq!(
            err(Problem::NoKey).to_string(),
            "the \"dev\" environment's client certificate: \"k\": no \"BEGIN ... PRIVATE KEY\" block"
        );
        let source = std::error::Error::source(&err(Problem::NoKey))
            .unwrap()
            .to_string();
        assert_eq!(source, "\"k\": no \"BEGIN ... PRIVATE KEY\" block");
    }

    /// An environment `dev` presenting `certificate`, with `key`, and `passphrase`, where
    /// the files are those [`MADE`] holds.
    fn presenting(
        certificate: &str,
        key: Option<&str>,
        passphrase: Option<&str>,
    ) -> crate::models::Environment {
        let mut dev = env("dev", passphrase);
        dev.client_certificate = Some(ClientCertificate {
            certificate: certificate.into(),
            key: key.map(str::to_string),
            passphrase: passphrase.map(Passphrase::new),
        });
        dev
    }

    fn read_made(path: &str) -> Option<Vec<u8>> {
        std::fs::read(Path::new(MADE).join(path)).ok()
    }

    #[test]
    fn a_key_is_locked_until_its_passphrase_is_given() {
        let lock_of = |env: &crate::models::Environment| lock(env, read_made);
        let locked = |file: &str, wrong| {
            Some(Lock {
                environment: "dev".into(),
                file: file.into(),
                wrong,
            })
        };
        let cases = [
            (
                presenting("me.crt", Some("encrypted.key"), None),
                locked("encrypted.key", false),
            ),
            (
                presenting("me.crt", Some("encrypted.key"), Some("guess")),
                locked("encrypted.key", true),
            ),
            (
                presenting("me.crt", Some("encrypted.key"), Some("s3cret")),
                None,
            ),
            (presenting("me.p12", None, None), locked("me.p12", false)),
            (presenting("me.p12", None, Some("s3cret")), None),
            (presenting("open.p12", None, None), None),
            (presenting("me.crt", Some("old.key"), None), None),
            (presenting("gone.crt", None, None), None),
            (presenting("me.crt", Some("gone.key"), None), None),
        ];
        for (env, want) in cases {
            assert_eq!(lock_of(&env), want, "{:?}", env.client_certificate);
        }
        let mut plain = env("dev", None);
        plain.client_certificate = None;
        assert_eq!(lock_of(&plain), None);
    }

    #[test]
    fn a_lock_names_its_file_without_the_folder() {
        let lock = |file: &str| Lock {
            environment: "dev".into(),
            file: file.into(),
            wrong: false,
        };
        assert_eq!(lock("/w/http/certs/me.p12").file_name(), "me.p12");
        assert_eq!(lock("me.key").file_name(), "me.key");
        assert_eq!(lock("/").file_name(), "/");
    }

    #[test]
    fn blocks_keeps_each_whole_block_and_drops_an_unfinished_one() {
        let text = format!("x{CERT}y{CERT}\n-----BEGIN CERTIFICATE-----\nhalf");
        assert_eq!(
            blocks(text.as_bytes(), "CERTIFICATE"),
            format!("{CERT}\n{CERT}\n")
        );
    }

    #[test]
    fn a_pem_block_wraps_its_base64_at_64() {
        let block = pem_block("X", &[0u8; 60]);
        let lines: Vec<&str> = block.lines().collect();
        assert_eq!(lines[0], "-----BEGIN X-----");
        assert_eq!(lines[1].len(), 64);
        assert_eq!(lines[2].len(), 16);
        assert_eq!(lines[3], "-----END X-----");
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
            let both = identity(pem("c", &certificate), Some(pem("k", KEY)), None).unwrap();
            prop_assert!(both.starts_with(certificate.as_bytes()));
            prop_assert!(both.ends_with(KEY.as_bytes()));
            prop_assert!(both.len() <= certificate.len() + KEY.len() + 1);
        }

        /// The variable is the prefix, then one capital, digit or `_` for each character of
        /// the environment's name.
        #[test]
        fn the_passphrase_variable_has_one_safe_character_per_name_character(name in "\\PC{0,12}") {
            let variable = passphrase_variable(&name);
            let rest = variable.strip_prefix("REQTUITUI_CERT_PASSPHRASE_").unwrap();
            prop_assert_eq!(rest.chars().count(), name.chars().count());
            prop_assert!(rest.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'));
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
