//! The shell of `reqtuitui keys`: runs a [`Check`] in the terminal it is started in, with
//! the same input modes the app uses, and prints what it found.

use std::error::Error;
use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::process::ExitCode;

use crossterm::event::{self, Event};
use ratatui::backend::Backend;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::{Frame, Terminal};

use crate::config;
use crate::key_check::{self, Check};
use crate::shell::{self, InputModes};

pub const USAGE: &str = "\
usage: reqtuitui keys

Checks which of reqtuitui's keys this terminal can send, and whether it reports the
mouse. Press every key on the screen, click and turn the wheel both ways; each one that
arrives is ticked. The check ends once all have arrived, or on Ctrl+C twice in a row. It
then prints what never arrived and a row for the docs' table of terminals. Exits 1 if
something never arrived.";

/// Why the check will not start with stdout redirected.
const NOT_A_TERMINAL: &str =
    "stdout is not a terminal; run it in the terminal to check, without redirecting its output";

/// Exit status when the check could not run.
const NOT_RUN: u8 = 2;

/// The width of one key's cell on the screen: a tick and the longest labels.
const CELL: usize = 20;

/// Runs `reqtuitui keys` with `args`, the words after `keys`.
pub fn main(args: &[String]) -> ExitCode {
    answer(args, check)
}

/// The exit status for `args`, running `check` only when there are none: 0 when every key
/// arrived, 1 when one never did, 2 when the check could not run or the words are wrong.
fn answer(args: &[String], check: impl FnOnce() -> Checked) -> ExitCode {
    match args {
        [] => match check() {
            Ok((check, report)) => {
                print!("{report}");
                ExitCode::from(u8::from(!check.complete()))
            }
            Err(e) => {
                eprintln!("reqtuitui keys: {e}");
                ExitCode::from(NOT_RUN)
            }
        },
        [flag] if flag == "-h" || flag == "--help" => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("reqtuitui keys: takes no arguments\n\n{USAGE}");
            ExitCode::from(NOT_RUN)
        }
    }
}

/// A finished check and its report, or why it could not run.
type Checked = Result<(Check, String), Box<dyn Error>>;

/// The finished check and its report, from keys pressed in this terminal.
fn check() -> Checked {
    let var = |name: &str| std::env::var(name).ok();
    let on_terminal = io::stdout().is_terminal();
    let (mut check, name) = prepare(on_terminal, dirs::config_dir(), &var)?;
    let mut terminal = ratatui::init();
    // As the app does: a terminal that never answers the probe has no kitty protocol.
    let kitty_keys = crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false);
    let modes = InputModes {
        kitty_keys,
        mouse: true,
    };
    let result = with_input_modes(&mut io::stdout(), modes, || {
        press_keys(&mut terminal, &mut check, &name, event::read)
    });
    ratatui::restore();
    result.map(|()| {
        let report = finish(&check, &name, kitty_keys);
        (check, report)
    })
}

/// An empty check of the keymap in use, from the config folder under `config_dir`, and the
/// terminal's name; the user's own keys are in it, so their rebinds are checked too.
/// Refused unless stdout is `on_terminal`: the check draws there, so a redirected stdout
/// would get the screen and the keys would come from nowhere to see it.
fn prepare(
    on_terminal: bool,
    config_dir: Option<PathBuf>,
    var: &dyn Fn(&str) -> Option<String>,
) -> Result<(Check, String), Box<dyn Error>> {
    if !on_terminal {
        return Err(NOT_A_TERMINAL.into());
    }
    let dir = config_dir.map(|dir| dir.join(config::FOLDER));
    let settings = config::load(dir.as_deref(), var)?;
    Ok((
        Check::new(settings.keymap.keys()),
        key_check::terminal_name(var),
    ))
}

/// Runs `body` with the app's input modes on in `out`, turning them off again even when it
/// fails; `body`'s error is the one reported.
fn with_input_modes(
    out: &mut impl io::Write,
    modes: InputModes,
    body: impl FnOnce() -> Result<(), Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    shell::enable_input_modes(out, modes)?;
    let ran = body();
    ran.and(shell::disable_input_modes(out, modes).map_err(Into::into))
}

