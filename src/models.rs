use serde::{Deserialize, Serialize};
use std::collections::HashMap;

// -----------------------------------------
// 1. ENVIRONMENT MODELS
// -----------------------------------------

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct EnvVariable {
    pub key: String,
    pub value: String,
    pub enabled: bool,
    /// Kept in the git-ignored `http-client.private.env.json` instead of the shared
    /// `http-client.env.json`, because it is a secret.
    #[serde(default)]
    pub private: bool,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct Environment {
    pub id: String,
    pub name: String,
    pub variables: Vec<EnvVariable>,
    /// Send this environment's requests without checking TLS certificates, for dev servers
    /// with self-signed ones. Off unless the user turns it off for this environment; saved
    /// environments from before the setting existed load with checks on.
    #[serde(default)]
    pub accept_invalid_certs: bool,
    /// Auth configs by id, from JetBrains' `Security.Auth` in the env files (a private
    /// key overrides the shared one), used by `{{$auth.token("id")}}`. Read only: saving
    /// an environment keeps the files' own `Security` as it was.
    #[serde(default)]
    pub auth: AuthConfigs,
    /// The client certificate every request in this environment presents, from JetBrains'
    /// `SSLConfiguration` in the env files; its paths are taken from the env files' folder
    /// once read. Read only: saving keeps the files' own `SSLConfiguration` keys.
    #[serde(default)]
    pub client_certificate: Option<crate::client_cert::ClientCertificate>,
    /// The variables that hold a list or an object in the env files, by name (a private one
    /// overrides the shared one). Read only, and not among `variables`: saving keeps them as
    /// they were.
    #[serde(default)]
    pub structured: std::collections::BTreeMap<String, Structured>,
}

/// A list or an object an environment holds.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct Structured {
    pub value: serde_json::Value,
    /// It comes from the git-ignored private env file.
    pub private: bool,
}

/// Each auth config's keys and values as written, by the config's id.
pub type AuthConfigs =
    std::collections::BTreeMap<String, serde_json::Map<String, serde_json::Value>>;

// -----------------------------------------
// 2. REQUEST MODELS
// -----------------------------------------

// Variant names are the HTTP method tokens and are also the serialized form
// stored in sled, so renaming them to `Get`, `Post`... would break saved data.
#[allow(clippy::upper_case_acronyms)]
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub enum HttpMethod {
    GET,
    POST,
    PUT,
    DELETE,
    PATCH,
    OPTIONS,
    HEAD,
    /// A GraphQL query, sent as a JSON `POST` (see [`crate::graphql`]).
    GRAPHQL,
    /// A WebSocket conversation: its body is the messages to send (see
    /// [`crate::websocket`]).
    WEBSOCKET,
    /// A `run` block: it sends requests of other files instead of one of its own (see
    /// [`crate::reuse`]).
    RUN,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub enum BodyType {
    None,
    RawJson,
    RawText,
    FormData,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct RequestBody {
    pub body_type: BodyType,
    pub content: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ApiRequest {
    pub id: String,
    pub name: String,
    pub url: String,
    pub method: HttpMethod,
    pub headers: HashMap<String, String>,
    pub body: RequestBody,
    /// The JetBrains response handlers after the request in its `.http` file, in order.
    /// The file keeps them; the app runs them once a response arrives.
    #[serde(default)]
    pub response_handlers: Vec<Handler>,
    /// The JetBrains pre-request scripts above the request line, in order. The file keeps
    /// them; the app runs them before each send.
    #[serde(default)]
    pub pre_request: Vec<Handler>,
    /// Where a `>> path` (or `>>! path`) line after the request saves its response's body.
    /// Boxed, as `directives` is.
    #[serde(default)]
    pub save_to: Option<Box<SaveTo>>,
    /// What its `# @` lines ask of its send: redirects, the jar, timeouts, history.
    /// Boxed: most requests have none, and the tree holds requests by value.
    #[serde(default)]
    pub directives: Box<crate::directives::Directives>,
    /// Its file's `@name = value` lines, which fill its `{{name}}`s after its request
    /// variables and before the globals. The file keeps them; saving writes none.
    #[serde(default)]
    pub in_place: crate::in_place::InPlace,
    /// The paths on its file's `import` lines, as written: the files whose requests it may
    /// name. The file keeps them; saving writes none.
    #[serde(default)]
    pub imports: Vec<String>,
    // No `deny_unknown_fields`: requests saved by older versions still carry
    // the removed `pre_script`/`post_script` fields and must keep loading.
}

// -----------------------------------------
// 3. COLLECTION MODELS
// -----------------------------------------

/// A JetBrains script: a response handler (`> ...` after a request) or a pre-request
/// script (`< ...` above it).
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub enum Handler {
    /// `> {% script %}` / `< {% script %}`: the JavaScript between the markers.
    Script(String),
    /// `> path/to/handler.js` / `< path/to/script.js`: a script in another file.
    File(String),
}

/// A `>> path` line after a request: save the response's body to `path`. Without `!`, a
/// file already there is kept and the body goes to a new name beside it (`out-1.json`);
/// `>>! path` replaces it.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct SaveTo {
    pub path: String,
    pub overwrite: bool,
}

/// A Collection can contain direct requests or nested folders
#[derive(Debug, Serialize, Deserialize, Clone)]
pub enum CollectionItem {
    Request(ApiRequest),
    Folder(Folder),
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Folder {
    pub id: String,
    pub name: String,
    pub items: Vec<CollectionItem>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Collection {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub items: Vec<CollectionItem>,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct ApiResponse {
    pub status_code: u16,
    /// Every header in the order received; a name sent more than once (e.g. two
    /// `Set-Cookie`) appears once per value.
    pub headers: Vec<(String, String)>,
    pub body: String,
    pub duration_ms: u128,
    /// The final URL after redirects: the URL the `Set-Cookie` headers came from.
    pub url: String,
    /// The body's bytes as received, when `body` does not hold them exactly (a binary body,
    /// or another charset). Kept in memory only: a response read back from history has its
    /// text alone.
    #[serde(skip)]
    pub raw: Option<Vec<u8>>,
    /// A WebSocket request's conversation, in order; none for an HTTP response, whose
    /// `body` is what it says. A WebSocket response's `body` is the conversation as text.
    #[serde(default)]
    pub messages: Option<Vec<crate::websocket::Message>>,
    /// A streamed response's lines and how its reading ended; none for any other. Its
    /// `body` is every line received, as text.
    #[serde(default)]
    pub stream: Option<crate::stream::Record>,
}

impl ApiResponse {
    /// The body as received, byte for byte where it is known.
    pub fn bytes(&self) -> &[u8] {
        self.raw.as_deref().unwrap_or(self.body.as_bytes())
    }

    /// The `Content-Type` header's value, if the response has one.
    pub fn content_type(&self) -> Option<&str> {
        content_type(&self.headers)
    }
}

/// The `Content-Type` among `headers`, matched in any case, if there is one.
pub fn content_type(headers: &[(String, String)]) -> Option<&str> {
    headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| value.as_str())
}
