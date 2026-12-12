//! The window's named pipe on Windows, behind the same calls as the Unix socket in
//! [`crate::remote_socket`]: only this user can open it, no other machine can reach it,
//! and an agent checks that its server runs as the same user before asking anything.

use std::io;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};

use crate::remote_socket;
use crate::windows::security;

/// The error Windows gives while every instance of a pipe is taken.
const PIPE_BUSY: i32 = 231;
/// The error Windows gives when a pipe meant to be the first of its name is not.
const ACCESS_DENIED: i32 = 5;
/// How often, and how long apart, an agent tries a busy pipe: the window makes the
/// next instance as soon as one is taken, so a pipe is busy only for moments.
const BUSY_TRIES: u32 = 50;
const BUSY_WAIT: Duration = Duration::from_millis(20);

/// Where the window open in `project`, a canonical path, listens: a pipe named for the
/// current user.
pub fn place_for(project: &Path) -> Result<PathBuf, String> {
    let sid = my_sid().map_err(|e| format!("name the pipe for {}: {e}", project.display()))?;
    Ok(remote_socket::pipe_name(&sid, project))
}

/// The current user's SID, with what was being looked up when that fails.
fn my_sid() -> io::Result<String> {
    security::current_user()
        .map_err(|e| io::Error::new(e.kind(), format!("find the current user's SID: {e}")))
}

/// A connection to the window listening at `place`; `None` when none does. Fails when
/// the pipe there is served by another user, so nothing is asked of their process.
pub async fn connect(place: &Path) -> io::Result<Option<NamedPipeClient>> {
    let Some(client) = opened(place).await? else {
        return Ok(None);
    };
    served_by_me(&client)?;
    Ok(Some(client))
}

/// The pipe at `place` opened, waiting while it is busy; `None` when there is none.
async fn opened(place: &Path) -> io::Result<Option<NamedPipeClient>> {
    for _ in 0..BUSY_TRIES {
        match ClientOptions::new().open(place) {
            Ok(client) => return Ok(Some(client)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) if e.raw_os_error() == Some(PIPE_BUSY) => tokio::time::sleep(BUSY_WAIT).await,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("the window stayed busy"))
}

/// `Ok` when the pipe `client` is connected to is served by a process of this user.
fn served_by_me(client: &NamedPipeClient) -> io::Result<()> {
    let me = my_sid()?;
    let server = security::pipe_server_user(client.as_raw_handle())
        .map_err(|e| io::Error::new(e.kind(), format!("find who serves the pipe: {e}")))?;
    if server == me {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("the pipe is served by another user ({server})"),
        ))
    }
}

/// The window's pipe: one instance waiting for the next agent at a time.
pub struct Listener {
    waiting: NamedPipeServer,
    place: PathBuf,
    sid: String,
}

/// Listens at `place`, on a pipe only this user can open and no other machine can
/// reach; `None` when another window already listens there.
pub async fn listen(place: &Path) -> io::Result<Option<Listener>> {
    let sid = my_sid()?;
    match instance(place, &sid, true) {
        Ok(waiting) => Ok(Some(Listener {
            waiting,
            place: place.to_path_buf(),
            sid,
        })),
        Err(e) if e.raw_os_error() == Some(ACCESS_DENIED) => Ok(None),
        Err(e) => Err(e),
    }
}

/// A new instance of the pipe at `place` for the user `sid`; `first` when no other
/// instance may already be there, which is how a second window finds the first.
fn instance(place: &Path, sid: &str, first: bool) -> io::Result<NamedPipeServer> {
    let mut options = ServerOptions::new();
    options
        .first_pipe_instance(first)
        .reject_remote_clients(true);
    security::create_pipe(&options, place, &remote_socket::owner_only(sid))
}

impl Listener {
    /// The next agent to connect; the pipe waits for the one after it on a new
    /// instance.
    pub async fn accept(&mut self) -> io::Result<NamedPipeServer> {
        self.waiting.connect().await?;
        let next = instance(&self.place, &self.sid, false)?;
        Ok(std::mem::replace(&mut self.waiting, next))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_socket::{read_line, write_line};

    #[tokio::test]
    async fn one_window_takes_the_pipe_and_serves_agent_after_agent() {
        crate::test_support::within(async {
            let at = crate::test_support::agent_place(Path::new(""));
            assert!(connect(&at).await.unwrap().is_none());
            let mut listener = listen(&at).await.unwrap().expect("nobody listens yet");
            assert!(listen(&at).await.unwrap().is_none(), "one window per pipe");
            for ask in ["first", "second"] {
                let (client, server) = tokio::join!(connect(&at), listener.accept());
                let (mut client, server) = (client.unwrap().unwrap(), server.unwrap());
                write_line(&mut client, ask).await.unwrap();
                assert_eq!(read_line(server).await.unwrap(), Some(format!("{ask}\n")));
            }
            drop(listener);
            assert!(
                connect(&at).await.unwrap().is_none(),
                "gone with the window"
            );
        })
        .await
    }
}