/// The check's report, with whether the kitty keyboard protocol was on.
fn finish(check: &Check, name: &str, kitty_keys: bool) -> String {
    let kitty = if kitty_keys { "on" } else { "off" };
    format!("{}Kitty keyboard protocol: {kitty}\n", check.report(name))
}

/// Shows the check and records each key from `next_event` until it is over.
fn press_keys<B: Backend>(
    terminal: &mut Terminal<B>,
    check: &mut Check,
    name: &str,
    mut next_event: impl FnMut() -> io::Result<Event>,
) -> Result<(), Box<dyn Error>> {
    loop {
        terminal.draw(|f| render(f, check, name))?;
        if arrived(check, next_event()?) {
            return Ok(());
        }
    }
}

/// Records `event` in `check`, if it is a key or a gesture the app acts on; returns whether
/// the check is over.
fn arrived(check: &mut Check, event: Event) -> bool {
    match event {
        Event::Key(key) => check.record(key),
        Event::Mouse(mouse) => shell::gesture(mouse).is_some_and(|g| check.record_gesture(g)),
        _ => false,
    }
}

/// The check on screen: how far it got, the last key, the mouse, and every key, each ticked
/// once arrived.
fn render(f: &mut Frame, check: &Check, name: &str) {
    let area = f.area();
    let block = Block::default()
        .title(" reqtuitui keys: press each key, click and scroll; Ctrl+C twice stops ")
        .borders(Borders::ALL);
    let inner = block.inner(area);
    f.render_widget(block, area);
    let mut lines = vec![status(check, name), mouse_line(check), Line::default()];
    lines.extend(grid(check, inner));
    f.render_widget(Paragraph::new(lines), inner);
}

/// How many keys have arrived, and the last one.
fn status(check: &Check, name: &str) -> Line<'static> {
    let total = check.keys().count();
    let arrived = total - check.missing().len();
    let last = check.last().map_or("none yet".into(), |key| key.label());
    Line::from(format!(
        "{name}: {arrived} of {total} keys arrived. Last key: {last}"
    ))
}

/// The mouse gestures, each ticked once it has arrived.
fn mouse_line(check: &Check) -> Line<'static> {
    let marks: Vec<String> = check
        .gestures()
        .map(|(name, seen)| format!("{} {name}", if seen { "✓" } else { "·" }))
        .collect();
    Line::from(format!("Mouse: {}", marks.join("   ")))
}

