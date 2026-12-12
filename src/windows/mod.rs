//! The code only Windows builds: the named pipe agents reach a window through, and the
//! Win32 calls that keep it to its own user. Linux never compiles it, so the Windows CI
//! job measures its coverage and complexity, and mutation runs on Linux skip it.

pub mod pipe;
pub mod security;
