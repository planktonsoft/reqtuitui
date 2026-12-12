//! Where a window listens for agents and how they reach it, so only the same user on the
//! same machine connects and nothing listens on the network.
//!
//! On Unix it is a socket in the user's data directory, in a folder only its owner can
//! open. On Windows it is a named pipe only its user can open; as every user's pipes share
//! one namespace, its name holds the user's SID, and an agent checks that the pipe's
//! server runs as its own user before it asks anything.

use std::io;
use std::path::{Path, PathBuf};

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

use crate::remote;

/// Whether this platform can drive a window from outside.
pub const SUPPORTED: bool = cfg!(any(unix, windows));

/// Where the window for the project at `project` (a canonical path) listens, under `data`,
/// the user's data directory.
#[cfg_attr(windows, allow(dead_code))]
pub fn place(data: &Path, project: &Path) -> PathBuf {
    let name = remote::listen_name(project);
    data.join("reqtuitui")
        .join("remote")
        .join(format!("{name}.sock"))
}

/// The named pipe the window for the project at `project` (a canonical path) listens on
/// for the user whose SID is `sid`: named for both, as every user's pipes share one
/// namespace.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn pipe_name(sid: &str, project: &Path) -> PathBuf {
    let name = remote::listen_name(project);
    PathBuf::from(format!(r"\\.\pipe\reqtuitui-{sid}-{name}"))
}

/// The security descriptor, in Windows' SDDL, that lets only the user `sid` open a pipe:
/// one entry giving that user all access, protected from entries inherited from elsewhere.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn owner_only(sid: &str) -> String {
    format!("D:P(A;;GA;;;{sid})")
}

/// Reads one line from `stream`: an ask or an answer. `None` when the other side closed
/// the connection before sending one.
pub async fn read_line(stream: impl AsyncRead + Unpin) -> io::Result<Option<String>> {
    let mut line = String::new();
    let read = BufReader::new(stream).read_line(&mut line).await?;
    Ok((read > 0).then_some(line))
}

/// Writes `line` and its line end to `stream`.
pub async fn write_line(stream: &mut (impl AsyncWrite + Unpin), line: &str) -> io::Result<()> {
    stream.write_all(format!("{line}\n").as_bytes()).await?;
    stream.flush().await
}

#[cfg(unix)]
pub use unix::{Listener, connect, listen};

#[cfg(unix)]
mod unix {
    use std::fs;
    use std::io;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    use tokio::net::{UnixListener, UnixStream};

    /// A connection to the window listening at `place`; `None` when none does: no socket
    /// there, or one left behind by a window that has closed.
    pub async fn connect(place: &Path) -> io::Result<Option<UnixStream>> {
        match UnixStream::connect(place).await {
            Ok(stream) => Ok(Some(stream)),
            Err(e) if is_nobody_there(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Whether `e` says no window listens at the socket's place.
    fn is_nobody_there(e: &io::Error) -> bool {
        matches!(
            e.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
        )
    }

    /// The window's socket, removed again when dropped.
    pub struct Listener {
        listener: UnixListener,
        place: PathBuf,
    }

    /// Listens at `place`, in a folder made readable by its owner only; `None` when another
    /// window already listens there. A socket left behind by a window that closed is
    /// replaced.
    pub async fn listen(place: &Path) -> io::Result<Option<Listener>> {
        owners_folder(place.parent().expect("a socket's place is in a folder"))?;
        if connect(place).await?.is_some() {
            return Ok(None);
        }
        remove_if_there(place)?;
        let listener = UnixListener::bind(place)?;
        fs::set_permissions(place, fs::Permissions::from_mode(0o600))?;
        Ok(Some(Listener {
            listener,
            place: place.to_path_buf(),
        }))
    }

    /// Gives `folder` owner-only access, making it first if it is missing.
    fn owners_folder(folder: &Path) -> io::Result<()> {
        fs::create_dir_all(folder)?;
        fs::set_permissions(folder, fs::Permissions::from_mode(0o700))
    }

    /// Removes the file at `place`, if there is one.
    fn remove_if_there(place: &Path) -> io::Result<()> {
        match fs::remove_file(place) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            done => done,
        }
    }

    impl Listener {
        /// The next agent to connect.
        pub async fn accept(&mut self) -> io::Result<UnixStream> {
            self.listener.accept().await.map(|(stream, _)| stream)
        }
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            // The window is closing; a socket left behind is replaced by the next window.
            fs::remove_file(&self.place).ok();
        }
    }
}

#[cfg(windows)]
pub use crate::windows::pipe::{Listener, connect, listen};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_listens_in_the_remote_folder_of_the_data_directory() {
        let at = place(Path::new("/d"), Path::new("/home/me/api"));
        let name = remote::listen_name(Path::new("/home/me/api"));
        assert_eq!(
            at,
            PathBuf::from(format!("/d/reqtuitui/remote/{name}.sock"))
        );
    }