/// The keys in columns as wide as fit, each ticked once it has arrived.
fn grid(check: &Check, area: Rect) -> Vec<Line<'static>> {
    let columns = (usize::from(area.width) / CELL).max(1);
    let cells: Vec<Span<'static>> = check
        .keys()
        .map(|(key, _, seen)| {
            let (mark, style) = match seen {
                true => ("✓", Style::default().add_modifier(Modifier::BOLD)),
                false => ("·", Style::default().add_modifier(Modifier::DIM)),
            };
            Span::styled(format!("{mark} {:<w$}", key.label(), w = CELL - 2), style)
        })
        .collect();
    cells
        .chunks(columns)
        .map(|row| Line::from(row.to_vec()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::{Key, Keymap};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn screen(check: &Check, width: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, 30)).unwrap();
        terminal.draw(|f| render(f, check, "tmux")).unwrap();
        let buffer = terminal.backend().buffer();
        (0..30)
            .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
            .collect()
    }

    #[test]
    fn the_screen_ticks_the_keys_that_arrived_in_columns() {
        let mut check = Check::new(Keymap::default().keys());
        check.record(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL));
        check.record(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        check.record_gesture(crate::mouse::Gesture::ScrollUp);
        let rows = screen(&check, 82);
        assert!(rows[0].contains(" reqtuitui keys: press each key, click and scroll; Ctrl+C"));
        assert!(
            rows[2].starts_with("│Mouse: · click   ✓ wheel up   · wheel down "),
            "{rows:#?}"
        );
        let total = Keymap::default().keys().len();
        assert!(
            rows[1].contains(&format!(
                "tmux: 2 of {total} keys arrived. Last key: Ctrl+S"
            )),
            "{rows:#?}"
        );
        // 80 columns inside the border hold four 20-column cells.
        assert!(
            rows[4].starts_with("│✓ Ctrl+C  ") || rows[4].starts_with("│· Ctrl+C  "),
            "{rows:#?}"
        );
        let ticked: Vec<&String> = rows.iter().filter(|r| r.contains("✓ Ctrl+S ")).collect();
        assert_eq!(ticked.len(), 1, "{rows:#?}");
        assert_eq!(rows[4].matches(['✓', '·']).count(), 4, "{rows:#?}");
        assert_eq!(
            screen(&check, 10)[4].matches(['✓', '·']).count(),
            1,
            "one column at least"
        );
    }

    #[test]
    fn arguments_other_than_help_are_refused() {
        assert_eq!(main(&["--help".into()]), ExitCode::SUCCESS);
        assert_eq!(main(&["-h".into()]), ExitCode::SUCCESS);
        assert_eq!(main(&["extra".into()]), ExitCode::from(NOT_RUN));
        assert_eq!(
            main(&["--help".into(), "extra".into()]),
            ExitCode::from(NOT_RUN)
        );
    }

    fn ctrl_c() -> Event {
        Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL))
    }

    #[test]
    fn the_exit_status_says_whether_every_key_arrived() {
        let done = || {
            let mut check = Check::new(Vec::new());
            for (gesture, _) in crate::key_check::GESTURES {
                check.record_gesture(*gesture);
            }
            Ok((check, String::new()))
        };
        assert_eq!(answer(&[], done), ExitCode::SUCCESS);
        let no_mouse = || Ok((Check::new(Vec::new()), String::new()));
        assert_eq!(
            answer(&[], no_mouse),
            ExitCode::from(1),
            "the mouse never came"
        );
        let missing = || Ok((Check::new(Keymap::default().keys()), String::new()));
        assert_eq!(answer(&[], missing), ExitCode::from(1));
        let failed = || Err("no terminal".into());
        assert_eq!(answer(&[], failed), ExitCode::from(NOT_RUN));
        let never = || -> Checked { panic!("the check runs only without arguments") };
        assert_eq!(answer(&["-h".into()], never), ExitCode::SUCCESS);
    }

    #[test]
    fn keys_are_recorded_until_ctrl_c_comes_twice() {
        let mut terminal = Terminal::new(TestBackend::new(82, 30)).unwrap();
        let mut check = Check::new(Keymap::default().keys());
        let mut events = vec![
            Event::Resize(80, 24),
            Event::Key(KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE)),
            ctrl_c(),
            ctrl_c(),
        ]
        .into_iter();
        press_keys(&mut terminal, &mut check, "tmux", || {
            Ok(events.next().expect("stopped after the second Ctrl+C"))
        })
        .unwrap();
        assert_eq!(events.next(), None);
        assert_eq!(check.last().map(Key::label), Some("Ctrl+C".to_string()));
        let total = Keymap::default().keys().len();
        assert_eq!(check.missing().len(), total - 2);
    }

    fn mouse(kind: crossterm::event::MouseEventKind) -> Event {
        Event::Mouse(crossterm::event::MouseEvent {
            kind,
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        })
    }

    #[test]
    fn the_check_ends_once_the_last_key_or_gesture_arrives() {
        use crossterm::event::{MouseButton, MouseEventKind};
        let mut terminal = Terminal::new(TestBackend::new(82, 30)).unwrap();
        let mut check = Check::new(vec![(
            Key::of(KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE)),
            "Send",
        )]);
        let mut events = vec![
            Event::Key(KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE)),
            mouse(MouseEventKind::Moved),
            mouse(MouseEventKind::Down(MouseButton::Left)),
            mouse(MouseEventKind::ScrollUp),
            mouse(MouseEventKind::ScrollDown),
        ]
        .into_iter();
        press_keys(&mut terminal, &mut check, "tmux", || {
            Ok(events.next().expect("stopped once all arrived"))
        })
        .unwrap();
        assert_eq!(events.next(), None);
        assert!(check.complete());
    }

    #[test]
    fn a_failed_read_ends_the_check_with_its_error() {
        let mut terminal = Terminal::new(TestBackend::new(82, 30)).unwrap();
        let mut check = Check::new(Keymap::default().keys());
        let error = press_keys(&mut terminal, &mut check, "tmux", || {
            Err(io::Error::other("tty gone"))
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "tty gone");
    }

    const MODES: InputModes = InputModes {
        kitty_keys: false,
        mouse: false,
    };

    #[test]
    fn input_modes_are_turned_off_after_the_check_even_when_it_fails() {
        let mut on_and_off = Vec::new();
        with_input_modes(&mut on_and_off, MODES, || Ok(())).unwrap();
        let mut only_on = Vec::new();
        shell::enable_input_modes(&mut only_on, MODES).unwrap();
        assert!(on_and_off.len() > only_on.len());
        assert!(on_and_off.starts_with(&only_on));

        let mut out = Vec::new();
        let error = with_input_modes(&mut out, MODES, || Err("tty gone".into())).unwrap_err();
        assert_eq!(error.to_string(), "tty gone");
        assert_eq!(out, on_and_off);
    }

    /// A writer that refuses every write, as a closed terminal does.
    struct Closed;

    impl io::Write for Closed {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("closed"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("closed"))
        }
    }

    #[test]
    fn a_terminal_that_refuses_the_input_modes_is_never_checked() {
        let body = || -> Result<(), Box<dyn Error>> { panic!("ran without input modes") };
        assert!(with_input_modes(&mut Closed, MODES, body).is_err());
    }

    /// A folder under the system temp dir, deleted when dropped.
    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn config_dir(config: Option<&str>) -> TempDir {
        let dir = std::env::temp_dir().join(format!("reqtuitui-keys-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join(config::FOLDER)).unwrap();
        if let Some(text) = config {
            std::fs::write(dir.join(config::FOLDER).join(config::FILE), text).unwrap();
        }
        TempDir(dir)
    }

    #[test]
    fn the_check_covers_the_keymap_in_use_and_names_the_terminal() {
        let var = |name: &str| (name == "TMUX").then(|| "/tmp/tmux-0/default".to_string());
        let dir = config_dir(Some(
            "[keys.sidebar]\nselect_next = [\"down\", \"alt+j\"]\n",
        ));
        let (check, name) = prepare(true, Some(dir.0.clone()), &var).unwrap();
        assert_eq!(name, "tmux");
        assert!(check.keys().any(|(key, _, _)| key.label() == "Alt+j"));
        let (default, _) = prepare(true, None, &var).unwrap();
        assert_eq!(default.keys().count(), Keymap::default().keys().len());
    }

    #[test]
    fn a_broken_config_stops_the_check_before_it_starts() {
        let dir = config_dir(Some("this is not toml ="));
        assert!(prepare(true, Some(dir.0.clone()), &|_: &str| None).is_err());
    }

    #[test]
    fn a_redirected_stdout_is_refused_before_anything_is_read() {
        let var = |_: &str| -> Option<String> { panic!("read the environment") };
        let error = prepare(false, None, &var).unwrap_err();
        assert_eq!(error.to_string(), NOT_A_TERMINAL);
    }

    #[test]
    fn the_report_says_whether_the_kitty_protocol_was_on() {
        let check = Check::new(Vec::new());
        assert!(finish(&check, "tmux", true).ends_with("Kitty keyboard protocol: on\n"));
        assert!(finish(&check, "tmux", false).ends_with("Kitty keyboard protocol: off\n"));
        assert!(finish(&check, "tmux", false).starts_with(&check.report("tmux")));
    }
}
