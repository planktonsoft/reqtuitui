//! The window's side of [`crate::remote`]: answers each agent that connects, telling the
//! window what it asked and, for a send, each request sent and its response, so the
//! window shows them as they happen.

use std::fs;
use std::path::{Path, PathBuf};

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;

use crate::app::UiMessage;
use crate::cookies::CookieJar;
use crate::engine::Tap;
use crate::errors;
use crate::models::{ApiRequest, Environment};
use crate::remote::{self, Answer, Ask, Event, Located, Note, Pane, Reply};
use crate::remote_socket;
use crate::reuse;
use crate::run;
use crate::send::{self, Options};
use crate::send_cli;
use crate::shell::Execution;

/// What sends a request: the network, or a fake in tests.
pub trait Executor:
    Fn(ApiRequest, Option<Environment>, CookieJar, Tap) -> Execution + Clone + Send + Sync + 'static
{
}

impl<E> Executor for E where
    E: Fn(ApiRequest, Option<Environment>, CookieJar, Tap) -> Execution
        + Clone
        + Send
        + Sync
        + 'static
{
}

/// What an agent's connection needs: the window to tell, the window's folder of `.http`
/// files (canonical), and what sends requests.
#[derive(Clone)]
pub struct Window<E> {
    pub ui: mpsc::Sender<UiMessage>,
    pub root: PathBuf,
    pub execute: E,
}

/// Listens at `place` for agents while the window is open, serving each as it connects;
/// tells the window why when it can't. Stops when the window closes.
#[cfg(any(unix, windows))]
pub async fn listen<E: Executor>(place: Result<PathBuf, String>, window: Window<E>) {
    let why = match listening(place).await {
        Ok(mut listener) => window.serve_all(&mut listener).await,
        Err(why) => why,
    };
    window.tell(Event::Note(Note::Unavailable(why))).await;
}

/// The window's socket or pipe at `place`, or why it can't have one.
#[cfg(any(unix, windows))]
async fn listening(place: Result<PathBuf, String>) -> Result<remote_socket::Listener, String> {
    let place = place?;
    match remote_socket::listen(&place).await {
        Ok(Some(listener)) => Ok(listener),
        Ok(None) => Err("another reqtuitui window in this directory takes them".into()),
        Err(e) => Err(format!("listen at {}: {e}", place.display())),
    }
}

impl<E: Executor> Window<E> {
    /// Serves each agent that connects to `listener`, each on its own task; returns why it
    /// stopped taking them.
    #[cfg(any(unix, windows))]
    async fn serve_all(&self, listener: &mut remote_socket::Listener) -> String {
        loop {
            match listener.accept().await {
                Ok(stream) => {
                    let window = self.clone();
                    tokio::spawn(async move { window.serve(stream).await });
                }
                Err(e) => return format!("accept an agent: {e}"),
            }
        }
    }

    /// Tells the window `event`. Nobody is listening only once the window is closing, and
    /// then there is nothing left to show.
    async fn tell(&self, event: Event) {
        self.ui.send(UiMessage::Agent(event)).await.ok();
    }

    /// Serves the agent on `stream`: reads its one ask, answers it, and tells the window
    /// it came and went. A connection that breaks off is the agent's loss alone.
    pub async fn serve(&self, mut stream: impl AsyncRead + AsyncWrite + Unpin) {
        self.tell(Event::Note(Note::Connected)).await;
        let answer = match remote_socket::read_line(&mut stream).await {
            Ok(Some(line)) => match remote::read_ask(&line) {
                Ok(ask) => self.answer(ask).await,
                Err(e) => Answer::failed(e),
            },
            Ok(None) => Answer::failed("no ask came".into()),
            Err(e) => Answer::failed(format!("read the ask: {e}")),
        };
        // The agent may have gone; it has nobody else to tell.
        remote_socket::write_line(&mut stream, &remote::answer_line(&answer))
            .await
            .ok();
        self.tell(Event::Note(Note::Disconnected)).await;
    }

