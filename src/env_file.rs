//! Environments as JetBrains HTTP Client env files: `http-client.env.json` holds what a team
//! shares, and the git-ignored `http-client.private.env.json` holds secrets. Both map an
//! environment's name to its variables; a variable in both takes the private value.
//!
//! Saving is lossless like `http_file`: a file keeps every key the app doesn't show
//! (`$shared`, `$auth`, objects, arrays, null), a value that didn't change keeps its JSON type,
//! and a file whose environments didn't change prints back as the same value.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::path::Path;

use serde_json::{Map, Value};

use crate::models::{AuthConfigs, EnvVariable, Environment, Structured};

/// The shared env file, safe to commit.
pub const SHARED_FILE: &str = "http-client.env.json";
/// The env file for secrets, kept out of git.
pub const PRIVATE_FILE: &str = "http-client.private.env.json";

/// JetBrains' per-environment TLS settings, and the key in it that turns certificate checks
/// off when false.
const SSL: &str = "SSLConfiguration";
const VERIFY: &str = "verifyHostCertificate";
/// The keys in it that name a client certificate's PEM file and its key's.
const CLIENT_CERTIFICATE: &str = "clientCertificate";
const CLIENT_CERTIFICATE_KEY: &str = "clientCertificateKey";
/// The key in the private file's `SSLConfiguration` that holds the key's passphrase. It is
/// read from the private file alone, as one in the shared file would be committed.
const CLIENT_CERTIFICATE_PASSPHRASE: &str = "clientCertificatePassphrase";

/// Where JetBrains keeps an environment's auth configs: `"Security": {"Auth": {id: {...}}}`.
const SECURITY: &str = "Security";
const AUTH: &str = "Auth";

/// The objects in an environment that set how it sends, so hold no variable.
const SETTINGS: [&str; 2] = [SSL, SECURITY];

/// A JSON object: one env file, or one environment in it.
type Object = Map<String, Value>;

/// The two env files as read, or as a save will write them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EnvFiles {
    pub shared: Object,
    pub private: Object,
}

/// An env file that isn't a JSON object.
#[derive(Debug)]
pub struct EnvFileError {
    pub file: &'static str,
    pub source: serde_json::Error,
}

impl fmt::Display for EnvFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "read {}", self.file)
    }
}

impl Error for EnvFileError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.source)
    }
}

/// Reads the two files' text; a missing file is `None` and reads as no environments.
pub fn parse(shared: Option<&str>, private: Option<&str>) -> Result<EnvFiles, EnvFileError> {
    Ok(EnvFiles {
        shared: object(SHARED_FILE, shared)?,
        private: object(PRIVATE_FILE, private)?,
    })
}

fn object(file: &'static str, text: Option<&str>) -> Result<Object, EnvFileError> {
    text.map_or(Ok(Object::new()), |text| {
        serde_json::from_str(text).map_err(|source| EnvFileError { file, source })
    })
}

/// A file's text: JSON indented by two spaces, as JetBrains writes it, ending in a newline.
pub fn print(file: &Object) -> String {
    let mut text = serde_json::to_string_pretty(file).expect("a JSON object always prints");
    text.push('\n');
    text
}

impl EnvFiles {
    /// Every environment in either file, in the shared file's order and then the private
    /// file's. A name is its id. Names starting with `$` (JetBrains' `$shared`) and values
    /// that aren't objects aren't environments.
    pub fn environments(&self) -> Vec<Environment> {
        let shared = names(&self.shared);
        let private_only = names(&self.private).filter(|name| !self.shared.contains_key(*name));
        shared
            .chain(private_only)
            .map(|name| self.environment(name))
            .collect()
    }

