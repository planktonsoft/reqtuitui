//! The shell of `reqtuitui remote`: asks the window open in this directory what
//! [`crate::remote`] reads from the command line, and prints its answer as `send` would.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use crate::remote::{self, Answer, Ask, Command};
use crate::remote_socket;

/// Runs `reqtuitui remote` with `args`, the words after `remote`.
pub async fn main(args: &[String]) -> ExitCode {
    let ask = match remote::parse_args(args) {
        Ok(Command::Help) => {
            println!("{}", remote::USAGE);
            return ExitCode::SUCCESS;
        }
        Ok(Command::Ask(ask)) => ask,
        Err(e) => {
            eprintln!("reqtuitui remote: {e}\n\n{}", remote::USAGE);
            return ExitCode::from(remote::CANNOT);
        }
    };
    let answer = match here() {
        Ok(place) => answer_from(&place, &ask).await,
        Err(e) => Answer::failed(e),
    };
    ExitCode::from(print(
        &answer,
        &mut io::stdout().lock(),
        &mut io::stderr().lock(),
    ))
}

/// Where the window open in the current directory listens.
pub fn here() -> Result<PathBuf, String> {
    let project = std::env::current_dir()
        .and_then(|dir| dir.canonicalize())
        .map_err(|e| format!("find the current directory: {e}"))?;
    place_for(&project)
}

/// Where the window open in `project`, a canonical path, listens: a socket in the user's
/// data directory.
#[cfg(not(windows))]
pub fn place_for(project: &Path) -> Result<PathBuf, String> {
    let data = dirs::data_dir().ok_or("find the user's data directory")?;
    Ok(remote_socket::place(&data, project))
}

/// Where the window open in `project`, a canonical path, listens: a pipe named for the
/// current user.
#[cfg(windows)]
pub fn place_for(project: &Path) -> Result<PathBuf, String> {
    let sid = crate::windows::security::current_user()
        .map_err(|e| format!("find the current user's SID: {e}"))?;
    Ok(remote_socket::pipe_name(&sid, project))
}

/// The answer of the window at `place` to `ask`, or why there is none. Paths go as given:
/// the window was started in this same directory, so reads them as `send` here would.
async fn answer_from(place: &Path, ask: &Ask) -> Answer {
    if !remote_socket::SUPPORTED {
        return Answer::failed("driving a window is not supported on this platform yet".into());
    }
    match ask_window(place, ask).await {
        Ok(Some(answer)) => answer,
        Ok(None) => Answer::failed(
            "no reqtuitui window is open in this directory; start one with `reqtuitui` here".into(),
        ),
        Err(e) => Answer::failed(e),
    }
}

/// Prints `answer`: what the window's send printed to `out`, why nothing was done to
/// `err`. Returns the exit status.
fn print(answer: &Answer, out: &mut impl Write, err: &mut impl Write) -> u8 {
    let printed = out
        .write_all(answer.output.as_bytes())
        .and_then(|()| out.flush());
    let error = match (&answer.error, printed) {
        (Some(error), _) => Some(error.clone()),
        (None, Err(e)) => Some(format!("print the answer: {e}")),
        (None, Ok(())) => None,
    };
    match error {
        // Nowhere is left to say it; the exit status still does.
        Some(error) => {
            writeln!(err, "reqtuitui remote: {error}").ok();
            answer.exit.max(1)
        }
        None => answer.exit,
    }
}

/// The answer of the window listening at `place` to `ask`; `None` when no window
/// listens there, as on platforms where none can yet.
pub async fn ask_window(place: &Path, ask: &Ask) -> Result<Option<Answer>, String> {
    #[cfg(any(unix, windows))]
    return asked_over_socket(place, ask).await;
    #[cfg(not(any(unix, windows)))]
    return Ok(None);
}