    #[test]
    fn a_pipe_is_named_for_its_user_and_project() {
        let sid = "S-1-5-21-1004336348-1177238915-682003330-512";
        let name = remote::listen_name(Path::new(r"C:\work\api"));
        assert_eq!(
            pipe_name(sid, Path::new(r"C:\work\api")),
            PathBuf::from(format!(r"\\.\pipe\reqtuitui-{sid}-{name}"))
        );
    }

    #[test]
    fn only_the_owner_may_open_the_pipe() {
        assert_eq!(owner_only("S-1-5-21-7"), "D:P(A;;GA;;;S-1-5-21-7)");
    }

    proptest::proptest! {
        /// Two users, or two projects, never share a pipe, and every name is one Windows
        /// takes: in the pipe namespace and under its 256-character limit.
        #[test]
        fn pipe_names_part_users_and_projects(
            a in "S-1-5-21(-[0-9]{1,10}){4}",
            b in "S-1-5-21(-[0-9]{1,10}){4}",
            p in "[a-z]{1,40}",
            q in "[a-z]{1,40}",
        ) {
            let named = |sid: &str, project: &str| pipe_name(sid, &Path::new("/w").join(project));
            proptest::prop_assert_eq!(named(&a, &p) == named(&b, &q), a == b && p == q);
            let name = named(&a, &p).to_string_lossy().into_owned();
            proptest::prop_assert!(name.starts_with(r"\\.\pipe\reqtuitui-"));
            proptest::prop_assert!(name.len() < 256);
        }
    }

    #[tokio::test]
    async fn a_line_goes_across_and_a_closed_connection_reads_none() {
        crate::test_support::within(async {
            let (mut a, b) = tokio::io::duplex(64);
            write_line(&mut a, "{\"x\":1}").await.unwrap();
            drop(a);
            assert_eq!(read_line(b).await.unwrap().as_deref(), Some("{\"x\":1}\n"));
            let (a, b) = tokio::io::duplex(64);
            drop(a);
            assert_eq!(read_line(b).await.unwrap(), None);
        })
        .await
    }

    #[cfg(unix)]
    mod unix {
        use super::super::*;
        use std::os::unix::fs::PermissionsExt;

        struct TempDir(PathBuf);

        impl TempDir {
            fn new() -> Self {
                // Short, as a socket's path has a length limit.
                let id = &uuid::Uuid::new_v4().to_string()[..8];
                Self(std::env::temp_dir().join(format!("rq-{id}")))
            }
        }

        impl Drop for TempDir {
            fn drop(&mut self) {
                std::fs::remove_dir_all(&self.0).ok();
            }
        }

        fn mode(path: &Path) -> u32 {
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777
        }

        #[tokio::test]
        async fn only_the_owner_reaches_the_socket_and_it_goes_with_the_window() {
            crate::test_support::within(async {
                let dir = TempDir::new();
                let at = dir.0.join("remote").join("p.sock");
                assert!(connect(&at).await.unwrap().is_none());
                let mut listener = listen(&at).await.unwrap().expect("nobody listens yet");
                assert_eq!(mode(&dir.0.join("remote")), 0o700);
                assert_eq!(mode(&at), 0o600);

                let (client, server) = tokio::join!(connect(&at), listener.accept());
                let (mut client, server) = (client.unwrap().unwrap(), server.unwrap());
                write_line(&mut client, "ask").await.unwrap();
                assert_eq!(read_line(server).await.unwrap().as_deref(), Some("ask\n"));

                assert!(listen(&at).await.unwrap().is_none(), "one window per place");
                drop(listener);
                assert!(!at.exists());
                assert!(connect(&at).await.unwrap().is_none());
            })
            .await
        }

        #[tokio::test]
        async fn a_socket_left_behind_is_replaced() {
            crate::test_support::within(async {
                let dir = TempDir::new();
                let at = dir.0.join("p.sock");
                std::fs::create_dir_all(&dir.0).unwrap();
                let left = std::os::unix::net::UnixListener::bind(&at).unwrap();
                drop(left);
                assert!(at.exists());
                assert!(
                    connect(&at).await.unwrap().is_none(),
                    "nobody answers there"
                );
                let mut listener = listen(&at)
                    .await
                    .unwrap()
                    .expect("the old socket is replaced");
                let (client, server) = tokio::join!(connect(&at), listener.accept());
                assert!(client.unwrap().is_some() && server.is_ok());
            })
            .await
        }

        #[tokio::test]
        async fn what_cannot_be_reached_says_why() {
            let dir = TempDir::new();
            std::fs::create_dir_all(&dir.0).unwrap();
            let file = dir.0.join("f");
            std::fs::write(&file, "").unwrap();
            let at = file.join("p.sock");
            assert!(listen(&at).await.is_err(), "its folder is a file");
            let taken = dir.0.join("taken.sock");
            std::fs::create_dir_all(taken.join("inside")).unwrap();
            let err = listen(&taken)
                .await
                .err()
                .expect("a folder is in its place");
            assert_eq!(
                err.kind(),
                io::ErrorKind::IsADirectory,
                "not removed: {err}"
            );
            assert!(taken.join("inside").exists());
            assert!(connect(&at).await.is_err());
        }
    }
}