    fn environment(&self, name: &str) -> Environment {
        let shared = env_object(&self.shared, name);
        let private = env_object(&self.private, name);
        let secrets = variables(private, true);
        let mut all: Vec<EnvVariable> = variables(shared, false)
            .into_iter()
            .filter(|v| !secrets.iter().any(|s| s.key == v.key))
            .collect();
        all.extend(secrets);
        Environment {
            id: name.to_string(),
            name: name.to_string(),
            variables: all,
            accept_invalid_certs: checks_certificates(private).or(checks_certificates(shared))
                == Some(false),
            auth: auth_configs([shared, private]),
            client_certificate: client_certificate(private, shared),
            structured: structured([(shared, false), (private, true)]),
        }
    }

    /// [`EnvFiles::environments`], with each client certificate path taken from the folder
    /// of the file that names it: `shared_dir` for the shared file, `private_dir` for the
    /// private one.
    pub fn environments_in(&self, shared_dir: &Path, private_dir: &Path) -> Vec<Environment> {
        let rooted = |env: &Environment, key: &str, path: &str| {
            let named_privately = ssl_text(env_object(&self.private, &env.name), key).is_some();
            let dir = if named_privately {
                private_dir
            } else {
                shared_dir
            };
            crate::client_cert::rooted(dir, path)
        };
        let mut envs = self.environments();
        for env in &mut envs {
            let Some(cert) = env.client_certificate.clone() else {
                continue;
            };
            env.client_certificate = Some(crate::client_cert::ClientCertificate {
                certificate: rooted(env, CLIENT_CERTIFICATE, &cert.certificate),
                key: cert
                    .key
                    .map(|key| rooted(env, CLIENT_CERTIFICATE_KEY, &key)),
                ..cert
            });
        }
        envs
    }

    /// The files with `envs` as their environments: each environment is in the shared file,
    /// and in the private one when it has secrets or was there already. An environment
    /// not in `envs` is removed from both.
    pub fn with_environments(&self, envs: &[Environment]) -> EnvFiles {
        let in_private = |env: &Environment| env_object(&self.private, &env.name);
        let ssl_private = |env: &Environment| in_private(env).is_some_and(|p| p.contains_key(SSL));
        EnvFiles {
            shared: written_file(&self.shared, envs, &|env| Side {
                private: false,
                always: in_private(env).is_none(),
                ssl: !ssl_private(env),
                keep: shadowed(env, in_private(env)),
            }),
            private: written_file(&self.private, envs, &|env| Side {
                private: true,
                always: false,
                ssl: ssl_private(env),
                keep: vec![],
            }),
        }
    }
}

/// The secrets of `env` that override a shared value already: the shared value stays, as
/// teams use it to list the secrets a teammate must fill in.
fn shadowed(env: &Environment, private_before: Option<&Object>) -> Vec<String> {
    env.variables
        .iter()
        .filter(|v| v.private && private_before.is_some_and(|p| p.contains_key(&v.key)))
        .map(|v| v.key.clone())
        .collect()
}

/// How one environment is written to one file.
struct Side {
    /// Whether this is the private file.
    private: bool,
    /// Whether a new environment goes in this file even with no variables for it: the shared
    /// file lists every environment, unless it is one only the private file has.
    always: bool,
    /// Whether this file holds the certificate setting.
    ssl: bool,
    /// Keys kept though they aren't this file's variables; see [`shadowed`].
    keep: Vec<String>,
}

fn written_file(
    before: &Object,
    envs: &[Environment],
    side: &dyn Fn(&Environment) -> Side,
) -> Object {
    let named = |name: &str| envs.iter().find(|env| env.name == name);
    let mut out = Object::new();
    for (key, value) in before {
        match (is_environment(key, value), named(key)) {
            (false, _) => {
                out.insert(key.clone(), value.clone());
            }
            (true, Some(env)) => {
                out.insert(
                    key.clone(),
                    Value::Object(written_env(value.as_object(), env, &side(env))),
                );
            }
            (true, None) => {}
        }
    }
    for env in envs.iter().filter(|env| !before.contains_key(&env.name)) {
        let side = side(env);
        if side.always || env.variables.iter().any(|v| v.private == side.private) {
            out.insert(
                env.name.clone(),
                Value::Object(written_env(None, env, &side)),
            );
        }
    }
    out
}