/// [`ask_window`] over the socket or pipe at `place`.
#[cfg(any(unix, windows))]
async fn asked_over_socket(place: &Path, ask: &Ask) -> Result<Option<Answer>, String> {
    let at = || place.display().to_string();
    let Some(mut stream) = remote_socket::connect(place)
        .await
        .map_err(|e| format!("connect to the window at {}: {e}", at()))?
    else {
        return Ok(None);
    };
    remote_socket::write_line(&mut stream, &remote::ask_line(ask))
        .await
        .map_err(|e| format!("ask the window at {}: {e}", at()))?;
    let line = remote_socket::read_line(&mut stream)
        .await
        .map_err(|e| format!("read the answer of the window at {}: {e}", at()))?
        .ok_or("the window closed before it answered")?;
    remote::read_answer(&line).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::Pane;
    use crate::send::Options;

    fn printed(answer: &Answer) -> (u8, String, String) {
        let (mut out, mut err) = (vec![], vec![]);
        let exit = print(answer, &mut out, &mut err);
        let text = |bytes| String::from_utf8(bytes).unwrap();
        (exit, text(out), text(err))
    }

    #[test]
    fn the_answer_prints_as_send_would() {
        assert_eq!(
            printed(&Answer::done(1, "a\nb\n".into())),
            (1, "a\nb\n".into(), String::new())
        );
        let failed = Answer {
            output: "a\n".into(),
            ..Answer::failed("no request named \"x\"".into())
        };
        assert_eq!(
            printed(&failed),
            (
                2,
                "a\n".into(),
                "reqtuitui remote: no request named \"x\"\n".into()
            )
        );
    }

    /// Takes nothing: every write fails.
    struct Full;

    impl Write for Full {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("disk full"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn an_answer_that_cannot_be_printed_fails() {
        let mut err = vec![];
        let exit = print(&Answer::done(0, "a".into()), &mut Full, &mut err);
        assert_eq!(exit, 1);
        assert_eq!(
            String::from_utf8(err).unwrap(),
            "reqtuitui remote: print the answer: disk full\n"
        );
        assert_eq!(
            print(&Answer::done(0, String::new()), &mut Full, &mut vec![]),
            0
        );
        assert_eq!(
            print(&Answer::failed("x".into()), &mut vec![], &mut Full),
            2
        );
    }

    #[tokio::test]
    async fn main_exits_0_for_help_and_2_for_what_it_cannot_do() {
        let words = |args: &[&str]| args.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        assert_eq!(main(&words(&["--help"])).await, ExitCode::SUCCESS);
        assert_eq!(
            main(&words(&["frob"])).await,
            ExitCode::from(remote::CANNOT)
        );
        // Nobody runs a window in the folder the tests run in.
        let none = main(&words(&["select", "http/a.http#me"])).await;
        assert_eq!(none, ExitCode::from(remote::CANNOT));
    }

    #[test]
    fn the_window_here_is_named_for_this_directory() {
        let place = here().unwrap();
        let project = std::env::current_dir().unwrap().canonicalize().unwrap();
        #[cfg(not(windows))]
        let expected = remote_socket::place(&dirs::data_dir().unwrap(), &project);
        #[cfg(windows)]
        let expected =
            remote_socket::pipe_name(&crate::windows::security::current_user().unwrap(), &project);
        assert_eq!(place, expected);
    }

    #[cfg(any(unix, windows))]
    mod connected {
        use super::*;
        use crate::app::UiMessage;
        use crate::models::ApiResponse;
        use crate::remote::Event;
        use crate::remote_serve::Window;
        use crate::shell::Execution;
        use tokio::sync::mpsc;

        struct TempDir(PathBuf);

        impl Drop for TempDir {
            fn drop(&mut self) {
                std::fs::remove_dir_all(&self.0).ok();
            }
        }

        fn temp_dir() -> TempDir {
            let id = &uuid::Uuid::new_v4().to_string()[..8];
            let dir = std::env::temp_dir().join(format!("rq-{id}"));
            std::fs::create_dir_all(dir.join("http")).unwrap();
            TempDir(dir.canonicalize().unwrap())
        }

        #[tokio::test]
        async fn an_ask_reaches_the_window_and_its_answer_comes_back() {
            crate::test_support::within(async {
                let dir = temp_dir();
                let place = crate::test_support::agent_place(&dir.0.join("remote"));
                let file = dir.0.join("http/api.http");
                std::fs::write(&file, "### me\nGET http://h/me\n").unwrap();
                assert_eq!(
                    answer_from(
                        &place,
                        &Ask::Show {
                            file: file.clone(),
                            name: "me".into(),
                            pane: Pane::Request
                        }
                    )
                    .await
                    .error
                    .as_deref(),
                    Some(
                        "no reqtuitui window is open in this directory; start one with `reqtuitui` here"
                    )
                );

                let mut listener = remote_socket::listen(&place).await.unwrap().unwrap();
                let (ui, mut told) = mpsc::channel(100);
                let window = Window {
                    ui,
                    root: dir.0.join("http"),
                    execute: |req: crate::models::ApiRequest, _env, _jar| -> Execution {
                        Box::pin(async move {
                            Ok(ApiResponse {
                                status_code: 204,
                                headers: vec![],
                                body: String::new(),
                                duration_ms: 1,
                                url: req.url,
                                raw: None,
                            })
                        })
                    },
                };
                tokio::spawn(async move {
                    let stream = listener.accept().await.unwrap();
                    window.serve(stream).await;
                });
                // The window shows what it is asked to.
                tokio::spawn(async move {
                    while let Some(UiMessage::Agent(event)) = told.recv().await {
                        if let Event::Show(_, _, reply) = event {
                            reply.answer(Ok(()));
                        }
                    }
                });
                let send = Ask::Send(Options {
                    file,
                    name: Some("me".into()),
                    json: true,
                    ..Options::default()
                });
                let answer = answer_from(&place, &send).await;
                assert_eq!(answer.exit, 0, "{answer:?}");
                assert!(
                    answer.output.contains("\"status\":204"),
                    "{}",
                    answer.output
                );
            })
            .await
        }

        #[tokio::test]
        async fn a_window_that_hangs_up_or_answers_nonsense_is_said() {
            crate::test_support::within(async {
                let dir = temp_dir();
                let place = crate::test_support::agent_place(&dir.0);
                let mut listener = remote_socket::listen(&place).await.unwrap().unwrap();
                let ask = Ask::Show {
                    file: "a".into(),
                    name: "b".into(),
                    pane: Pane::Request,
                };
                let (answer, _) = tokio::join!(ask_window(&place, &ask), async {
                    let mut stream = listener.accept().await.unwrap();
                    remote_socket::read_line(&mut stream).await.unwrap();
                });
                assert_eq!(answer, Err("the window closed before it answered".into()));
                let (answer, _) = tokio::join!(ask_window(&place, &ask), async {
                    let mut stream = listener.accept().await.unwrap();
                    remote_socket::read_line(&mut stream).await.unwrap();
                    remote_socket::write_line(&mut stream, "nonsense")
                        .await
                        .unwrap();
                });
                let error = answer.unwrap_err();
                assert!(error.starts_with("read the window's answer"), "{error}");
            })
            .await
        }
    }
}
