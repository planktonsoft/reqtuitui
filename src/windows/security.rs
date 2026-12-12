//! The Win32 calls that keep a window's named pipe to its own user: who the current user
//! is, who serves a pipe, and a pipe only one user can open. This is the crate's only
//! `unsafe` code; what it offers the rest of the crate is safe.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::io;
use std::os::windows::io::RawHandle;
use std::path::Path;
use std::ptr;

use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    TokenUser,
};
use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::core::BOOL;

/// The SID, as a string (`S-1-5-21-…`), of the user this process runs as.
pub fn current_user() -> io::Result<String> {
    // SAFETY: GetCurrentProcess takes nothing and returns a pseudo-handle that is always
    // valid for this process and needs no closing.
    user_of(unsafe { GetCurrentProcess() })
}

/// The SID string of the user whose process serves the pipe this client `pipe` handle
/// is connected to.
pub fn pipe_server_user(pipe: RawHandle) -> io::Result<String> {
    server_process_id(pipe)
        .and_then(open_process)
        .and_then(|process| user_of(process.0))
}

/// The id of the process serving the pipe this client `pipe` handle is connected to.
fn server_process_id(pipe: RawHandle) -> io::Result<u32> {
    let mut id = 0u32;
    // SAFETY: `pipe` is the open handle of a connected pipe client, and `id` is a valid
    // place for the process id.
    succeeded(unsafe { GetNamedPipeServerProcessId(pipe as HANDLE, &mut id) }).map(|()| id)
}

/// The process `id`, opened only to ask who it runs as.
fn open_process(id: u32) -> io::Result<Handle> {
    // SAFETY: OpenProcess only reads its arguments; a null result is checked below.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id) };
    if process.is_null() {
        Err(io::Error::last_os_error())
    } else {
        Ok(Handle(process))
    }
}

/// An instance of the pipe at `name`, made with `options`, that only the security
/// descriptor `sddl` (in Windows' SDDL text) lets anyone open.
pub fn create_pipe(
    options: &ServerOptions,
    name: &Path,
    sddl: &str,
) -> io::Result<NamedPipeServer> {
    let text: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
    let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: `text` is NUL-terminated UTF-16 that lives through the call, and
    // `descriptor` is a valid place for the pointer it allocates; the size is not wanted.
    succeeded(unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            ptr::null_mut(),
        )
    })?;
    let descriptor = Local(descriptor);
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    // SAFETY: `attributes` is a valid SECURITY_ATTRIBUTES whose descriptor lives until
    // this call returns; the pipe keeps its own copy of the security it was made with.
    unsafe {
        options.create_with_security_attributes_raw(name, (&raw mut attributes).cast::<c_void>())
    }
}

/// The SID string of the user the process behind `process` runs as.
fn user_of(process: HANDLE) -> io::Result<String> {
    process_token(process)
        .and_then(|token| token_user(&token))
        // SAFETY: a TokenUser buffer starts with a TOKEN_USER, whose SID points into the
        // same buffer, which lives until this closure returns.
        .and_then(|buffer| sid_text(unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid }))
}

/// The access token of `process`, open to ask who it is.
fn process_token(process: HANDLE) -> io::Result<Handle> {
    let mut token: HANDLE = ptr::null_mut();
    // SAFETY: `process` is a valid process handle, and `token` a valid place for the
    // token's handle, which the returned Handle closes.
    succeeded(unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }).map(|()| Handle(token))
}

/// The TokenUser information of `token`, in u64s so the TOKEN_USER at its start is
/// aligned.
fn token_user(token: &Handle) -> io::Result<Vec<u64>> {
    let mut size = 0u32;
    // SAFETY: with no buffer, GetTokenInformation only writes the size it needs to
    // `size`; it fails on purpose, so its result is not checked.
    unsafe { GetTokenInformation(token.0, TokenUser, ptr::null_mut(), 0, &mut size) };
    let mut buffer = vec![0u64; (size as usize).div_ceil(size_of::<u64>())];
    // SAFETY: `buffer` holds at least `size` bytes, as the call above asked for.
    succeeded(unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size,
            &mut size,
        )
    })
    .map(|()| buffer)
}

/// `sid` as a string (`S-1-5-…`).
fn sid_text(sid: PSID) -> io::Result<String> {
    let mut text: *mut u16 = ptr::null_mut();
    // SAFETY: `sid` is a valid SID, and `text` a valid place for the string it
    // allocates, which `Local` frees.
    succeeded(unsafe { ConvertSidToStringSidW(sid, &mut text) }).map(|()| {
        let text = Local(text.cast());
        // SAFETY: ConvertSidToStringSidW wrote a NUL-terminated UTF-16 string there.
        unsafe { wide_text(text.0.cast()) }
    })
}

/// The NUL-terminated UTF-16 string at `start`, as a `String`.
///
/// # Safety
/// `start` points at readable UTF-16 code units ending in a NUL.
unsafe fn wide_text(start: *const u16) -> String {
    // SAFETY: the caller promises a NUL ends the units, so each read up to it is in bounds.
    let units = unsafe {
        let length = (0..).take_while(|&at| *start.add(at) != 0).count();
        std::slice::from_raw_parts(start, length)
    };
    String::from_utf16_lossy(units)
}

/// `Ok` when a Win32 call that returns a `BOOL` succeeded, else the error it left.
fn succeeded(result: BOOL) -> io::Result<()> {
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// A handle that is closed when dropped.
struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by this module and nothing else closes it.
        unsafe { CloseHandle(self.0) };
    }
}

/// Memory Windows allocated for a result, freed when dropped.
struct Local(*mut c_void);

impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: the memory came from a call that says to free it with LocalFree, and
        // nothing else frees it.
        unsafe { LocalFree(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_current_user_is_a_user_sid() {
        let me = current_user().unwrap();
        assert!(me.starts_with("S-1-5-"), "{me}");
        assert_eq!(current_user().unwrap(), me, "the same each time");
    }
}
