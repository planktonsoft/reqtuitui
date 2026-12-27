//! The files a request names (body files, script files, the file `>>` saves its response
//! to), found as JetBrains HTTP Client finds them: a relative path starts from the folder
//! of the request's own `.http` file. Every command reads and writes from the working
//! directory, so each path is rebased onto it once, before the request is sent.

use crate::body_files;
use crate::models::{ApiRequest, Handler};

/// The folder a request's relative file paths start from: the folder of the file in its id
/// (`file#place`), under `root`; `root` itself for a request read from no file.
pub fn dir_of(id: &str, root: &str) -> String {
    let dir = id
        .rsplit_once('#')
        .and_then(|(file, _)| file.rfind(['/', '\\']).map(|end| &file[..end]))
        .unwrap_or("");
    join(root, dir)
}

/// `path` under `dir`, joined with `/` (which Windows reads too); `path` as is when it is
/// absolute or `dir` is empty. A leading `./` goes, so the path reads as a person writes it.
pub fn join(dir: &str, path: &str) -> String {
    let path = path.strip_prefix("./").unwrap_or(path);
    let absolute = path.starts_with(['/', '\\']) || std::path::Path::new(path).is_absolute();
    match (path.is_empty(), dir.is_empty() || absolute) {
        (true, _) => dir.to_string(),
        (false, true) => path.to_string(),
        (false, false) => format!("{}/{path}", dir.trim_end_matches(['/', '\\'])),
    }
}

/// `request` with every file path it names made relative to the working directory, from
/// the folder of its own file under `root`.
pub fn rebase_request(mut request: ApiRequest, root: &str) -> ApiRequest {
    let dir = dir_of(&request.id, root);
    let script = |handler: Handler| match handler {
        Handler::File(path) => Handler::File(join(&dir, &path)),
        inline => inline,
    };
    request.body.content = request
        .body
        .content
        .map(|body| body_files::rebased(&body, &dir));
    request.pre_request = request.pre_request.into_iter().map(script).collect();
    request.response_handlers = request.response_handlers.into_iter().map(script).collect();
    if let Some(save) = &mut request.save_to {
        save.path = join(&dir, &save.path);
    }
    request
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{BodyType, HttpMethod, RequestBody, SaveTo};

    #[test]
    fn paths_start_from_the_folder_of_the_requests_file() {
        assert_eq!(dir_of("api/users.http#2", "http"), "http/api");
        assert_eq!(dir_of("users.http#0", "http"), "http");
        assert_eq!(dir_of("api\\users.http#0", ""), "api");
        assert_eq!(dir_of("a/b/c.http#1", ""), "a/b");
        assert_eq!(dir_of("new-request-7", "http"), "http");
        assert_eq!(join("http/api", "./a.js"), "http/api/a.js");
        assert_eq!(join("http/api/", "a.js"), "http/api/a.js");
        assert_eq!(join("", "./a.js"), "a.js");
        assert_eq!(join("d", "/abs/a.js"), "/abs/a.js");
        assert_eq!(join("d", "\\share\\a.js"), "\\share\\a.js");
        assert_eq!(join("d", ""), "d");
    }

    #[test]
    fn every_file_a_request_names_is_found_from_its_folder() {
        let request = ApiRequest {
            in_place: Default::default(),
            imports: vec![],
            id: "api/orders.http#1".into(),
            name: "order".into(),
            url: "http://h/{{x}}".into(),
            method: HttpMethod::POST,
            headers: Default::default(),
            body: RequestBody {
                body_type: BodyType::RawText,
                content: Some("< ./photo.bin".into()),
            },
            response_handlers: vec![
                Handler::Script("x".into()),
                Handler::File("./check.js".into()),
            ],
            pre_request: vec![Handler::File("sign.js".into())],
            save_to: Some(Box::new(SaveTo {
                path: "./out/{{id}}.json".into(),
                overwrite: true,
            })),
            directives: Default::default(),
        };
        let got = rebase_request(request, "http");
        assert_eq!(got.body.content.as_deref(), Some("< http/api/photo.bin"));
        assert_eq!(
            got.response_handlers,
            [
                Handler::Script("x".into()),
                Handler::File("http/api/check.js".into())
            ],
            "inline scripts are left as written"
        );
        assert_eq!(got.pre_request, [Handler::File("http/api/sign.js".into())]);
        assert_eq!(
            got.save_to,
            Some(Box::new(SaveTo {
                path: "http/api/out/{{id}}.json".into(),
                overwrite: true
            }))
        );
        assert_eq!(got.url, "http://h/{{x}}");
    }
}