    /// Does what `ask` asks, telling the window of it before and after.
    async fn answer(&self, ask: Ask) -> Answer {
        let said = remote::describe(&ask);
        self.tell(Event::Note(Note::Asked(said.clone()))).await;
        let answer = match ask {
            Ask::Show { file, name, pane } => self.show(&file, &name, pane).await,
            Ask::Send(options) => self.send(&options).await,
        };
        self.tell(Event::Note(Note::Answered(said, answer.exit)))
            .await;
        answer
    }

    /// Has the window show the request named `name` in `file` in `pane`.
    async fn show(&self, file: &Path, name: &str, pane: Pane) -> Answer {
        let at = match self.locate(file, name) {
            Ok(at) => at,
            Err(e) => return Answer::failed(e),
        };
        let (reply, shown) = Reply::channel();
        self.tell(Event::Show(at, pane, reply)).await;
        match shown.await {
            Ok(Ok(())) => Answer::done(0, String::new()),
            Ok(Err(e)) => Answer::failed(e),
            Err(_) => Answer::failed("the window closed".into()),
        }
    }

    /// The request named `name` in `file`, as the window names it, or why it can't show it.
    fn locate(&self, file: &Path, name: &str) -> Result<Located, String> {
        let shown = file.display().to_string();
        let text = fs::read_to_string(file).map_err(|e| format!("read {shown}: {e}"))?;
        let planned = run::requests(&shown, &text);
        let chosen = send::chosen(&planned, planned.len(), Some(name))
            .map_err(|e| format!("{shown}: {e}"))?;
        let index = chosen
            .iter()
            .find(|c| c.asked)
            .expect("the asked request")
            .index;
        let file = self.within(file).ok_or_else(|| {
            format!(
                "{shown} is not in the window's folder {}",
                self.root.display()
            )
        })?;
        Ok(Located {
            file,
            index,
            name: name.to_string(),
        })
    }

    /// `file` as the window names it, if it is in the window's folder.
    fn within(&self, file: &Path) -> Option<String> {
        remote::within(&self.root, &file.canonicalize().ok()?)
    }

    /// Sends as `reqtuitui send` does with `options`, telling the window of each request
    /// it has, and answers with what `send` prints and its exit status.
    async fn send(&self, options: &Options) -> Answer {
        let execute = |request: ApiRequest, env, jar, tap| {
            // The request's own file: a `run` line or an import may take it from another.
            let file = self.within(Path::new(&reuse::file_of(&request.id)));
            self.forwarded(file.as_deref(), request, env, jar, tap)
        };
        let mut out = vec![];
        // A send fails only before it prints anything: no such file, request or environment.
        match send_cli::start(options, &execute, &mut out).await {
            Ok(exit) => Answer::done(exit, String::from_utf8_lossy(&out).into_owned()),
            Err(e) => Answer::failed(errors::chain(e.as_ref())),
        }
    }

