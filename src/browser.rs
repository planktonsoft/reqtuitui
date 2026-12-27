//! Opens a web page in the user's own browser.

use std::process::{Command, Stdio};

/// The program that opens `url` on `os` (as [`std::env::consts::OS`] names it), with its
/// arguments; or why there is none. `env` looks up an environment variable.
///
/// Only a web address is opened: these programs open files and start other apps too, and
/// the address may come from a server.
fn command(
    os: &str,
    url: &str,
    env: impl Fn(&str) -> Option<String>,
) -> Result<(&'static str, Vec<String>), String> {
    let web = ["http://", "https://"];
    if !web.iter().any(|scheme| {
        url.get(..scheme.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    }) {
        return Err(format!("{url:?} isn't a web address"));
    }
    match os {
        "macos" => Ok(("open", vec![url.into()])),
        "windows" => {
            let opener = "url.dll,FileProtocolHandler";
            Ok(("rundll32", vec![opener.into(), url.into()]))
        }
        // Without a desktop, xdg-open may start a browser in this very terminal.
        _ if ["DISPLAY", "WAYLAND_DISPLAY"]
            .iter()
            .all(|name| env(name).is_none_or(|v| v.is_empty())) =>
        {
            Err("there is no desktop here to open one on; copy the address instead".into())
        }
        _ => Ok(("xdg-open", vec![url.into()])),
    }
}

/// Opens `url` in the user's browser, without waiting for it.
pub fn open(url: &str) -> Result<(), String> {
    let (program, args) = command(std::env::consts::OS, url, |name| std::env::var(name).ok())?;
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("start {program}: {e}"))?;
    // Waited for on the side, so it doesn't stay behind as a zombie; how it ends says
    // nothing about the page.
    std::thread::spawn(move || child.wait());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://idp/auth?a=b&c=d";

    #[test]
    fn each_system_opens_a_page_its_own_way() {
        let desktop = |name: &str| (name == "WAYLAND_DISPLAY").then(|| "wayland-0".to_string());
        for (os, program) in [
            ("macos", "open"),
            ("windows", "rundll32"),
            ("linux", "xdg-open"),
        ] {
            let (found, args) = command(os, URL, desktop).unwrap();
            assert_eq!(found, program);
            assert_eq!(args.last().unwrap(), URL);
        }
        let x11 = |name: &str| (name == "DISPLAY").then(|| ":0".to_string());
        assert!(command("freebsd", "HTTP://idp", x11).is_ok());
    }

    #[test]
    fn a_page_is_not_opened_without_a_desktop() {
        for none in [None, Some(String::new())] {
            let why = command("linux", URL, |_| none.clone()).unwrap_err();
            assert!(why.contains("no desktop"), "{why}");
            assert!(command("macos", URL, |_| none.clone()).is_ok());
        }
    }

    #[test]
    fn only_web_addresses_are_opened() {
        for url in ["file:///etc/passwd", "calc.exe", "-h", "", "http:/x", "é"] {
            let why = command("macos", url, |_| None).unwrap_err();
            assert_eq!(why, format!("{url:?} isn't a web address"));
            assert_eq!(open(url), Err(why));
        }
    }
}