/// `env`'s part for one file, from what the file held before: its variables in their old
/// places with new values, then new ones; other keys kept.
fn written_env(before: Option<&Object>, env: &Environment, side: &Side) -> Object {
    let mine: Vec<&EnvVariable> = env
        .variables
        .iter()
        .filter(|v| v.private == side.private)
        .collect();
    let find = |key: &str| mine.iter().find(|v| v.key == key);
    let mut out = Object::new();
    for (key, value) in before.into_iter().flatten() {
        match (scalar_text(value), find(key)) {
            (Some(old), Some(var)) => out.insert(key.clone(), new_value(value, &old, &var.value)),
            (Some(_), None) if !side.keep.contains(key) => continue,
            _ => out.insert(key.clone(), value.clone()),
        };
    }
    let new: Vec<&&EnvVariable> = mine.iter().filter(|v| !out.contains_key(&v.key)).collect();
    for var in new {
        out.insert(var.key.clone(), Value::String(var.value.clone()));
    }
    if side.ssl {
        set_certificate_checks(&mut out, !env.accept_invalid_certs);
    }
    out
}

/// The old value when its text is unchanged, so `8080` stays a number; else a string.
fn new_value(old: &Value, old_text: &str, text: &str) -> Value {
    match old_text == text {
        true => old.clone(),
        false => Value::String(text.to_string()),
    }
}

/// Writes JetBrains' `verifyHostCertificate: false` when checks are off, and removes it
/// (and an `SSLConfiguration` left empty) when they're back on.
fn set_certificate_checks(env: &mut Object, on: bool) {
    match on {
        false => ssl_object(env).insert(VERIFY.into(), Value::Bool(false)),
        true => clear_check_override(env),
    };
}

fn ssl_object(env: &mut Object) -> &mut Object {
    let ssl = env
        .entry(SSL)
        .or_insert_with(|| Value::Object(Object::new()));
    if !ssl.is_object() {
        *ssl = Value::Object(Object::new());
    }
    ssl.as_object_mut().expect("just made an object")
}

fn clear_check_override(env: &mut Object) -> Option<Value> {
    let ssl = env.get_mut(SSL)?.as_object_mut()?;
    if ssl.get(VERIFY) != Some(&Value::Bool(false)) {
        return None;
    }
    ssl.remove(VERIFY);
    match ssl.is_empty() {
        true => env.remove(SSL),
        false => None,
    }
}

fn names(file: &Object) -> impl Iterator<Item = &str> {
    file.iter()
        .filter(|(key, value)| is_environment(key, value))
        .map(|(key, _)| key.as_str())
}

fn is_environment(key: &str, value: &Value) -> bool {
    !key.starts_with('$') && value.is_object()
}

fn env_object<'a>(file: &'a Object, name: &str) -> Option<&'a Object> {
    file.get(name)?.as_object()
}

/// The variables of one environment in one file: its strings, numbers and booleans.
fn variables(env: Option<&Object>, private: bool) -> Vec<EnvVariable> {
    env.into_iter()
        .flatten()
        .filter_map(|(key, value)| {
            Some(EnvVariable {
                key: key.clone(),
                value: scalar_text(value)?,
                enabled: true,
                private,
            })
        })
        .collect()
}

/// The lists and objects of one environment in each file, by name: a later file's (the
/// private one's) value of a name takes the place of an earlier one's, a plain one too.
fn structured(envs: [(Option<&Object>, bool); 2]) -> BTreeMap<String, Structured> {
    let mut held = BTreeMap::new();
    for (env, private) in envs {
        let named = env.into_iter().flatten();
        for (key, value) in named.filter(|(key, _)| !SETTINGS.contains(&key.as_str())) {
            held.remove(key);
            if value.is_array() || value.is_object() {
                let value = value.clone();
                held.insert(key.clone(), Structured { value, private });
            }
        }
    }
    held
}

fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        _ => None,
    }
}

