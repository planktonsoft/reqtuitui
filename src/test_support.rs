//! Helpers shared by the tests.

use std::fmt::Display;
use std::thread;
use std::time::{Duration, Instant};

/// `open()`, run again while it fails only because sled's database is still locked, for up to
/// 5 s; any other result returns at once.
///
/// sled releases a database's file lock when its write threads are done with it, a moment
/// after the last handle is dropped, so a test that reopens a database straight away can
/// find it still locked (seen in CI). The app opens each database once per process, so only
/// tests meet this.
pub fn unlocked<T, E: Display>(open: impl Fn() -> Result<T, E>) -> Result<T, E> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match open() {
            Err(e)
                if e.to_string().contains("could not acquire lock")
                    && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(10));
            }
            other => return other,
        }
    }
}

/// What `work` comes to, failing the test if it takes over 10 s: a test of a socket that
/// waits on an answer that never comes then fails instead of hanging.
pub async fn within<F: std::future::Future>(work: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(10), work)
        .await
        .expect("finished within 10 s")
}

/// A place for a test's window to listen, of its own: a socket in `folder` on Unix, a pipe
/// with a fresh name on Windows, where pipes live in one namespace and not in a folder.
pub fn agent_place(folder: &std::path::Path) -> std::path::PathBuf {
    #[cfg(windows)]
    return {
        let _ = folder;
        format!(r"\\.\pipe\reqtuitui-test-{}", uuid::Uuid::new_v4()).into()
    };
    #[cfg(not(windows))]
    return folder.join("p.sock");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn only_a_lock_error_is_tried_again() {
        let tries = Cell::new(0);
        let locked_twice = || {
            tries.set(tries.get() + 1);
            match tries.get() {
                1 | 2 => Err("open: could not acquire lock on \"db\"".to_string()),
                n => Ok(n),
            }
        };
        assert_eq!(unlocked(locked_twice), Ok(3));

        tries.set(0);
        let broken = || {
            tries.set(tries.get() + 1);
            Err::<(), _>("open: corrupt".to_string())
        };
        assert_eq!(unlocked(broken), Err("open: corrupt".to_string()));
        assert_eq!(tries.get(), 1);
    }
}