    /// Sends `request` of `file` (as the window names it, if it has it), telling the window
    /// when it starts and how it ends.
    fn forwarded(
        &self,
        file: Option<&str>,
        request: ApiRequest,
        env: Option<Environment>,
        jar: CookieJar,
        tap: Tap,
    ) -> Execution {
        let at = file.and_then(|file| {
            Some(Located {
                file: file.to_string(),
                index: remote::index_in_file(&request.id)?,
                name: request.name.clone(),
            })
        });
        let window = self.clone();
        let sending = (self.execute)(request, env, jar, tap);
        Box::pin(async move {
            let Some(at) = at else {
                return sending.await;
            };
            window.tell(Event::Started(at.clone())).await;
            let result = sending.await;
            window.tell(Event::Completed(at, result.clone())).await;
            result
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ApiResponse;
    use std::sync::{Arc, Mutex};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("reqtuitui-serve-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(dir.join("http")).unwrap();
            Self(dir.canonicalize().unwrap())
        }

        fn put(&self, name: &str, text: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, text).unwrap();
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    const API: &str = "### login
POST http://h/login

### me
GET http://h/me/{{login.response.body.$.token}}

### down
GET http://h/fail
";

    type Sent = Arc<Mutex<Vec<String>>>;

    /// Answers every request with a token, except URLs holding "fail".
    fn fake(sent: Sent) -> impl Executor {
        move |req: ApiRequest, _env, _jar, _tap| -> Execution {
            sent.lock()
                .unwrap()
                .push(crate::sent_url::unmarked(&req.url));
            Box::pin(async move {
                if crate::sent_url::unmarked(&req.url).contains("fail") {
                    return Err("refused".to_string());
                }
                Ok(ApiResponse {
                    stream: None,
                    messages: None,
                    status_code: 200,
                    headers: vec![],
                    body: r#"{"token":"t-1"}"#.into(),
                    duration_ms: 1,
                    url: crate::sent_url::unmarked(&req.url),
                    raw: None,
                })
            })
        }
    }

    /// A window over `dir`'s `http` folder, and what it is told.
    fn window(dir: &TempDir, sent: Sent) -> (Window<impl Executor>, mpsc::Receiver<UiMessage>) {
        let (ui, told) = mpsc::channel(100);
        let window = Window {
            ui,
            root: dir.0.join("http"),
            execute: fake(sent),
        };
        (window, told)
    }

    /// `event` in a few words.
    fn word(event: &Event) -> String {
        match event {
            Event::Note(Note::Connected) => "connected".into(),
            Event::Note(Note::Disconnected) => "disconnected".into(),
            Event::Note(Note::Asked(ask)) => format!("asked {ask}"),
            Event::Show(at, pane, _) => format!("show {} {pane:?}", at.id()),
            Event::Started(at) => format!("started {} {}", at.id(), at.name),
            Event::Completed(at, result) => format!("completed {} {}", at.id(), result.is_ok()),
            Event::Note(Note::Answered(ask, exit)) => format!("answered {ask} {exit}"),
            Event::Note(Note::Unavailable(why)) => format!("unavailable {why}"),
        }
    }

    /// Serves `line` as an agent's ask and returns the answer and what the window was told,
    /// the window answering each show with `shown`.
    async fn asked<E: Executor>(
        window: &Window<E>,
        told: &mut mpsc::Receiver<UiMessage>,
        line: &str,
        shown: Result<(), String>,
    ) -> (Answer, Vec<String>) {
        crate::test_support::within(async {
            let (mut agent, server) = tokio::io::duplex(1 << 16);
            remote_socket::write_line(&mut agent, line).await.unwrap();
            let mut events = vec![];
            let mut hear = |message: UiMessage| {
                let UiMessage::Agent(event) = message else {
                    panic!("only agents' events")
                };
                events.push(word(&event));
                if let Event::Show(_, _, reply) = event {
                    reply.answer(shown.clone());
                }
            };
            let serving = window.serve(server);
            tokio::pin!(serving);
            loop {
                tokio::select! {
                    () = &mut serving => break,
                    Some(message) = told.recv() => hear(message),
                }
            }
            while let Ok(message) = told.try_recv() {
                hear(message);
            }
            let line = remote_socket::read_line(agent).await.unwrap().unwrap();
            (remote::read_answer(&line).unwrap(), events)
        })
        .await
    }

    fn send_line(file: &Path, name: &str, json: bool) -> String {
        remote::ask_line(&Ask::Send(Options {
            file: file.to_path_buf(),
            name: Some(name.into()),
            json,
            ..Options::default()
        }))
    }

    fn show_line(file: &Path, name: &str, pane: Pane) -> String {
        remote::ask_line(&Ask::Show {
            file: file.to_path_buf(),
            name: name.into(),
            pane,
        })
    }

    #[tokio::test]
    async fn a_send_answers_as_send_does_and_the_window_sees_each_request() {
        let dir = TempDir::new();
        let file = dir.put("http/api.http", API);
        let sent = Sent::default();
        let (window, mut ui) = window(&dir, sent.clone());
        let (answer, events) = asked(&window, &mut ui, &send_line(&file, "me", true), Ok(())).await;

        let mut out = vec![];
        let options = Options {
            file: file.clone(),
            name: Some("me".into()),
            json: true,
            ..Options::default()
        };
        let exit = send_cli::start(&options, &fake(Sent::default()), &mut out)
            .await
            .unwrap();
        assert_eq!(answer, Answer::done(exit, String::from_utf8(out).unwrap()));
        assert_eq!(answer.exit, 0);
        assert_eq!(*sent.lock().unwrap(), ["http://h/login", "http://h/me/t-1"]);
        let ask = format!("send {}#me", file.display());
        assert_eq!(
            events,
            [
                "connected".to_string(),
                format!("asked {ask}"),
                "started api.http#0 login".into(),
                "completed api.http#0 true".into(),
                "started api.http#1 me".into(),
                "completed api.http#1 true".into(),
                format!("answered {ask} 0"),
                "disconnected".into(),
            ]
        );
    }

    #[tokio::test]
    async fn a_failed_send_exits_one_and_one_that_cannot_send_says_why() {
        let dir = TempDir::new();
        let file = dir.put("http/api.http", API);
        let (window, mut ui) = window(&dir, Sent::default());
        let (answer, _) = asked(&window, &mut ui, &send_line(&file, "down", false), Ok(())).await;
        assert_eq!(answer.exit, 1);
        assert!(answer.output.contains("refused"), "{}", answer.output);
        assert_eq!(answer.error, None);

        let (answer, events) =
            asked(&window, &mut ui, &send_line(&file, "nobody", false), Ok(())).await;
        assert_eq!(answer.exit, remote::CANNOT);
        let error = answer.error.unwrap();
        assert!(error.contains("no request named \"nobody\""), "{error}");
        assert!(
            events.iter().any(|e| e.ends_with("#nobody 2")),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn a_file_outside_the_window_is_sent_but_not_shown() {
        let dir = TempDir::new();
        let file = dir.put("api.http", API);
        let (window, mut ui) = window(&dir, Sent::default());
        let (answer, events) = asked(&window, &mut ui, &send_line(&file, "me", true), Ok(())).await;
        assert_eq!(answer.exit, 0);
        assert!(
            !events.iter().any(|e| e.starts_with("started")),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn show_asks_the_window_and_answers_what_it_said() {
        let dir = TempDir::new();
        let file = dir.put("http/api.http", API);
        let (window, mut ui) = window(&dir, Sent::default());
        let (answer, events) = asked(
            &window,
            &mut ui,
            &show_line(&file, "me", Pane::Response),
            Ok(()),
        )
        .await;
        assert_eq!(answer, Answer::done(0, String::new()));
        assert!(
            events.contains(&"show api.http#1 Response".to_string()),
            "{events:?}"
        );
        let busy = Err("the window is busy: an editor is zoomed".to_string());
        let (answer, _) = asked(
            &window,
            &mut ui,
            &show_line(&file, "me", Pane::Sidebar),
            busy,
        )
        .await;
        assert_eq!(
            answer.error.as_deref(),
            Some("the window is busy: an editor is zoomed")
        );
    }

    #[tokio::test]
    async fn show_says_why_it_cannot_find_the_request() {
        let dir = TempDir::new();
        let inside = dir.put("http/api.http", API);
        let outside = dir.put("api.http", API);
        let (window, mut ui) = window(&dir, Sent::default());
        let (answer, _) = asked(
            &window,
            &mut ui,
            &show_line(&inside, "nobody", Pane::Request),
            Ok(()),
        )
        .await;
        let error = answer.error.unwrap();
        assert!(
            error.ends_with("no request named \"nobody\" (found: login, me, down)"),
            "{error}"
        );
        let (answer, _) = asked(
            &window,
            &mut ui,
            &show_line(&outside, "me", Pane::Request),
            Ok(()),
        )
        .await;
        let error = answer.error.unwrap();
        assert!(error.contains("is not in the window's folder"), "{error}");
        let missing = dir.0.join("http/none.http");
        let (answer, _) = asked(
            &window,
            &mut ui,
            &show_line(&missing, "me", Pane::Request),
            Ok(()),
        )
        .await;
        let error = answer.error.unwrap();
        assert!(
            error.starts_with(&format!("read {}: ", missing.display())),
            "{error}"
        );
    }

    #[tokio::test]
    async fn a_bad_or_missing_ask_is_answered_with_why() {
        crate::test_support::within(async {
            let dir = TempDir::new();
            let (window, mut ui) = window(&dir, Sent::default());
            let (answer, events) = asked(&window, &mut ui, "hello", Ok(())).await;
            assert!(
                answer
                    .error
                    .unwrap()
                    .starts_with("read the ask \"hello\\n\": ")
            );
            assert_eq!(events, ["connected", "disconnected"]);

            let (mut agent, server) = tokio::io::duplex(1024);
            tokio::io::AsyncWriteExt::shutdown(&mut agent)
                .await
                .unwrap();
            window.serve(server).await;
            let line = remote_socket::read_line(agent).await.unwrap().unwrap();
            assert_eq!(
                remote::read_answer(&line).unwrap().error.as_deref(),
                Some("no ask came")
            );
        })
        .await
    }

    #[cfg(any(unix, windows))]
    #[tokio::test]
    async fn the_window_listens_and_says_why_when_it_cannot() {
        crate::test_support::within(async {
            let dir = TempDir::new();
            let file = dir.put("http/api.http", API);
            let (window, mut ui) = window(&dir, Sent::default());
            let unavailable = |ui: &mut mpsc::Receiver<UiMessage>| match ui.try_recv() {
                Ok(UiMessage::Agent(Event::Note(Note::Unavailable(why)))) => why,
                _ => panic!("not told why"),
            };
            listen(Err("find the user's data directory".into()), window.clone()).await;
            assert_eq!(unavailable(&mut ui), "find the user's data directory");
            let unreachable = unreachable_place(&file);
            listen(Ok(unreachable.clone()), window.clone()).await;
            let why = unavailable(&mut ui);
            assert!(
                why.starts_with(&format!("listen at {}: ", unreachable.display())),
                "{why}"
            );

            // Short, as a socket's path has a length limit; in a folder of its own, as the
            // window makes its socket's folder owner-only.
            let folder =
                std::env::temp_dir().join(format!("rq-{}", &uuid::Uuid::new_v4().to_string()[..8]));
            let place = crate::test_support::agent_place(&folder);
            let listening = tokio::spawn(listen(Ok(place.clone()), window.clone()));
            let ask = Ask::Send(Options {
                file: file.clone(),
                name: Some("login".into()),
                ..Options::default()
            });
            let answer = loop {
                if let Some(answer) = crate::remote_cli::ask_window(&place, &ask).await.unwrap() {
                    break answer;
                }
                assert!(!listening.is_finished(), "the window stopped listening");
                tokio::task::yield_now().await;
            };
            assert_eq!(answer.exit, 0, "{answer:?}");
            listen(Ok(place.clone()), window.clone()).await;
            let mut why = String::new();
            while let Ok(message) = ui.try_recv() {
                if let UiMessage::Agent(Event::Note(Note::Unavailable(said))) = message {
                    why = said;
                }
            }
            assert_eq!(why, "another reqtuitui window in this directory takes them");
            listening.abort();
            listening.await.ok();
            assert!(
                crate::remote_cli::ask_window(&place, &ask)
                    .await
                    .unwrap()
                    .is_none(),
                "the window's place goes with it"
            );
            #[cfg(unix)]
            {
                assert!(!place.exists(), "the socket file goes with the window");
                std::fs::remove_dir_all(&folder).expect("remove the socket's folder");
            }
        })
        .await
    }

    /// A place no window can listen at: under a file on Unix, a name too long for a pipe on
    /// Windows.
    #[cfg(any(unix, windows))]
    fn unreachable_place(file: &Path) -> PathBuf {
        #[cfg(unix)]
        return file.join("p.sock");
        #[cfg(windows)]
        return {
            let _ = file;
            PathBuf::from(format!(r"\\.\pipe\{}", "x".repeat(300)))
        };
    }

    #[tokio::test]
    async fn a_window_that_closed_cannot_show() {
        crate::test_support::within(async {
            let dir = TempDir::new();
            let file = dir.put("http/api.http", API);
            let (ui, told) = mpsc::channel(100);
            drop(told);
            let window = Window {
                ui,
                root: dir.0.join("http"),
                execute: fake(Sent::default()),
            };
            let (mut agent, server) = tokio::io::duplex(1 << 16);
            remote_socket::write_line(&mut agent, &show_line(&file, "me", Pane::Request))
                .await
                .unwrap();
            window.serve(server).await;
            let line = remote_socket::read_line(agent).await.unwrap().unwrap();
            assert_eq!(
                remote::read_answer(&line).unwrap().error.as_deref(),
                Some("the window closed")
            );
        })
        .await
    }
}