/// The auth configs under JetBrains' `Security.Auth` of one environment in each file, by
/// id; a key in a later file (the private one) overrides the same key in an earlier one,
/// so a client secret can live apart from the rest of its config.
fn auth_configs(envs: [Option<&Object>; 2]) -> AuthConfigs {
    let mut configs = AuthConfigs::new();
    let each = envs
        .into_iter()
        .flatten()
        .filter_map(|env| env.get(SECURITY)?.get(AUTH)?.as_object())
        .flatten();
    for (id, config) in each {
        if let Some(config) = config.as_object() {
            let merged = configs.entry(id.clone()).or_default();
            merged.extend(config.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
    }
    configs
}

/// The client certificate an environment names: each key from the private file, else the
/// shared one. A key file with no certificate names nothing.
fn client_certificate(
    private: Option<&Object>,
    shared: Option<&Object>,
) -> Option<crate::client_cert::ClientCertificate> {
    let setting = |key: &str| ssl_text(private, key).or_else(|| ssl_text(shared, key));
    Some(crate::client_cert::ClientCertificate {
        certificate: setting(CLIENT_CERTIFICATE)?,
        key: setting(CLIENT_CERTIFICATE_KEY),
        passphrase: ssl_text(private, CLIENT_CERTIFICATE_PASSPHRASE)
            .map(crate::client_cert::Passphrase::new),
    })
}

/// The text of the setting `key` in an environment's `SSLConfiguration`.
fn ssl_text(env: Option<&Object>, key: &str) -> Option<String> {
    env?.get(SSL)?.get(key)?.as_str().map(str::to_string)
}

fn checks_certificates(env: Option<&Object>) -> Option<bool> {
    env?.get(SSL)?.get(VERIFY)?.as_bool()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    fn files(shared: Value, private: Value) -> EnvFiles {
        parse(Some(&shared.to_string()), Some(&private.to_string())).unwrap()
    }

    #[test]
    fn auth_configs_come_from_security_auth_and_private_keys_win() {
        let files = files(
            json!({"dev": {"host": "h", "Security": {"Auth": {
                "api": {"Type": "OAuth2", "Client ID": "id", "Client Secret": "shared"},
                "odd": "not an object"
            }}}}),
            json!({"dev": {"Security": {"Auth": {
                "api": {"Client Secret": "{{secret}}"},
                "other": {"Type": "OAuth2"}
            }}}}),
        );
        let dev = &files.environments()[0];
        assert_eq!(
            serde_json::to_value(&dev.auth).unwrap(),
            json!({
                "api": {"Type": "OAuth2", "Client ID": "id", "Client Secret": "{{secret}}"},
                "other": {"Type": "OAuth2"}
            })
        );
        assert!(
            dev.variables.iter().all(|v| v.key != "Security"),
            "Security is not a variable"
        );
        assert_eq!(
            files.with_environments(std::slice::from_ref(dev)),
            files,
            "saving keeps Security"
        );
    }

    fn var(key: &str, value: &str, private: bool) -> EnvVariable {
        EnvVariable {
            key: key.into(),
            value: value.into(),
            enabled: true,
            private,
        }
    }

    fn env(name: &str, variables: Vec<EnvVariable>) -> Environment {
        Environment {
            client_certificate: None,
            structured: Default::default(),
            auth: Default::default(),
            id: name.into(),
            name: name.into(),
            variables,
            accept_invalid_certs: false,
        }
    }

    /// A team's files: a shared placeholder for the token, a port as a number, a `$shared`
    /// block and an object the app doesn't show.
    fn team() -> EnvFiles {
        files(
            json!({
                "$shared": {"version": "v1"},
                "dev": {"host": "localhost", "port": 8080, "debug": true, "token": "", "auth": {"type": "x"}},
                "prod": {"host": "api.example.com", "SSLConfiguration": {"verifyHostCertificate": false}}
            }),
            json!({"dev": {"token": "s3cret"}, "local": {"key": "k"}}),
        )
    }

    #[test]
    fn reads_both_files_with_private_values_winning() {
        let envs = team().environments();
        let mut dev = env(
            "dev",
            vec![
                var("host", "localhost", false),
                var("port", "8080", false),
                var("debug", "true", false),
                var("token", "s3cret", true),
            ],
        );
        let auth = Structured {
            value: json!({"type": "x"}),
            private: false,
        };
        dev.structured = [("auth".to_string(), auth)].into();
        assert_eq!(envs[0], dev);
        dev = env("prod", vec![var("host", "api.example.com", false)]);
        dev.accept_invalid_certs = true;
        assert_eq!(envs[1], dev);
        assert_eq!(envs[2], env("local", vec![var("key", "k", true)]));
        assert_eq!(envs.len(), 3);
    }

    #[test]
    fn missing_files_have_no_environments_and_a_bad_one_is_named() {
        assert!(parse(None, None).unwrap().environments().is_empty());
        let err = parse(Some("{}"), Some("[1]")).unwrap_err();
        assert_eq!(err.to_string(), "read http-client.private.env.json");
        assert!(err.source().is_some());
    }

    #[test]
    fn unedited_environments_save_as_the_same_files() {
        let team = team();
        assert_eq!(team.with_environments(&team.environments()), team);
    }

    #[test]
    fn editing_a_value_changes_only_that_value() {
        let team = team();
        let mut envs = team.environments();
        envs[0].variables[0].value = "127.0.0.1".into();
        let saved = team.with_environments(&envs);
        assert_eq!(
            saved.shared["dev"],
            json!({"host": "127.0.0.1", "port": 8080, "debug": true, "token": "", "auth": {"type": "x"}})
        );
        assert_eq!(saved.private, team.private);
        assert_eq!(saved.shared["$shared"], team.shared["$shared"]);
    }

    #[test]
    fn a_variable_moves_between_files_with_its_private_flag() {
        let team = team();
        let mut envs = team.environments();
        envs[0].variables[0].private = true; // host becomes a secret
        envs[0].variables[3].private = false; // token becomes shared
        let saved = team.with_environments(&envs);
        assert_eq!(
            saved.shared["dev"],
            json!({"port": 8080, "debug": true, "token": "s3cret", "auth": {"type": "x"}})
        );
        assert_eq!(saved.private["dev"], json!({"host": "localhost"}));
    }

    #[test]
    fn removed_variables_and_environments_leave_both_files() {
        let team = team();
        let mut envs = team.environments();
        envs[0].variables.retain(|v| v.key == "host");
        envs.truncate(1);
        let saved = team.with_environments(&envs);
        assert_eq!(
            saved.shared,
            *json!({"$shared": {"version": "v1"}, "dev": {"host": "localhost", "auth": {"type": "x"}}})
                .as_object()
                .unwrap()
        );
        assert_eq!(saved.private, *json!({"dev": {}}).as_object().unwrap());
    }

    #[test]
    fn a_new_environment_is_listed_in_the_shared_file_with_its_secrets_kept_private() {
        let new = env("ci", vec![var("token", "t", true)]);
        let saved = EnvFiles::default().with_environments(std::slice::from_ref(&new));
        assert_eq!(saved.shared["ci"], json!({}));
        assert_eq!(saved.private["ci"], json!({"token": "t"}));
        assert_eq!(saved.environments(), vec![new]);

        let shared_only = EnvFiles::default().with_environments(&[env("qa", vec![])]);
        assert!(shared_only.private.is_empty());
    }

    #[test]
    fn certificate_checks_are_written_where_the_file_keeps_them() {
        let mut checks_off = env("dev", vec![]);
        checks_off.accept_invalid_certs = true;
        let saved = EnvFiles::default().with_environments(&[checks_off.clone()]);
        assert_eq!(
            saved.shared["dev"],
            json!({"SSLConfiguration": {"verifyHostCertificate": false}})
        );
        assert_eq!(saved.environments(), vec![checks_off.clone()]);

        let on = env("dev", vec![]);
        assert_eq!(
            saved.with_environments(std::slice::from_ref(&on)).shared["dev"],
            json!({})
        );

        let in_private = files(
            json!({"dev": {}}),
            json!({"dev": {"SSLConfiguration": {"clientCertificate": "c.pem"}}}),
        );
        let saved = in_private.with_environments(&[checks_off]);
        assert_eq!(saved.shared["dev"], json!({}));
        assert_eq!(
            saved.private["dev"],
            json!({"SSLConfiguration": {"clientCertificate": "c.pem", "verifyHostCertificate": false}})
        );
        assert_eq!(saved.with_environments(&[on]).private, in_private.private);
    }

    #[test]
    fn a_key_passphrase_is_read_from_the_private_file_alone_and_never_written() {
        use crate::client_cert::Passphrase;
        let read = files(
            json!({
                "dev": {"SSLConfiguration": {"clientCertificate": "me.p12"}},
                "ci": {"SSLConfiguration": {
                    "clientCertificate": "me.p12", "clientCertificatePassphrase": "committed"
                }}
            }),
            json!({"dev": {"SSLConfiguration": {"clientCertificatePassphrase": "s3cret"}}}),
        );
        let passphrases: Vec<_> = read
            .environments_in(Path::new("/team"), Path::new("/me"))
            .into_iter()
            .map(|env| env.client_certificate.and_then(|cert| cert.passphrase))
            .collect();
        assert_eq!(passphrases, [Some(Passphrase::new("s3cret")), None]);

        let saved = read.with_environments(&read.environments());
        assert_eq!(saved, read, "a save keeps the files as they were");
    }

    #[test]
    fn a_client_certificate_is_read_private_first_and_kept_on_save() {
        use crate::client_cert::ClientCertificate;
        let read = files(
            json!({
                "dev": {"SSLConfiguration": {"clientCertificate": "shared.crt", "clientCertificateKey": "shared.key"}},
                "ci": {"SSLConfiguration": {"clientCertificate": "both.pem"}},
                "bad": {"SSLConfiguration": {"clientCertificate": 3, "clientCertificateKey": "k"}},
                "none": {}
            }),
            json!({"dev": {"SSLConfiguration": {"clientCertificate": "mine.crt"}}}),
        );
        let certs: Vec<_> = read
            .environments()
            .into_iter()
            .map(|env| (env.name, env.client_certificate))
            .collect();
        let cert = |certificate: &str, key: Option<&str>| {
            Some(ClientCertificate {
                certificate: certificate.into(),
                key: key.map(str::to_string),
                passphrase: None,
            })
        };
        assert_eq!(
            certs,
            [
                ("dev".to_string(), cert("mine.crt", Some("shared.key"))),
                ("ci".to_string(), cert("both.pem", None)),
                ("bad".to_string(), None),
                ("none".to_string(), None),
            ]
        );

        let mut envs = read.environments();
        envs[0].accept_invalid_certs = true;
        let saved = read.with_environments(&envs);
        assert_eq!(
            saved.shared["dev"]["SSLConfiguration"],
            json!({"clientCertificate": "shared.crt", "clientCertificateKey": "shared.key"})
        );
        assert_eq!(
            saved.private["dev"]["SSLConfiguration"],
            json!({"clientCertificate": "mine.crt", "verifyHostCertificate": false})
        );
        assert_eq!(
            saved.environments()[0].client_certificate,
            envs[0].client_certificate
        );

        // Compared as paths, which read `\\` and `/` alike on Windows.
        let paths = |env: &Environment| {
            let cert = env.client_certificate.clone()?;
            let key = cert.key.map(std::path::PathBuf::from);
            Some((std::path::PathBuf::from(cert.certificate), key))
        };
        let rooted = read.environments_in(Path::new("/team"), Path::new("/me"));
        assert_eq!(
            paths(&rooted[0]),
            Some(("/me/mine.crt".into(), Some("/team/shared.key".into())))
        );
        assert_eq!(paths(&rooted[1]), Some(("/team/both.pem".into(), None)));
        assert_eq!(paths(&rooted[3]), None);
    }

    #[test]
    fn an_explicit_check_or_a_non_object_setting_is_handled() {
        let explicit = files(
            json!({"dev": {"SSLConfiguration": {"verifyHostCertificate": true}}}),
            json!({}),
        );
        let envs = explicit.environments();
        assert!(!envs[0].accept_invalid_certs);
        assert_eq!(explicit.with_environments(&envs), explicit);

        let odd = files(json!({"dev": {"SSLConfiguration": "x"}}), json!({}));
        let mut off = odd.environments();
        off[0].accept_invalid_certs = true;
        assert_eq!(
            odd.with_environments(&off).shared["dev"],
            json!({"SSLConfiguration": {"verifyHostCertificate": false}})
        );
    }

    #[test]
    fn printing_indents_by_two_spaces_and_ends_in_a_newline() {
        let saved =
            EnvFiles::default().with_environments(&[env("dev", vec![var("a", "1", false)])]);
        assert_eq!(
            print(&saved.shared),
            "{\n  \"dev\": {\n    \"a\": \"1\"\n  }\n}\n"
        );
    }

    /// Environments with distinct names and keys: shared variables first, then secrets,
    /// as `environments` lists them.
    fn arb_envs() -> impl Strategy<Value = Vec<Environment>> {
        let vars = prop::collection::btree_map("[a-z]{1,4}", ("[ -~]{0,6}", any::<bool>()), 0..5);
        prop::collection::btree_map("[a-z][a-z0-9]{0,5}", (vars, any::<bool>()), 0..4).prop_map(
            |envs| {
                envs.into_iter()
                    .map(|(name, (vars, insecure))| {
                        let (secret, shared): (Vec<_>, Vec<_>) = vars
                            .into_iter()
                            .map(|(k, (v, p))| var(&k, &v, p))
                            .partition(|v| v.private);
                        let mut env = env(&name, shared.into_iter().chain(secret).collect());
                        env.accept_invalid_certs = insecure;
                        env
                    })
                    .collect()
            },
        )
    }

    #[test]
    fn a_private_value_replaces_a_shared_list_and_settings_are_no_variables() {
        let parsed = files(
            json!({"dev": {
                "a": [1], "b": [1], "c": [1], "d": "x", "e": null,
                "SSLConfiguration": {"verifyHostCertificate": true}, "Security": {"Auth": {}}
            }}),
            json!({"dev": {"b": {"n": 2}, "c": "plain", "d": [3]}}),
        );
        let env = &parsed.environments()[0];
        let held: Vec<(&str, &Value, bool)> = (env.structured.iter())
            .map(|(name, held)| (name.as_str(), &held.value, held.private))
            .collect();
        assert_eq!(
            held,
            [
                ("a", &json!([1]), false),
                ("b", &json!({"n": 2}), true),
                ("d", &json!([3]), true)
            ]
        );
        let saved = parsed.with_environments(&parsed.environments());
        assert_eq!(saved, parsed, "a save keeps them");
    }

    proptest! {
        #[test]
        fn saved_environments_read_back_the_same(envs in arb_envs()) {
            let saved = EnvFiles::default().with_environments(&envs);
            let printed = parse(Some(&print(&saved.shared)), Some(&print(&saved.private))).unwrap();
            prop_assert_eq!(printed.environments(), envs);
        }

        #[test]
        fn saving_what_was_read_changes_nothing(envs in arb_envs(), edit in arb_envs()) {
            let before = EnvFiles::default().with_environments(&envs);
            let after = before.with_environments(&edit);
            prop_assert_eq!(after.with_environments(&after.environments()), after.clone());
            // A save keeps the files' order of environments and variables, so compare sorted.
            let by_name = |mut envs: Vec<Environment>| {
                envs.sort_by(|a, b| a.name.cmp(&b.name));
                for env in &mut envs {
                    env.variables.sort_by(|a, b| (a.private, &a.key).cmp(&(b.private, &b.key)));
                }
                envs
            };
            prop_assert_eq!(by_name(after.environments()), by_name(edit));
        }
    }
}
