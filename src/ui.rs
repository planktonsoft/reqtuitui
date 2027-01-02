use ratatui::{
    Frame,
    layout::{Constraint, Direction, Flex, Layout, Position, Rect},
    style::{Modifier, Style},
    text::Line,
    widgets::{Block, Borders, Clear, List, ListItem, ListState, Padding, Paragraph, Wrap},
};

use crate::app::{App, AuthTarget, Focus, NodeType};
use crate::auth;
use crate::compare::{self, Change};
use crate::history;
use crate::models::{ApiRequest, Environment};
use crate::sign_in::Prompt;
use crate::theme::Theme;

pub fn render(f: &mut Frame, app: &mut App) {
    // Split the screen horizontally into Sidebar (25%) and Main Panel (75%)
    let main_chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(25), Constraint::Percentage(75)])
        .split(f.area());

    // Panes not drawn this time, such as the request panes beside a folder, are hit by
    // nothing.
    app.areas = crate::mouse::Areas {
        sidebar: main_chunks[0],
        ..Default::default()
    };
    render_sidebar(f, app, main_chunks[0]);
    render_main_panel(f, app, main_chunks[1]);

    // Popups draw over the panels, in this order, so a later one sits on top.
    for (is_open, draw) in POPUPS {
        if is_open(app) {
            draw(f, app);
        }
    }
}

type Popup = (fn(&App) -> bool, fn(&mut Frame, &mut App));

/// Each popup: whether it is open, and how to draw it.
const POPUPS: &[Popup] = &[
    (|app| app.env_popup_open, |f, app| render_env_popup(f, app)),
    (
        |app| app.rename_popup_open,
        |f, app| render_rename_popup(f, app),
    ),
    (
        |app| app.new_env_popup_open,
        |f, app| render_new_env_popup(f, app),
    ),
    (
        |app| app.env_var_popup_open,
        |f, app| render_env_var_popup(f, app),
    ),
    (
        |app| app.import_popup_open,
        |f, app| render_import_popup(f, app),
    ),
    (
        |app| app.cookie_popup_open,
        |f, app| render_cookie_popup(f, app),
    ),
    (
        |app| app.zoom_editor_open,
        |f, app| render_zoomed_editor(f, app),
    ),
    (
        |app| app.history_list.is_some(),
        |f, app| render_history_popup(f, app),
    ),
    (
        |app| app.comparison.is_some(),
        |f, app| render_comparison_popup(f, app),
    ),
    (
        |app| app.globals_view.is_some(),
        |f, app| render_globals_popup(f, app),
    ),
    (
        |app| app.pending_delete.is_some(),
        |f, app| render_delete_popup(f, app),
    ),
    (
        |app| app.auth_form.is_some(),
        |f, app| render_auth_popup(f, app),
    ),
    (
        |app| app.save_form.is_some(),
        |f, app| render_save_popup(f, app),
    ),
    (
        |app| app.save_form.as_ref().is_some_and(|form| form.replaces()),
        |f, app| render_overwrite_popup(f, app),
    ),
    (
        |app| app.unlock.is_some(),
        |f, app| render_unlock_popup(f, app),
    ),
    (
        |app| app.sign_in.is_some(),
        |f, app| render_sign_in_popup(f, app),
    ),
    // Last, so it sits on top of the popup it was opened from.
    (|app| app.help.is_some(), |f, app| render_help(f, app)),
];

/// The help's text: each context's title, then its keys and what they do, the keys padded
/// to one column per section.
fn help_lines(sections: &[(&str, Vec<(String, &str)>)], heading: Style) -> Vec<Line<'static>> {
    let mut lines = vec![];
    for (title, rows) in sections {
        if !lines.is_empty() {
            lines.push(Line::default());
        }
        lines.push(Line::styled(title.to_string(), heading));
        let width = rows.iter().map(|(keys, _)| keys.chars().count()).max();
        for (keys, help) in rows {
            lines.push(Line::from(format!(
                "  {keys:<w$}  {help}",
                w = width.unwrap_or(0)
            )));
        }
    }
    lines
}

/// The key help over everything else: the keys of the place it was opened from, generated
/// from the keymap, so it can't drift from what the keys do.
fn render_help(f: &mut Frame, app: &App) {
    let Some(help) = &app.help else {
        return;
    };
    let area = centered_rect(70, 80, f.area());
    f.render_widget(Clear, area);
    let heading = app.theme.focused().add_modifier(Modifier::BOLD);
    let text = help_lines(&app.keymap.help(&help.layers), heading);
    let widget = Paragraph::new(text).scroll((help.scroll, 0)).block(
        Block::default()
            .title(" Keys (j/k scroll, Esc close) ")
            .borders(Borders::ALL)
            .border_style(app.theme.focused()),
    );
    f.render_widget(widget, area);
}

// Helper function to create a centered rectangle for out popup
fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let popup_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(popup_layout[1])[1]
}

fn zen_mode_block(title: &'static str, theme: &Theme) -> Block<'static> {
    Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(theme.fg(theme.editor))
}

/// `block` with Vim's mode at its bottom right, on the focused editor while Vim is on.
fn vim_label<'b>(block: Block<'b>, app: &App, editor: Focus) -> Block<'b> {
    if app.vim_emulation_active && app.focus == editor {
        block.title_bottom(Line::from(format!(" {} ", app.vim.label())).right_aligned())
    } else {
        block
    }
}

fn render_zoomed_editor(f: &mut Frame, app: &mut App) {
    // Take up 80% of the screen
    let area = centered_rect(80, 80, f.area());
    f.render_widget(Clear, area);

    match app.focus {
        Focus::ParamsEditor => {
            let block = zen_mode_block(" 📝 Params [ZEN MODE] (F2 to shrink) ", &app.theme);
            app.params_input
                .set_block(vim_label(block, app, Focus::ParamsEditor));
            f.render_widget(&app.params_input, area);
        }
        Focus::HeadersEditor => {
            let block = zen_mode_block(
                " 📝 Headers [ZEN MODE] (F2 to shrink, F3 to Format JSON) ",
                &app.theme,
            );
            app.headers_input
                .set_block(vim_label(block, app, Focus::HeadersEditor));
            f.render_widget(&app.headers_input, area);
        }
        Focus::BodyEditor => {
            let block = zen_mode_block(
                " 📝 Body [ZEN MODE] (F2 to shrink, F3 to Format JSON) ",
                &app.theme,
            );
            app.body_input
                .set_block(vim_label(block, app, Focus::BodyEditor));
            f.render_widget(&app.body_input, area);
        }
        _ => {
            app.zoom_editor_open = false;
        }
    }
}

fn render_cookie_popup(f: &mut Frame, app: &mut App) {
    let area = centered_rect(70, 50, f.area());
    f.render_widget(Clear, area);

    app.cookie_input.set_block(
        Block::default()
            .title(" 🍪 Cookie Jar (host name=value; Path=/; Domain=..., Ctrl+S to save) ")
            .borders(Borders::ALL)
            .border_style(app.theme.fg(app.theme.cookies)),
    );
    f.render_widget(&app.cookie_input, area);
}

fn render_import_popup(f: &mut Frame, app: &mut App) {
    // A large 70% width/height box to paste giant curl commands
    let area = centered_rect(70, 70, f.area());
    f.render_widget(Clear, area);

    app.import_input.set_block(
        Block::default()
            .title(" Import from cURL (Paste your command, press Ctrl+S to import) ")
            .borders(Borders::ALL)
            .border_style(app.theme.fg(app.theme.editor)),
    );

    f.render_widget(&app.import_input, area);
}

fn render_env_popup(f: &mut Frame, app: &App) {
    let area = centered_rect(40, 40, f.area());

    // Clear the background behind the popup
    f.render_widget(Clear, area);

    // Build the list of environments
    let mut items: Vec<ListItem> = vec![ListItem::new("No Environment")];

    for env in &app.environments {
        items.push(ListItem::new(env_list_label(env)));
    }

    // Highlight the currently selected item in the popup menu
    let items = items
        .into_iter()
        .enumerate()
        .map(|(i, item)| {
            if i == app.env_popup_selected_idx {
                item.style(app.theme.focused().add_modifier(Modifier::REVERSED))
            } else {
                item
            }
        })
        .collect::<Vec<_>>();

    let list = List::new(items).block(
        Block::default()
            .title(" Select Environment (ESC cancel, 'n' new, 'v' edit vars, 'c' cert checks) ")
            .borders(Borders::ALL),
    );

    f.render_widget(list, area);
}

/// A request's past responses, newest first; the list scrolls to keep the selection in view.
fn render_history_popup(f: &mut Frame, app: &App) {
    let Some(list) = &app.history_list else {
        return;
    };
    let area = centered_rect(80, 60, f.area());
    f.render_widget(Clear, area);
    let rows: Vec<ListItem> = list
        .entries
        .iter()
        .map(|entry| ListItem::new(history::row(entry)))
        .collect();
    let title = format!(
        " History of '{}' ({} kept; Enter show, d compare, Esc close) ",
        list.key.name,
        list.entries.len()
    );
    let widget = List::new(rows)
        .block(Block::default().title(title).borders(Borders::ALL))
        .highlight_style(app.theme.focused().add_modifier(Modifier::REVERSED));
    let mut state = ListState::default().with_selected(Some(list.selected));
    f.render_stateful_widget(widget, area, &mut state);
}

/// What changed between two past responses, over most of the screen: each change's place,
/// then what was there and what is there now.
fn render_comparison_popup(f: &mut Frame, app: &App) {
    let (Some(list), Some(comparison)) = (&app.history_list, &app.comparison) else {
        return;
    };
    let area = centered_rect(90, 80, f.area());
    f.render_widget(Clear, area);
    let hidden = app.hidden_fields.get(&list.key).map_or(0, |h| h.len());
    let block = Block::default()
        .title(format!(" {} ", comparison.title(&list.key.name, hidden)))
        .title_bottom(" x hide field, X show hidden, Esc back ")
        .borders(Borders::ALL);
    let inner = block.inner(area);
    // Only the changes that can be in view are drawn: a large body can have thousands. Each
    // takes two lines or more, so the selected one and the `rows` before it are enough.
    let (rows, selected) = (usize::from(inner.height), comparison.selected);
    let before = selected.min(rows);
    let changes = comparison
        .changes
        .iter()
        .skip(selected - before)
        .take(rows + 1);
    let items = changes.map(|change| change_item(change, inner.width.into(), &app.theme));
    let widget = List::new(items)
        .block(block)
        .highlight_style(app.theme.focused().add_modifier(Modifier::REVERSED));
    let mut state = ListState::default().with_selected(Some(before));
    f.render_stateful_widget(widget, area, &mut state);
}

/// `change` in lines of `width` columns: its place, `- ` what was there, `+ ` what is now.
fn change_item(change: &Change, width: usize, theme: &Theme) -> ListItem<'static> {
    let room = width.saturating_sub(4);
    let (old, new) = match (&change.old, &change.new) {
        (Some(old), Some(new)) => {
            let (old, new) = compare::excerpts(old, new, room);
            (Some(old), Some(new))
        }
        (old, new) => {
            let whole = |text: &String| compare::excerpt(text, 0, room);
            (old.as_ref().map(whole), new.as_ref().map(whole))
        }
    };
    let old = old.map(|text| Line::styled(format!("  - {text}"), theme.fg(theme.danger)));
    let new = new.map(|text| Line::styled(format!("  + {text}"), theme.fg(theme.json_string)));
    let place = Line::from(change.place.clone());
    let lines: Vec<Line> = [Some(place), old, new].into_iter().flatten().collect();
    ListItem::new(lines)
}

/// The globals the scripts set, as `name = value`, with the selected one highlighted.
fn render_globals_popup(f: &mut Frame, app: &App) {
    let Some(view) = app.globals_view else {
        return;
    };
    let area = centered_rect(70, 50, f.area());
    f.render_widget(Clear, area);
    let rows: Vec<ListItem> = (crate::globals::rows(&app.globals).into_iter())
        .map(ListItem::new)
        .collect();
    let title = format!(
        " Globals ({} set; d delete, D delete all, Esc close) ",
        app.globals.len()
    );
    let widget = List::new(rows)
        .block(Block::default().title(title).borders(Borders::ALL))
        .highlight_style(app.theme.focused().add_modifier(Modifier::REVERSED));
    let mut state = ListState::default().with_selected(Some(view.selected));
    f.render_stateful_widget(widget, area, &mut state);
}

fn render_env_var_popup(f: &mut Frame, app: &mut App) {
    // Make this popup slightly larger (60% width, 60% height)
    let area = centered_rect(60, 60, f.area());

    // Clear the background
    f.render_widget(Clear, area);

    // Identify which environment we are editing for the title
    let env_name = if app.env_popup_selected_idx == 0 {
        "None".to_string()
    } else {
        app.environments[app.env_popup_selected_idx - 1]
            .name
            .clone()
    };

    app.env_var_input.set_block(
        Block::default()
            .title(format!(
                " Variables for '{}' (KEY=VALUE, secrets under '# private', Ctrl+S saves) ",
                env_name
            ))
            .borders(Borders::ALL)
            .border_style(app.theme.focused()),
    );

    f.render_widget(&app.env_var_input, area);
}

fn render_new_env_popup(f: &mut Frame, app: &App) {
    // Re-using the exact layout math from the rename popup for consisitency
    let vertical_split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length((f.area().height.saturating_sub(3)) / 2),
            Constraint::Length(3),
            Constraint::Min(0),
        ])
        .split(f.area());

    let horizontal_split = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length((f.area().width.saturating_sub(40)) / 2),
            Constraint::Length(40),
            Constraint::Min(0),
        ])
        .split(vertical_split[1]);

    let area = horizontal_split[1];
    f.render_widget(Clear, area);

    let block = Block::default()
        .title(" New Environment Name (Enter to save) ")
        .borders(Borders::ALL)
        .border_style(app.theme.fg(app.theme.new_name));

    let input_widget = Paragraph::new(app.new_env_input.value()).block(block);
    f.render_widget(input_widget, area);

    f.set_cursor_position(Position {
        x: area.x + 1 + app.new_env_input.visual_cursor() as u16,
        y: area.y + 1,
    });
}

/// The question before a delete: what goes, and the keys that answer. Red, as it cannot be
/// undone once confirmed.
fn render_delete_popup(f: &mut Frame, app: &App) {
    let Some(pending) = &app.pending_delete else {
        return;
    };
    render_question(
        f,
        app,
        " Delete? (y or Enter to delete, n or Esc to keep) ",
        format!("Delete {}?", pending.what),
    );
}

/// The question before replacing a file with the response.
fn render_overwrite_popup(f: &mut Frame, app: &App) {
    let Some(form) = &app.save_form else {
        return;
    };
    render_question(
        f,
        app,
        " Replace? (y or Enter to replace, n or Esc to keep) ",
        format!(
            "{} already exists. Replace it with the response?",
            form.path()
        ),
    );
}

/// A yes-or-no question that cannot be undone once answered yes, centred, in red, with the
/// keys that answer it in `title`.
fn render_question(f: &mut Frame, app: &App, title: &str, question: String) {
    // The question, wrapped in the box: 2 columns of border and 2 of padding.
    let width = f.area().width.min(60);
    let rows = Paragraph::new(question.as_str())
        .wrap(Wrap { trim: true })
        .line_count(width.saturating_sub(4));
    let height = u16::try_from(rows).unwrap_or(u16::MAX).saturating_add(2);
    let [area] = Layout::vertical([Constraint::Length(height)])
        .flex(Flex::Center)
        .areas(f.area());
    let [area] = Layout::horizontal([Constraint::Length(width)])
        .flex(Flex::Center)
        .areas(area);

    f.render_widget(Clear, area);
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(app.theme.fg(app.theme.danger))
        .padding(Padding::horizontal(1));
    let paragraph = Paragraph::new(question)
        .wrap(Wrap { trim: true })
        .block(block);
    f.render_widget(paragraph, area);
}

/// The auth popup's rows: the kind, each field (a password as dots), the environment's
/// config ids for OAuth2, and the keys. The row with the cursor is in the focus colour.
fn auth_lines(
    form: &crate::app::AuthForm,
    label_width: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let mark = |row: usize| match form.row == row {
        true => theme.focused().add_modifier(Modifier::BOLD),
        false => Style::default(),
    };
    let hint = theme.fg(theme.hint);
    let mut lines = vec![Line::styled(
        format!("{:<label_width$}◀ {} ▶", "Type", form.kind.name()),
        mark(0),
    )];
    for (i, (label, field)) in form.kind.fields().iter().zip(&form.fields).enumerate() {
        let value = match *label {
            "Password" => "•".repeat(field.value().chars().count()),
            _ => field.value().to_string(),
        };
        lines.push(Line::styled(
            format!("{label:<label_width$}{value}"),
            mark(i + 1),
        ));
    }
    if form.kind == auth::Kind::OAuth2 {
        let configs = match form.configs.is_empty() {
            true => "none in the active environment (Security.Auth)".to_string(),
            false => form.configs.join(", "),
        };
        lines.push(Line::styled(format!("Configs: {configs}"), hint));
    }
    lines.push(Line::styled(
        "↑↓ move · ←→ type · Enter set · Esc cancel",
        hint,
    ));
    lines
}

/// The auth popup: the kind on the first row, then its fields, the row with the cursor in
/// yellow. A password shows as dots. For OAuth2 the environment's config ids are listed.
fn render_auth_popup(f: &mut Frame, app: &App) {
    let Some(form) = &app.auth_form else {
        return;
    };
    let title = match &form.target {
        AuthTarget::Request => " Auth for this request ".to_string(),
        AuthTarget::Folder { name, .. } => format!(" Auth for every request in \"{name}\" "),
    };
    let label_width = 16;
    let lines = auth_lines(form, label_width, &app.theme);
    let width = f.area().width.min(64);
    let height = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .saturating_add(2);
    let [area] = Layout::vertical([Constraint::Length(height)])
        .flex(Flex::Center)
        .areas(f.area());
    let [area] = Layout::horizontal([Constraint::Length(width)])
        .flex(Flex::Center)
        .areas(area);
    f.render_widget(Clear, area);
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(app.theme.focused());
    f.render_widget(Paragraph::new(lines).block(block), area);
    if let Some(field) = form.row.checked_sub(1).and_then(|i| form.fields.get(i)) {
        f.set_cursor_position(Position {
            x: area.x + 1 + label_width as u16 + field.visual_cursor() as u16,
            y: area.y + 1 + form.row as u16,
        });
    }
}

fn render_rename_popup(f: &mut Frame, app: &App) {
    // Create a layout that centers a box exactly 3 lines high and 40 columns wide
    let vertical_split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length((f.area().height.saturating_sub(3)) / 2),
            Constraint::Length(3), // Exact height for an input box with borders
            Constraint::Min(0),
        ])
        .split(f.area());

    let horizontal_split = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length((f.area().width.saturating_sub(40)) / 2),
            Constraint::Length(40),
            Constraint::Min(0),
        ])
        .split(vertical_split[1]);

    let area = horizontal_split[1];

    // Clear the background behind the popup so text doesn't bleed through
    f.render_widget(Clear, area);

    // Draw the input box
    let block = Block::default()
        .title(" Rename Request (Enter to save, Esc to cancel) ")
        .borders(Borders::ALL)
        .border_style(app.theme.focused());

    let input_widget = Paragraph::new(app.rename_input.value()).block(block);
    f.render_widget(input_widget, area);

    // Draw the blinking cursor inside the popup
    f.set_cursor_position(Position {
        x: area.x + 1 + app.rename_input.visual_cursor() as u16,
        y: area.y + 1,
    });
}

/// The path the response is saved to, scrolled to keep the cursor in view, with the body's
/// size in the corner.
fn render_save_popup(f: &mut Frame, app: &App) {
    let Some(form) = &app.save_form else {
        return;
    };
    let width = f.area().width.min(70);
    let [area] = Layout::vertical([Constraint::Length(3)])
        .flex(Flex::Center)
        .areas(f.area());
    let [area] = Layout::horizontal([Constraint::Length(width)])
        .flex(Flex::Center)
        .areas(area);
    f.render_widget(Clear, area);
    let block = Block::default()
        .title(" Save response to (Enter save, Esc cancel) ")
        .title_bottom(Line::from(format!(" {} bytes ", form.bytes.len())).right_aligned())
        .borders(Borders::ALL)
        .border_style(app.theme.focused());
    let inner = usize::from(width.saturating_sub(2));
    let scroll = form.path.visual_scroll(inner.saturating_sub(1));
    let field = Paragraph::new(form.path.value())
        .scroll((0, u16::try_from(scroll).unwrap_or(u16::MAX)))
        .block(block);
    f.render_widget(field, area);
    let cursor = form.path.visual_cursor().saturating_sub(scroll);
    f.set_cursor_position(Position {
        x: area.x + 1 + u16::try_from(cursor).unwrap_or(u16::MAX),
        y: area.y + 1,
    });
}

/// The passphrase for an environment's key, typed as dots, under the key's file; after a
/// wrong one, a line saying so.
fn render_unlock_popup(f: &mut Frame, app: &App) {
    let Some(unlock) = &app.unlock else {
        return;
    };
    let width = f.area().width.min(70);
    let [area] = Layout::vertical([Constraint::Length(4)])
        .flex(Flex::Center)
        .areas(f.area());
    let [area] = Layout::horizontal([Constraint::Length(width)])
        .flex(Flex::Center)
        .areas(area);
    f.render_widget(Clear, area);
    let lock = &unlock.lock;
    let note = match lock.wrong {
        true => format!("Wrong passphrase for {}; try again", lock.file_name()),
        false => format!("Key: {}", lock.file_name()),
    };
    let block = Block::default()
        .title(format!(" Key passphrase for {:?} ", lock.environment))
        .title_bottom(Line::from(" Enter send, Esc don't send ").right_aligned())
        .borders(Borders::ALL)
        .border_style(app.theme.focused());
    let dots = "\u{2022}".repeat(unlock.passphrase.value().chars().count());
    let text = vec![
        Line::from(dots.clone()),
        Line::from(note).style(app.theme.status(lock.wrong)),
    ];
    f.render_widget(Paragraph::new(text).block(block), area);
    f.set_cursor_position(Position {
        // One dot per character, so the cursor's place is its index in characters, not
        // the display width that `visual_cursor` counts.
        x: area.x + 1 + u16::try_from(unlock.passphrase.cursor()).unwrap_or(u16::MAX),
        y: area.y + 1,
    });
}

/// How many rows `text` takes in `width` columns, broken anywhere.
fn rows(text: &str, width: u16) -> usize {
    text.chars().count().div_ceil(usize::from(width.max(1)))
}

/// Where to sign in, and what then. The popup is as wide as the screen with no borders at
/// its sides, so the page's address can be selected whole in a terminal without a clipboard.
fn render_sign_in_popup(f: &mut Frame, app: &App) {
    let Some(open) = &app.sign_in else {
        return;
    };
    let width = f.area().width;
    let url = open.ask.prompt.url();
    let after = match &open.ask.prompt {
        Prompt::Page { after, .. } => after.clone(),
        Prompt::Device { code, .. } => format!("Type this code there: {code}"),
    };
    let mut text = vec![
        Line::from("Sign in on this page:"),
        Line::from(url).style(app.theme.focused()),
        Line::default(),
        Line::from(after.as_str()),
    ];
    text.extend(
        open.note
            .iter()
            .map(|note| Line::from(format!("Not yet: {note}.")).style(app.theme.status(true))),
    );
    let lines: usize = text
        .iter()
        .map(|line| rows(&line.to_string(), width).max(1))
        .sum();
    // The borders, the address line, and two rows to spare: words wrap sooner than `rows` says.
    let height = u16::try_from(lines + 5).unwrap_or(u16::MAX);
    let [area] = Layout::vertical([Constraint::Length(height)])
        .flex(Flex::Center)
        .areas(f.area());
    f.render_widget(Clear, area);
    let block = Block::default()
        .title(format!(" Sign in for {:?} ", open.ask.config))
        .title_bottom(
            Line::from(" Enter open the page, Ctrl+K copy its address, Esc don't send ")
                .right_aligned(),
        )
        .borders(Borders::TOP.union(Borders::BOTTOM))
        .border_style(app.theme.focused());
    let inner = block.inner(area);
    f.render_widget(block, area);
    let [words, field] = Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(inner);
    f.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }), words);
    if matches!(open.ask.prompt, Prompt::Page { .. }) {
        render_pasted(f, &open.pasted, field);
    }
}

/// The address pasted so far after `Address: `, scrolled to keep the cursor in view.
fn render_pasted(f: &mut Frame, pasted: &tui_input::Input, area: Rect) {
    const LABEL: &str = "Address: ";
    let [label, area] = Layout::horizontal([Constraint::Length(9), Constraint::Min(0)]).areas(area);
    f.render_widget(LABEL, label);
    let scroll = pasted.visual_scroll(usize::from(area.width.saturating_sub(1)));
    let scrolled = u16::try_from(scroll).unwrap_or(u16::MAX);
    f.render_widget(Paragraph::new(pasted.value()).scroll((0, scrolled)), area);
    let cursor = pasted.visual_cursor().saturating_sub(scroll);
    f.set_cursor_position(Position {
        x: area.x + u16::try_from(cursor).unwrap_or(u16::MAX),
        y: area.y,
    });
}

fn render_sidebar(f: &mut Frame, app: &App, area: Rect) {
    let visible_nodes = app.get_visible_nodes();

    let items: Vec<ListItem> = visible_nodes
        .iter()
        .enumerate()
        .map(|(i, node)| {
            let style = if i == app.selected_node_idx {
                app.theme.focused().add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };

            // Calculate visual indentation based on depth
            let indent = "  ".repeat(node.depth);

            // Format the icon and text based on type
            let text = match &node.node_type {
                NodeType::Folder { expanded: true } => format!("{}▼ 📂 {}", indent, node.name),
                NodeType::Folder { expanded: false } => format!("{}▶ 📁 {}", indent, node.name),
                NodeType::Request(req) => format!("{}  [{:?}] {}", indent, req.method, node.name),
            };

            ListItem::new(text).style(style)
        })
        .collect();

    let style = if app.focus == Focus::Sidebar {
        app.theme.focused()
    } else {
        Style::default()
    };

    let title = match app.search_query() {
        Some(_) => format!(" Collections: {} found ", found_requests(&visible_nodes)),
        None => " Collections ".to_string(),
    };
    let list = List::new(items).block(
        Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(style),
    );

    match &app.tree_search {
        Some(search) => {
            // The search line sits under the list, inside the sidebar's width.
            let [list_area, line_area] =
                Layout::vertical([Constraint::Min(1), Constraint::Length(3)]).areas(area);
            f.render_widget(list, list_area);
            render_search_line(f, app, &search.query, line_area);
        }
        None => f.render_widget(list, area),
    }
}

/// How many of `nodes` are requests.
fn found_requests(nodes: &[crate::app::VisibleNode]) -> usize {
    nodes
        .iter()
        .filter(|node| matches!(node.node_type, NodeType::Request(_)))
        .count()
}

/// The sidebar's search line, with the cursor in it.
fn render_search_line(f: &mut Frame, app: &App, query: &tui_input::Input, area: Rect) {
    let line = Paragraph::new(query.value()).block(
        Block::default()
            .title(" Search: Enter go, Esc back ")
            .borders(Borders::ALL)
            .border_style(app.theme.focused()),
    );
    f.render_widget(line, area);
    f.set_cursor_position(Position {
        x: area.x + 1 + query.visual_cursor() as u16,
        y: area.y + 1,
    });
}

fn render_main_panel(f: &mut Frame, app: &mut App, area: Rect) {
    // 1. Split off the bottom rows for the Status Bar first, as many as its message needs.
    let status = status_bar(app);
    let main_and_status = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(0),
            Constraint::Length(status_rows(&status, area.width)),
        ])
        .split(area);

    let main_area = main_and_status[0];
    let status_area = main_and_status[1];

    let nodes = app.get_visible_nodes();
    if let Some(active_node) = nodes.get(app.selected_node_idx) {
        match &active_node.node_type {
            NodeType::Request(req) => {
                render_request_panel(f, app, req, &active_node.name, main_area)
            }
            NodeType::Folder { .. } => {
                render_folder_panel(f, &active_node.name, main_area, &app.theme)
            }
        }
    }
    f.render_widget(status, status_area);
}

/// Where `label` sits in the title of the URL bar drawn at `url`: after the border's corner
/// and the title's leading space, cut to the bar's width.
fn method_label(url: Rect, label: &str) -> Rect {
    let start = url.x.saturating_add(2);
    let end = url.right().saturating_sub(1);
    let width = u16::try_from(label.chars().count()).unwrap_or(u16::MAX);
    Rect::new(start, url.y, width.min(end.saturating_sub(start)), 1)
}

/// The most rows the status bar grows to: enough for an error with its reason and causes,
/// while the panels above stay usable.
const MAX_STATUS_ROWS: u16 = 4;

/// The rows `bar` needs at `width`, from one to [`MAX_STATUS_ROWS`]: one row cut long
/// messages off, hiding the advice and causes at their end.
fn status_rows(bar: &Paragraph, width: u16) -> u16 {
    u16::try_from(bar.line_count(width))
        .unwrap_or(MAX_STATUS_ROWS)
        .clamp(1, MAX_STATUS_ROWS)
}

/// One row of the environment list: its name, marked when certificate checks are off and
/// when it presents a client certificate.
fn env_list_label(env: &Environment) -> String {
    let checks_off = env
        .accept_invalid_certs
        .then_some("🔓 certificate checks off");
    let certificate = env
        .client_certificate
        .is_some()
        .then_some("🪪 client certificate");
    std::iter::once(env.name.as_str())
        .chain(checks_off)
        .chain(certificate)
        .collect::<Vec<_>>()
        .join(" ")
}

/// The file name of `env`'s client certificate, for the status bar: the whole path may be
/// long.
fn certificate_name(env: &Environment) -> Option<String> {
    let path = &env.client_certificate.as_ref()?.certificate;
    let name = std::path::Path::new(path).file_name()?;
    Some(name.to_string_lossy().into_owned())
}

/// The status bar's text: what the active environment `env` does to TLS (certificate
/// checks off, a client certificate), then the status message, each part only when there.
fn status_text(env: Option<&Environment>, message: &str) -> String {
    let checks_off = env
        .filter(|env| env.accept_invalid_certs)
        .map(|env| format!("🔓 certificate checks off ({})", env.name));
    let certificate = env
        .and_then(certificate_name)
        .map(|name| format!("🪪 client certificate {name}"));
    let message = (!message.is_empty()).then(|| message.to_string());
    [checks_off, certificate, message]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" │ ")
}

/// The environment requests are sent in.
fn active_env<'a>(app: &'a App) -> Option<&'a Environment> {
    app.active_env_idx.and_then(|idx| app.environments.get(idx))
}

/// The bar along the bottom: the latest status message. While the active environment has
/// certificate checks off it also says so, in red, and stays that way whatever the message,
/// so unchecked requests are never sent unnoticed; a client certificate it presents is
/// named there too.
fn status_bar(app: &App) -> Paragraph<'static> {
    let message = app.status_message.as_deref().unwrap_or("");
    let env = active_env(app);
    let text = status_text(env, message);
    let warning = env.is_some_and(|env| env.accept_invalid_certs);
    let text = with_badge(sockets_badge(app), text);
    let text = with_badge(crate::remote::badge(&app.agents), text);
    Paragraph::new(text)
        .style(app.theme.status(warning))
        .wrap(Wrap { trim: false })
}

/// How many WebSockets the app holds open, if any.
fn sockets_badge(app: &App) -> Option<String> {
    match app.sockets.values().filter(|s| s.is_live()).count() {
        0 => None,
        1 => Some("🔌 1 WebSocket open".to_string()),
        n => Some(format!("🔌 {n} WebSockets open")),
    }
}

/// The status bar's `text` after the agents' badge, when an agent has asked something.
fn with_badge(badge: Option<String>, text: String) -> String {
    match (badge, text.is_empty()) {
        (None, _) => text,
        (Some(badge), true) => badge,
        (Some(badge), false) => format!("{badge} │ {text}"),
    }
}

/// The focus style for the focused pane's border, default otherwise.
fn focus_style(app: &App, pane: Focus) -> Style {
    if app.focus == pane {
        app.theme.focused()
    } else {
        Style::default()
    }
}

/// The URL bar, params, headers and body editors, and the response of the selected request.
fn render_request_panel(f: &mut Frame, app: &mut App, req: &ApiRequest, name: &str, area: Rect) {
    // --- RENDER REQUEST UI ---
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),      // URL Bar
            Constraint::Length(6),      // Params and Headers Editors (Fixed height)
            Constraint::Min(6),         // Body Editor (takes at least 10 lines)
            Constraint::Percentage(45), // Response (takes remaining bottom half)
        ])
        .split(area);

    let url_style = focus_style(app, Focus::UrlBar);

    let keys = match req.method {
        crate::models::HttpMethod::RUN => "Press 'e' to edit",
        _ => "Press 'e' to edit, Ctrl+Y to change method",
    };
    let url_title = format!(" [{:?}] {name} ({keys}) ", req.method);

    // Top: Request URL Bar
    let url_block = Paragraph::new(app.url_input.value()).block(
        Block::default()
            .title(url_title)
            .borders(Borders::ALL)
            .border_style(url_style),
    );
    f.render_widget(url_block, chunks[0]);
    app.areas.url = chunks[0];
    app.areas.method = method_label(chunks[0], &format!("[{:?}]", req.method));

    if app.focus == Focus::UrlBar {
        // We calculate where the cursor should sit based on the chunk coordinates
        // chunks[0].x + 1 accounts for the border thickness
        f.set_cursor_position(Position {
            x: chunks[0].x + 1 + app.url_input.visual_cursor() as u16,
            y: chunks[0].y + 1,
        });
    }

    // Params beside headers, so the query editor takes no height from the body or response.
    let editors = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(chunks[1]);

    let params_style = focus_style(app, Focus::ParamsEditor);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(params_style)
        .title(" Params (Format: `name=value`) ");
    app.params_input
        .set_block(vim_label(block, app, Focus::ParamsEditor));
    f.render_widget(&app.params_input, editors[0]);
    app.areas.params = editors[0];

    let headers_style = focus_style(app, Focus::HeadersEditor);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(headers_style)
        .title(" Headers (Format: `Key: Value`) ");
    app.headers_input
        .set_block(vim_label(block, app, Focus::HeadersEditor));
    f.render_widget(&app.headers_input, editors[1]);
    app.areas.headers = editors[1];

    let body_style = focus_style(app, Focus::BodyEditor);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(body_style)
        .title(format!(
            " Body ({:?}) - Press 'Tab' to switch focus ",
            req.body.body_type
        ));
    app.body_input
        .set_block(vim_label(block, app, Focus::BodyEditor));

    f.render_widget(&app.body_input, chunks[2]);
    app.areas.body = chunks[2];
    app.areas.response = chunks[3];

    // Bottom: Response Area
    let report = app
        .active_request_id
        .as_ref()
        .and_then(|id| app.handler_results.get(id))
        .map(crate::handler::report)
        .unwrap_or_default();
    app.response_viewer.show_handler_report(report);
    if let Some(session) = shown_socket(app) {
        let focused = app.focus == Focus::Response;
        let theme = &app.theme;
        let line = app.message_line.as_ref();
        render_socket(
            f,
            chunks[3],
            session,
            line,
            focused,
            focus_style(app, Focus::Response),
            theme,
        );
        return;
    }
    let reading = (app.active_request_id.as_ref()).and_then(|id| app.streams.get(id));
    if let Some(reading) = reading {
        let focused = app.focus == Focus::Response;
        render_stream(
            f,
            chunks[3],
            reading,
            focused,
            focus_style(app, Focus::Response),
        );
        return;
    }
    app.response_viewer.render(
        f,
        chunks[3],
        app.is_loading,
        app.active_response.as_ref(),
        app.focus == Focus::Response,
    );
}

/// The selected request's socket, if the Response pane shows it: while it is open or
/// opening, or once it failed, which leaves no response to show instead.
fn shown_socket<'a>(app: &'a App) -> Option<&'a crate::live_socket::Session> {
    let id = app.active_request_id.as_ref()?;
    let failed = |s: &&crate::live_socket::Session| {
        matches!(
            s.phase,
            crate::live_socket::Phase::Ended(crate::live_socket::Ending::Failed(_))
        )
    };
    (app.sockets.get(id)).filter(|session| session.is_live() || failed(session))
}

/// Draws `session`'s conversation in `area`, its latest messages at the bottom, above the
/// message `line` while one is open.
fn render_socket(
    f: &mut Frame,
    area: Rect,
    session: &crate::live_socket::Session,
    line: Option<&tui_input::Input>,
    focused: bool,
    border: Style,
    theme: &Theme,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border)
        .title(socket_title(session, focused));
    let inner = block.inner(area);
    f.render_widget(block, area);
    let (talk, typed) = message_line_area(inner, line);
    let style = match session.is_live() {
        true => Style::default(),
        false => theme.fg(theme.hint),
    };
    let text = latest_lines(&session.messages, talk.height);
    f.render_widget(Paragraph::new(text).style(style), talk);
    if let Some((typed, input)) = typed {
        let (text, cursor) = crate::response_viewer::line_view('>', input, typed.width);
        f.render_widget(Paragraph::new(text), typed);
        if focused {
            f.set_cursor_position((typed.x + cursor, typed.y));
        }
    }
}

/// Draws `reading`'s lines in `area` as they come, its latest at the bottom.
fn render_stream(
    f: &mut Frame,
    area: Rect,
    reading: &crate::live_stream::Reading,
    focused: bool,
    border: Style,
) {
    let keys = match focused {
        true => " (x: stop)",
        false => "",
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border)
        .title(format!(" Stream · {}{keys} ", reading.summary()));
    let inner = block.inner(area);
    f.render_widget(block, area);
    let text = reading.latest(usize::from(inner.height)).join("\n");
    f.render_widget(Paragraph::new(text), inner);
}

/// The socket pane's title: where the socket is, and the keys that work on it from here.
fn socket_title(session: &crate::live_socket::Session, focused: bool) -> String {
    let keys = match (focused, session.is_open()) {
        (true, true) => " (i: message | x: close)",
        (false, true) => " (Tab here to type)",
        _ => "",
    };
    format!(" WebSocket · {}{keys} ", session.summary())
}

/// `inner` split into the conversation and, while `line` is open and there is room, the
/// row it is typed on.
fn message_line_area(
    inner: Rect,
    line: Option<&tui_input::Input>,
) -> (Rect, Option<(Rect, &tui_input::Input)>) {
    match line.filter(|_| inner.height > 1) {
        Some(input) => {
            let [talk, typed] =
                Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(inner);
            (talk, Some((typed, input)))
        }
        None => (inner, None),
    }
}

/// The last `rows` lines of the timed transcript of `messages`.
fn latest_lines(messages: &[crate::websocket::Message], rows: u16) -> String {
    let transcript = crate::websocket::transcript(messages);
    let lines: Vec<&str> = transcript.lines().collect();
    let first = lines.len().saturating_sub(usize::from(rows));
    lines[first..].join("\n")
}

/// The instructions shown when a folder is selected.
fn render_folder_panel(f: &mut Frame, name: &str, area: Rect, theme: &Theme) {
    // --- RENDER FOLDER UI ---
    // If they highlight a folder, just show a clean instructional screen
    let msg = format!(
        "\n\n📂 {}\n\nPress 'Enter' to open/close this folder.\nPress 'Ctrl + N' to create a new request inside it.\nPress 'Ctrl + R' to rename it.",
        name
    );

    let folder_block = Paragraph::new(msg)
        .alignment(ratatui::layout::Alignment::Center)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(theme.fg(theme.hint)),
        );
    f.render_widget(folder_block, area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::PendingDelete;
    use crate::models::Collection;
    use ratatui::style::Color;
    use ratatui::{Terminal, backend::TestBackend};

    use crate::models::{
        ApiRequest, ApiResponse, BodyType, CollectionItem, Folder, HttpMethod, RequestBody,
    };
    use std::collections::HashMap;

    fn sample_app() -> App<'static> {
        let req = ApiRequest {
            in_place: Default::default(),
            imports: vec![],
            id: "r1".to_string(),
            name: "List users".to_string(),
            url: "https://example.test/users".to_string(),
            method: HttpMethod::GET,
            headers: HashMap::from([("Accept".to_string(), "*/*".to_string())]),
            response_handlers: vec![],
            pre_request: vec![],
            body: RequestBody {
                body_type: BodyType::RawJson,
                content: Some("{}".to_string()),
            },
            save_to: None,
            directives: Default::default(),
        };
        let root = Collection {
            id: "root".to_string(),
            name: "Root".to_string(),
            description: None,
            items: vec![
                CollectionItem::Request(req),
                CollectionItem::Folder(Folder {
                    id: "f1".to_string(),
                    name: "Admin".to_string(),
                    items: vec![],
                }),
            ],
        };
        let mut app = App::new(root, Vec::new());
        app.sync_ui_to_selected_node();
        app
    }

    /// Draws the whole screen and returns it as text, one line per row.
    fn draw(app: &mut App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        terminal.draw(|f| render(f, app)).unwrap();
        let buf = terminal.backend().buffer();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_stream_shows_its_latest_lines_with_their_times_and_the_key_to_stop_it() {
        let mut app = sample_app();
        let mut reading = crate::live_stream::Reading::new(1);
        reading.status = Some(200);
        reading.lines = (0..60)
            .map(|n| crate::stream::Line {
                text: format!("data: {n}"),
                elapsed_ms: n * 100,
            })
            .collect();
        app.streams.insert("r1".into(), reading);
        app.focus = Focus::Response;
        let screen = draw(&mut app);
        assert!(
            screen.contains(" Stream · 200 · reading · 60 lines (x: stop) "),
            "{screen}"
        );
        assert!(screen.contains("+5.900s data: 59"), "{screen}");
        assert!(!screen.contains("data: 0 "), "only the latest that fit");
        app.focus = Focus::Sidebar;
        assert!(!draw(&mut app).contains("(x: stop)"));
    }

    #[test]
    fn the_method_key_shows_on_a_request_but_not_on_a_run_block() {
        let mut app = sample_app();
        assert!(draw(&mut app).contains("Ctrl+Y to change method"));
        if let CollectionItem::Request(req) = &mut app.root_collection.items[0] {
            req.method = HttpMethod::RUN;
        }
        let screen = draw(&mut app);
        assert!(
            screen.contains("[RUN] List users (Press 'e' to edit)"),
            "{screen}"
        );
        assert!(!screen.contains("Ctrl+Y to change method"));
    }

    #[test]
    fn the_message_line_needs_a_row_of_its_own() {
        let input = tui_input::Input::new("hi".into());
        let one_row = Rect::new(0, 0, 10, 1);
        let (talk, typed) = message_line_area(one_row, Some(&input));
        assert_eq!((talk, typed.is_none()), (one_row, true));
        let two_rows = Rect::new(0, 0, 10, 2);
        let (talk, typed) = message_line_area(two_rows, Some(&input));
        assert_eq!(talk.height, 1);
        assert_eq!(typed.map(|(row, _)| row.y), Some(1));
    }

    #[test]
    fn a_websocket_shows_its_latest_lines_its_keys_the_message_line_and_the_open_count() {
        use crate::live_socket::{Ending, Handshake, Happened, Session};
        use crate::websocket::{Direction, Message};
        let mut app = sample_app();
        let opened = Happened::Opened(Handshake {
            url: "ws://h/".into(),
            status: 101,
            headers: vec![],
        });
        let mut session = Session::new(1).after(opened);
        for n in 0..40 {
            let mut message = Message::new(Direction::Received, format!("line {n}"));
            message.elapsed_ms = Some(n * 1000);
            session = session.after(Happened::Message(message));
        }
        app.sockets.insert("r1".into(), session.clone());
        app.focus = Focus::Response;
        app.message_line = Some(tui_input::Input::new("hel".into()));
        let screen = draw(&mut app);
        assert!(screen.contains(" WebSocket · open · 40 messages (i: message | x: close) "));
        assert!(screen.contains("+39.000s < line 39"), "{screen}");
        assert!(!screen.contains("< line 0 "), "only the latest that fit");
        assert!(screen.contains(">hel"));
        assert!(screen.contains(" 1 WebSocket open"), "{screen}");
        // The cursor sits after what was typed, on the message line.
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let (row, line) = (screen.lines().enumerate())
            .find(|(_, line)| line.contains(">hel"))
            .expect("the message line");
        let column = line.chars().take_while(|c| *c != '>').count() + ">hel".len();
        let cursor = terminal.get_cursor_position().unwrap();
        assert_eq!((cursor.x, cursor.y), (column as u16, row as u16));

        app.focus = Focus::Sidebar;
        app.message_line = None;
        app.sockets.insert("r2".into(), Session::new(2));
        let screen = draw(&mut app);
        assert!(screen.contains("(Tab here to type)"));
        assert!(screen.contains(" 2 WebSockets open"));

        let failed = session.after(Happened::Ended(Ending::Failed("reset".into())));
        app.sockets = HashMap::from([("r1".into(), failed)]);
        let screen = draw(&mut app);
        assert!(
            screen.contains(" WebSocket · failed: reset · 40 messages "),
            "{screen}"
        );
        assert!(!screen.contains("WebSockets open") && !screen.contains("WebSocket open"));
        // Closed, the conversation is a response, shown as one.
        let closed = Session::new(3).after(Happened::Ended(Ending::ByYou));
        app.sockets = HashMap::from([("r1".into(), closed)]);
        assert!(!draw(&mut app).contains(" WebSocket ·"));
    }

    #[test]
    fn the_focused_editor_shows_vims_mode_while_vim_is_on() {
        let mut app = sample_app();
        app.focus = Focus::BodyEditor;
        assert!(!draw(&mut app).contains(" NORMAL "));
        app.vim_emulation_active = true;
        let screen = draw(&mut app);
        assert_eq!(screen.matches(" NORMAL ").count(), 1, "{screen}");
        app.zoom_editor_open = true;
        assert_eq!(draw(&mut app).matches(" NORMAL ").count(), 2, "zoomed too");
        app.zoom_editor_open = false;
        app.focus = Focus::Sidebar;
        assert!(!draw(&mut app).contains(" NORMAL "));
    }

    #[test]
    fn the_sidebar_search_shows_its_query_the_found_count_and_the_cursor() {
        use crate::app::TreeSearch;
        let mut app = sample_app();
        let screen = draw(&mut app);
        assert!(screen.contains(" Collections "));
        assert!(!screen.contains("Search"));

        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        app.tree_search = Some(TreeSearch {
            query: tui_input::Input::new("users".into()),
            previous: 0,
        });
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let screen = draw(&mut app);
        assert!(screen.contains(" Collections: 1 found "), "{screen}");
        assert!(screen.contains(" Search: Enter go, Esc back "), "{screen}");
        let rows: Vec<&str> = screen.lines().collect();
        let at = rows
            .iter()
            .position(|row| row.contains("│users"))
            .expect("the query is drawn");
        assert!(
            rows[at - 1].contains(" Search: "),
            "the line has its own box"
        );
        let cursor = terminal.get_cursor_position().unwrap();
        assert_eq!(cursor.y as usize, at);
        let x = rows[at].chars().position(|c| c == 'u').unwrap();
        assert_eq!(cursor.x as usize, x + "users".len());

        app.tree_search = Some(TreeSearch {
            query: tui_input::Input::new("qz".into()),
            previous: 0,
        });
        assert!(draw(&mut app).contains(" Collections: 0 found "));

        app.tree_search = Some(TreeSearch::default());
        let screen = draw(&mut app);
        assert!(
            screen.contains(" Collections "),
            "a blank query finds nothing yet"
        );
        assert!(screen.contains("Admin"));
    }

    #[test]
    fn help_lines_pad_keys_to_one_column_and_space_the_sections() {
        let sections = vec![
            (
                "Sidebar",
                vec![("Down / j".to_string(), "Next"), ("e".to_string(), "Edit")],
            ),
            ("Everywhere", vec![("F1".to_string(), "Help")]),
        ];
        let text: Vec<String> = help_lines(&sections, Style::default())
            .iter()
            .map(|line| line.to_string())
            .collect();
        assert_eq!(
            text,
            [
                "Sidebar",
                "  Down / j  Next",
                "  e         Edit",
                "",
                "Everywhere",
                "  F1  Help",
            ]
        );
    }

    #[test]
    fn help_height_is_the_number_of_lines_the_help_draws() {
        use crate::keymap::{Context, Keymap, layers};
        let keymap = Keymap::default();
        for place in [Context::Sidebar, Context::Environments, Context::Help] {
            let layers = layers(place);
            let drawn = help_lines(&keymap.help(&layers), Style::default()).len();
            assert_eq!(usize::from(keymap.help_height(&layers)), drawn, "{place:?}");
        }
    }

    #[test]
    fn help_shows_the_keys_of_its_place_over_the_popup_and_scrolls() {
        use crate::keymap::Context;
        let mut app = sample_app();
        app.env_popup_open = true;
        app.help = Some(crate::app::HelpView {
            layers: vec![Context::Environments, Context::Always],
            scroll: 0,
        });
        // The help's first line of text: the row under its title.
        let first_line = |app: &mut App| {
            let screen = draw(app);
            let rows: Vec<&str> = screen.lines().collect();
            let top = rows
                .iter()
                .position(|r| r.contains("Keys (j/k scroll, Esc close)"));
            rows[top.expect("help drawn") + 1].to_string()
        };
        assert!(first_line(&mut app).contains("│Environments "));
        let screen = draw(&mut app);
        assert!(
            screen.contains("c         Certificate checks off or on"),
            "{screen}"
        );
        assert!(screen.contains("Ctrl+C  Quit"), "{screen}");
        assert!(!screen.contains("Ctrl+N"), "{screen}");
        app.help.as_mut().unwrap().scroll = 1;
        assert!(first_line(&mut app).contains("Next environment"));
    }

    #[test]
    fn render_request_shows_url_editors_and_status() {
        let mut app = sample_app();
        app.status_message = Some("ready".to_string());
        for focus in [
            Focus::UrlBar,
            Focus::ParamsEditor,
            Focus::HeadersEditor,
            Focus::BodyEditor,
            Focus::Sidebar,
        ] {
            app.focus = focus;
            let screen = draw(&mut app);
            assert!(screen.contains("[GET] List users"), "{screen}");
            assert!(screen.contains("Params (Format"), "{screen}");
            assert!(screen.contains("Headers (Format"), "{screen}");
            assert!(screen.contains("Body (RawJson)"), "{screen}");
            assert!(screen.contains("ready"), "{screen}");
        }
    }

    #[test]
    fn render_request_with_response() {
        let mut app = sample_app();
        app.active_response = Some(ApiResponse {
            stream: None,
            messages: None,
            status_code: 200,
            headers: Vec::new(),
            body: "{\"ok\":true}".to_string(),
            duration_ms: 12,
            url: "http://localhost/".to_string(),
            raw: None,
        });
        assert!(draw(&mut app).contains("200"));
    }

    #[test]
    fn render_folder_shows_instructions() {
        let mut app = sample_app();
        app.selected_node_idx = 1;
        let screen = draw(&mut app);
        assert!(screen.contains("Admin"), "{screen}");
        assert!(screen.contains("open/close this folder"), "{screen}");
    }

    #[test]
    fn render_empty_collection_draws_only_sidebar_and_status() {
        let root = Collection {
            id: "root".to_string(),
            name: "Root".to_string(),
            description: None,
            items: Vec::new(),
        };
        let mut app = App::new(root, Vec::new());
        app.status_message = None;
        let screen = draw(&mut app);
        assert!(!screen.contains("Headers (Format"), "{screen}");
    }

    #[test]
    fn the_delete_prompt_asks_about_the_node_and_wraps_a_long_name() {
        let mut app = sample_app();
        let what = "folder \"Old payment provider callbacks from the 2025 integration \
                    and its retries\" and the 12 items in it";
        app.pending_delete = Some(PendingDelete {
            id: "f1".into(),
            what: what.into(),
        });
        let screen = draw(&mut app);
        let rows: Vec<&str> = screen.lines().collect();

        let title = "┌ Delete? (y or Enter to delete, n or Esc to keep) ";
        let top = rows.iter().position(|r| r.contains(title)).expect("title");
        let left = rows[top].chars().position(|c| c == '┌');
        let bottom = top
            + rows[top..]
                .iter()
                .position(|r| r.chars().position(|c| c == '└') == left)
                .expect("bottom edge");
        // The text inside the box's side borders, a row at a time.
        let inside = |row: &str| -> String {
            let text: String = row.chars().skip(left.unwrap() + 1).take(58).collect();
            text.trim().to_string()
        };
        let question: Vec<String> = rows[top + 1..bottom].iter().map(|r| inside(r)).collect();

        assert_eq!(question.join(" "), format!("Delete {what}?"), "{screen}");
        assert!(question.len() > 1, "the question wraps: {screen}");
        // Centred in the 120 x 40 screen, 60 columns wide and just tall enough.
        assert_eq!(left, Some(30), "{screen}");
        let below = 40 - 1 - bottom;
        assert!(
            top.abs_diff(below) <= 1,
            "{top} rows above, {below} below: {screen}"
        );
    }

    /// Text the app draws holds no emoji variation selector (U+FE0F). It turns a one-column
    /// character such as ⚠ into a two-column emoji, and terminals disagree on that width:
    /// some keep one column, and tmux widens the cell after drawing it, leaving a stray
    /// character behind in the status line. Emoji that are wide by default, such as ❗,
    /// are two columns everywhere.
    #[test]
    fn no_source_file_uses_an_emoji_variation_selector() {
        let files = rust_files(std::path::Path::new("src"));
        assert!(files.iter().any(|f| f.ends_with("ui.rs")), "{files:?}");
        for path in files {
            let text = std::fs::read_to_string(&path).unwrap();
            for (n, line) in text.lines().enumerate() {
                assert!(
                    !line.contains('\u{FE0F}'),
                    "{}:{}: U+FE0F in {line:?}",
                    path.display(),
                    n + 1
                );
            }
        }
    }

    /// Every `.rs` file under `dir`, in its subfolders too.
    fn rust_files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .flat_map(|path| match path.is_dir() {
                true => rust_files(&path),
                false => vec![path]
                    .into_iter()
                    .filter(|p| p.extension().is_some_and(|e| e == "rs"))
                    .collect(),
            })
            .collect()
    }

    #[test]
    fn the_save_popup_shows_the_path_the_size_then_the_question() {
        let mut app = sample_app();
        let mut form = crate::save_response::SaveForm::new(&[0; 1234], "posts-1.json".into());
        app.save_form = Some(form.clone());
        let screen = draw(&mut app);
        let row = |text: &str| {
            screen
                .lines()
                .find(|r| r.contains(text))
                .map(str::to_string)
        };
        assert!(
            row("┌ Save response to (Enter save, Esc cancel) ").is_some(),
            "{screen}"
        );
        assert!(row("│posts-1.json ").is_some(), "{screen}");
        assert!(row(" 1234 bytes ┘").is_some(), "{screen}");
        assert!(!screen.contains("Replace?"), "{screen}");

        // A path longer than the box scrolls to keep its end, where the cursor is, in view.
        form.path = tui_input::Input::new(format!("{}/end.json", "d".repeat(100)));
        form.stage = crate::save_response::Stage::ConfirmingOverwrite;
        app.save_form = Some(form);
        let screen = draw(&mut app);
        assert!(screen.contains("/end.json"), "{screen}");
        assert!(
            screen.contains("┌ Replace? (y or Enter to replace, n or Esc to keep) "),
            "{screen}"
        );
        assert!(
            screen.contains("already exists. Replace it with the"),
            "{screen}"
        );
    }

    #[test]
    fn the_save_popups_cursor_follows_the_path_as_it_scrolls() {
        let cursor_after = |path: String| {
            let mut app = sample_app();
            let mut form = crate::save_response::SaveForm::new(b"x", String::new());
            form.path = tui_input::Input::new(path);
            app.save_form = Some(form);
            let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
            terminal.draw(|f| render(f, &mut app)).unwrap();
            terminal.get_cursor_position().unwrap()
        };
        // The 70-column box is centred in 120 x 40: its border at column 25, row 19; the
        // text starts one in.
        assert_eq!(cursor_after("a.json".into()), Position { x: 32, y: 20 });
        // A path longer than the 68 columns inside scrolls; the cursor stays at the end,
        // in the last column.
        assert_eq!(cursor_after("d".repeat(100)), Position { x: 93, y: 20 });
    }

    #[test]
    fn the_globals_popup_lists_each_global_with_its_value() {
        let mut app = sample_app();
        app.globals = std::collections::BTreeMap::from([
            ("token".into(), "t-1".into()),
            ("user".into(), "ada".into()),
        ]);
        app.globals_view = Some(crate::globals::GlobalsView { selected: 1 });
        let screen = draw(&mut app);
        assert!(
            screen.contains("Globals (2 set; d delete, D delete all, Esc close)"),
            "{screen}"
        );
        assert!(
            screen.contains("token = t-1") && screen.contains("user = ada"),
            "{screen}"
        );
    }

    fn comparing(app: &mut App, old: &str, new: &str) {
        let key = crate::history::HistoryKey {
            folders: vec![],
            name: "me".into(),
        };
        let entry = |body: &str, at| {
            let response = crate::test_support::response(200, body);
            crate::history::entry(HttpMethod::GET, &response, at)
        };
        let (old, new) = (entry(old, 0), entry(new, 86_400));
        app.comparison = Some(compare::Comparison::new(
            old.clone(),
            new.clone(),
            &Default::default(),
        ));
        app.history_list = Some(crate::app::HistoryList {
            key,
            entries: vec![new, old],
            selected: 1,
        });
    }

    #[test]
    fn the_comparison_popup_shows_each_change_over_the_history() {
        let mut app = sample_app();
        comparing(
            &mut app,
            r#"{"a": 1, "b": "was"}"#,
            r#"{"a": 2, "c": "is"}"#,
        );
        let screen = draw(&mut app);
        for shown in [
            "3 changes · 'me' from 1970-01-01 00:00:00Z to 1970-01-02 00:00:00Z",
            "$.a",
            "  - 1 ",
            "  + 2 ",
            "$.b",
            "  - \"was\"",
            "$.c",
            "  + \"is\"",
            "x hide field, X show hidden, Esc back",
        ] {
            assert!(screen.contains(shown), "{shown}: {screen}");
        }
        let key = app.history_list.as_ref().unwrap().key.clone();
        app.hidden_fields.insert(key, ["$.z".into()].into());
        let screen = draw(&mut app);
        assert!(screen.contains("3 changes, 1 field hidden"), "{screen}");
    }

    #[test]
    fn the_selected_change_is_in_view_however_many_there_are() {
        let mut app = sample_app();
        let list = |n: usize| serde_json::to_string(&vec![n; 500]).unwrap();
        comparing(&mut app, &list(1), &list(2));
        for selected in [0, 7, 250, 499] {
            app.comparison.as_mut().unwrap().selected = selected;
            let screen = draw(&mut app);
            assert!(screen.contains(&format!("$[{selected}]")), "{screen}");
        }
        app.comparison.as_mut().unwrap().selected = 0;
        let screen = draw(&mut app);
        assert!(screen.contains("$[1]"), "the next ones show too: {screen}");
    }

    #[test]
    fn a_change_is_cut_to_the_popup_with_its_difference_in_view() {
        let theme = sample_app().theme;
        let change = Change {
            place: "$.a".into(),
            field: None,
            old: Some(format!("{}old", "x".repeat(90))),
            new: Some(format!("{}new", "x".repeat(90))),
        };
        let item = change_item(&change, 34, &theme);
        assert_eq!((item.width(), item.height()), (18, 3));
        let added = Change {
            old: None,
            ..change
        };
        let item = change_item(&added, 34, &theme);
        assert_eq!((item.width(), item.height()), (34, 2));
    }

    fn unlocking(app: &mut App, typed: &str, wrong: bool) {
        let mut passphrase = tui_input::Input::default();
        passphrase = passphrase.with_value(typed.into());
        app.unlock = Some(crate::app::Unlock {
            lock: crate::client_cert::Lock {
                environment: "dev".into(),
                file: "certs/me.p12".into(),
                wrong,
            },
            passphrase,
            request: Box::new(match &sample_app().root_collection.items[0] {
                CollectionItem::Request(req) => req.clone(),
                CollectionItem::Folder(_) => unreachable!("the sample's first item is a request"),
            }),
            env: None,
        });
    }

    #[test]
    fn the_passphrase_popup_shows_dots_never_the_passphrase() {
        let mut app = sample_app();
        unlocking(&mut app, "s3cret", false);
        let screen = draw(&mut app);
        assert!(
            screen.contains("Key passphrase for \"dev\"")
                && screen.contains("Enter send, Esc don't send"),
            "{screen}"
        );
        assert!(
            screen.contains("\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}"),
            "{screen}"
        );
        assert!(
            !screen.contains("\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}"),
            "{screen}"
        );
        assert!(screen.contains("Key: me.p12"), "{screen}");
        assert!(!screen.contains("s3cret"), "{screen}");
    }

    #[test]
    fn the_passphrase_popups_cursor_sits_where_the_input_has_it() {
        let cursor_after = |lefts: usize| {
            let mut app = sample_app();
            unlocking(&mut app, "s3cr\u{4e2d}t", false);
            let unlock = app.unlock.as_mut().unwrap();
            for _ in 0..lefts {
                unlock
                    .passphrase
                    .handle(tui_input::InputRequest::GoToPrevChar);
            }
            let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
            terminal.draw(|f| render(f, &mut app)).unwrap();
            terminal.get_cursor_position().unwrap()
        };
        // The 70-column, 4-row box is centred in 120 x 40: its border at column 25, row
        // 18; the dots start one in, on the row below.
        assert_eq!(cursor_after(6), Position { x: 26, y: 19 });
        // Six characters, one dot each: the wide one counts as one column too.
        assert_eq!(cursor_after(2), Position { x: 30, y: 19 });
        assert_eq!(cursor_after(0), Position { x: 32, y: 19 });
    }

    #[test]
    fn the_passphrase_popup_says_when_the_last_one_was_wrong() {
        let mut app = sample_app();
        unlocking(&mut app, "", true);
        let screen = draw(&mut app);
        assert!(
            screen.contains("Wrong passphrase for me.p12; try again"),
            "{screen}"
        );
    }

    fn signing_in(app: &mut App, prompt: Prompt, note: Option<&str>) {
        let (pasted, _) = tokio::sync::mpsc::unbounded_channel();
        app.sign_in = Some(crate::app::SignIn {
            ask: crate::sign_in::Ask {
                request: "r1".into(),
                config: "my-login".into(),
                prompt,
                pasted,
            },
            pasted: tui_input::Input::default().with_value("https://x".into()),
            note: note.map(str::to_string),
        });
    }

    #[test]
    fn the_sign_in_popup_shows_the_whole_address_and_a_line_to_paste_on() {
        let mut app = sample_app();
        // Longer than the 120 columns `draw` has, so it takes five rows.
        let url = format!("https://idp/auth?state={}END", "s".repeat(500));
        let after = "Then paste the address here.".to_string();
        let page = Prompt::Page {
            url: url.clone(),
            after,
        };
        signing_in(&mut app, page, Some("that address has no code in it"));
        let screen = draw(&mut app);
        let (first, rest) = (&url[..120], &url[480..]);
        for shown in [
            "Sign in for \"my-login\" ───",
            first,
            rest,
            "Then paste the address here.",
            "Not yet: that address has no code in it.",
            "Address: https://x",
            "Enter open the page, Ctrl+K copy its address, Esc don't send",
        ] {
            assert!(screen.contains(shown), "{shown}: {screen}");
        }
        // Nine rows of text, the borders, the line to paste on and two to spare.
        let row = |text: &str| screen.lines().position(|line| line.contains(text)).unwrap();
        assert_eq!(row("Enter open the page") - row("Sign in for") + 1, 14);
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        assert_eq!(terminal.get_cursor_position().unwrap().x, 18);
    }

    #[test]
    fn a_long_address_pasted_scrolls_to_its_cursor() {
        let mut app = sample_app();
        let page = Prompt::Page {
            url: "https://idp".into(),
            after: String::new(),
        };
        signing_in(&mut app, page, None);
        let long = format!("https://x/{}END", "c".repeat(300));
        app.sign_in.as_mut().unwrap().pasted = tui_input::Input::default().with_value(long);
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        assert_eq!(terminal.get_cursor_position().unwrap().x, 119);
        let screen = draw(&mut app);
        assert!(screen.contains("cccEND"), "{screen}");
        assert!(!screen.contains("Not yet"), "{screen}");
    }

    #[test]
    fn the_device_popup_shows_the_code_and_no_line_to_paste_on() {
        let mut app = sample_app();
        let device = Prompt::Device {
            url: "https://idp/device".into(),
            code: "AB-12".into(),
        };
        signing_in(&mut app, device, None);
        let screen = draw(&mut app);
        assert!(screen.contains("https://idp/device"), "{screen}");
        assert!(screen.contains("Type this code there: AB-12"), "{screen}");
        assert!(!screen.contains("Address:"), "{screen}");
    }

    #[test]
    fn render_draws_each_open_popup() {
        let setters: [fn(&mut App); 10] = [
            |a| {
                a.history_list = Some(crate::app::HistoryList {
                    key: crate::history::HistoryKey {
                        folders: vec![],
                        name: "List users".into(),
                    },
                    entries: vec![crate::history::entry(
                        HttpMethod::GET,
                        &ApiResponse {
                            stream: None,
                            messages: None,
                            status_code: 200,
                            headers: vec![],
                            body: "{}".into(),
                            duration_ms: 5,
                            url: "https://example.test/users".into(),
                            raw: None,
                        },
                        0,
                    )],
                    selected: 0,
                })
            },
            |a| a.env_popup_open = true,
            |a| a.rename_popup_open = true,
            |a| a.new_env_popup_open = true,
            |a| a.env_var_popup_open = true,
            |a| a.import_popup_open = true,
            |a| a.cookie_popup_open = true,
            |a| {
                a.globals = std::collections::BTreeMap::from([("token".into(), "t-1".into())]);
                a.globals_view = Some(crate::globals::GlobalsView::default());
            },
            |a| {
                a.zoom_editor_open = true;
                a.focus = Focus::BodyEditor;
            },
            |a| {
                a.pending_delete = Some(PendingDelete {
                    id: "r1".into(),
                    what: "request \"List users\"".into(),
                })
            },
        ];
        let base = draw(&mut sample_app());
        for open in setters {
            let mut app = sample_app();
            open(&mut app);
            assert_ne!(draw(&mut app), base, "a popup should change the screen");
        }
    }

    #[test]
    fn the_zoomed_params_editor_shows_its_lines() {
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = sample_app();
        app.focus = Focus::ParamsEditor;
        app.params_input = tui_textarea::TextArea::from(["page=2"]);
        app.zoom_editor_open = true;

        terminal
            .draw(|f| render_zoomed_editor(f, &mut app))
            .unwrap();

        assert!(app.zoom_editor_open);
        let screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(screen.contains("Params [ZEN MODE]"), "{screen}");
        assert!(screen.contains("page=2"), "{screen}");
    }

    #[test]
    fn test_render_zoomed_editor_headers() {
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();

        let root = Collection {
            id: "root".to_string(),
            name: "Root".to_string(),
            description: None,
            items: Vec::new(),
        };
        let mut app = App::new(root, Vec::new());
        app.focus = Focus::HeadersEditor;
        app.zoom_editor_open = true;

        terminal
            .draw(|f| {
                render_zoomed_editor(f, &mut app);
            })
            .unwrap();

        assert!(app.zoom_editor_open);
        let buf = terminal.backend().buffer();
        let corner = buf
            .content()
            .iter()
            .find(|cell| cell.symbol() == "┌")
            .expect("the editor's box is drawn");
        assert_eq!(corner.fg, app.theme.editor);
    }

    #[test]
    fn test_render_zoomed_editor_body() {
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();

        let root = Collection {
            id: "root".to_string(),
            name: "Root".to_string(),
            description: None,
            items: Vec::new(),
        };
        let mut app = App::new(root, Vec::new());
        app.focus = Focus::BodyEditor;
        app.zoom_editor_open = true;

        terminal
            .draw(|f| {
                render_zoomed_editor(f, &mut app);
            })
            .unwrap();

        assert!(app.zoom_editor_open);
    }

    #[test]
    fn test_render_zoomed_editor_other_focus_closes_zoom() {
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();

        let root = Collection {
            id: "root".to_string(),
            name: "Root".to_string(),
            description: None,
            items: Vec::new(),
        };
        let mut app = App::new(root, Vec::new());
        app.focus = Focus::Sidebar;
        app.zoom_editor_open = true;

        terminal
            .draw(|f| {
                render_zoomed_editor(f, &mut app);
            })
            .unwrap();

        assert!(!app.zoom_editor_open);
    }

    fn environment(name: &str, accept_invalid_certs: bool) -> Environment {
        Environment {
            client_certificate: None,
            structured: Default::default(),
            auth: Default::default(),
            id: format!("e-{name}"),
            name: name.to_string(),
            variables: vec![],
            accept_invalid_certs,
        }
    }

    #[test]
    fn the_status_bar_says_what_the_environment_does_to_tls_then_the_message() {
        let dev = environment("Dev", true);
        let presenting = Environment {
            client_certificate: Some(crate::client_cert::ClientCertificate {
                certificate: "/w/http/certs/me.crt".into(),
                key: None,
                passphrase: None,
            }),
            ..environment("Prod", false)
        };
        let both = Environment {
            accept_invalid_certs: true,
            ..presenting.clone()
        };
        let cases = [
            (None, "", ""),
            (None, "ready", "ready"),
            (Some(&dev), "", "🔓 certificate checks off (Dev)"),
            (
                Some(&dev),
                "ready",
                "🔓 certificate checks off (Dev) │ ready",
            ),
            (Some(&presenting), "", "🪪 client certificate me.crt"),
            (
                Some(&both),
                "ready",
                "🔓 certificate checks off (Prod) │ 🪪 client certificate me.crt │ ready",
            ),
        ];
        for (env, message, want) in cases {
            assert_eq!(status_text(env, message), want, "{message:?}");
        }
    }

    #[test]
    fn the_env_list_marks_environments_with_certificate_checks_off() {
        assert_eq!(env_list_label(&environment("Prod", false)), "Prod");
        assert_eq!(
            env_list_label(&environment("Dev", true)),
            "Dev 🔓 certificate checks off"
        );
        let presenting = Environment {
            client_certificate: Some(crate::client_cert::ClientCertificate {
                certificate: "me.pem".into(),
                key: None,
                passphrase: None,
            }),
            ..environment("Prod", true)
        };
        assert_eq!(
            env_list_label(&presenting),
            "Prod 🔓 certificate checks off 🪪 client certificate"
        );
    }

    #[test]
    fn the_auth_popup_shows_the_kind_its_fields_and_hides_a_password() {
        use crate::app::{AuthForm, fields};
        let form = |target, kind: auth::Kind, values: &[&str], configs: &[&str]| {
            let values: Vec<String> = values.iter().map(|v| v.to_string()).collect();
            Some(AuthForm {
                target,
                kind,
                fields: fields(kind, &values),
                row: 2,
                configs: configs.iter().map(|c| c.to_string()).collect(),
            })
        };
        let mut app = sample_app();
        app.auth_form = form(
            AuthTarget::Request,
            auth::Kind::Basic,
            &["ada", "s3cret"],
            &[],
        );
        let screen = draw(&mut app);
        assert!(screen.contains(" Auth for this request "), "{screen}");
        assert!(screen.contains("◀ Basic ▶"), "{screen}");
        assert!(screen.contains("User            ada"), "{screen}");
        assert!(screen.contains("Password        ••••••"), "{screen}");
        assert!(!screen.contains("s3cret"), "{screen}");

        let folder = AuthTarget::Folder {
            id: "f1".into(),
            name: "Admin".into(),
        };
        app.auth_form = form(
            folder.clone(),
            auth::Kind::OAuth2,
            &["api"],
            &["api", "other"],
        );
        let screen = draw(&mut app);
        assert!(
            screen.contains(" Auth for every request in \"Admin\" "),
            "{screen}"
        );
        assert!(screen.contains("Configs: api, other"), "{screen}");
        app.auth_form = form(folder, auth::Kind::OAuth2, &[""], &[]);
        assert!(draw(&mut app).contains("Configs: none in the active environment (Security.Auth)"));
    }

    #[test]
    fn the_focus_colour_marks_the_focused_pane_the_selected_row_and_environment() {
        let mut app = sample_app();
        let focus = Color::Rgb(1, 2, 3);
        app.theme.focus = focus;
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        let mut drawn = |app: &mut App| {
            terminal.draw(|f| render(f, app)).unwrap();
            terminal.backend().buffer().clone()
        };
        let marked_boxes = |buf: &ratatui::buffer::Buffer| {
            let area = buf.area;
            (0..area.height)
                .flat_map(|y| (0..area.width).map(move |x| (x, y)))
                .filter(|&at| buf[at].symbol() == "┌" && buf[at].fg == focus)
                .collect::<Vec<_>>()
        };

        app.focus = Focus::Sidebar;
        let buf = drawn(&mut app);
        assert_eq!(marked_boxes(&buf), [(0, 0)]);
        assert_eq!(buf[(1, 1)].fg, focus, "the selected row");
        assert_ne!(buf[(1, 2)].fg, focus, "the row below it");

        app.focus = Focus::UrlBar;
        let boxes = marked_boxes(&drawn(&mut app));
        assert_eq!(boxes.len(), 1);
        assert_ne!(boxes, [(0, 0)]);

        app.env_popup_open = true;
        app.env_popup_selected_idx = 0;
        let buf = drawn(&mut app);
        let chosen = buf
            .content()
            .iter()
            .any(|cell| cell.fg == focus && cell.modifier.contains(Modifier::REVERSED));
        assert!(chosen, "the selected environment");
    }

    #[test]
    fn the_auth_popup_marks_the_row_with_the_cursor_and_puts_the_cursor_in_its_field() {
        use crate::app::{AuthForm, fields};
        let mut app = sample_app();
        let values = vec!["ada".to_string(), "pw".to_string()];
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        for row in 0..3 {
            app.auth_form = Some(AuthForm {
                target: AuthTarget::Request,
                kind: auth::Kind::Basic,
                fields: fields(auth::Kind::Basic, &values),
                row,
                configs: vec![],
            });
            terminal.draw(|f| render(f, &mut app)).unwrap();
            let buf = terminal.backend().buffer().clone();
            // The popup is 64 wide and 6 high, centred: its first text row is 18, column 29.
            let (left, top) = ((120 - 64) / 2 + 1, (40 - 6) / 2 + 1);
            let yellow: Vec<u16> = (0..3)
                .filter(|r| buf[(left, top + r)].fg == Color::Yellow)
                .collect();
            assert_eq!(yellow, [row as u16], "row {row}");
            let cursor = terminal.get_cursor_position().unwrap();
            match row {
                0 => {}
                _ => assert_eq!(
                    (cursor.x, cursor.y),
                    (left + 16 + values[row - 1].len() as u16, top + row as u16),
                    "row {row}"
                ),
            }
        }
    }

    /// The status bar's text and background, as drawn. It runs along the bottom of the main
    /// panel, right of the sidebar, so the background is read at the screen's right edge.
    fn status_bar_as_drawn(app: &mut App) -> (String, Color) {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| render(f, app)).unwrap();
        let buffer = terminal.backend().buffer();
        let text: String = (0..80).map(|x| buffer[(x, 23)].symbol()).collect();
        (text.trim().to_string(), buffer[(79, 23)].bg)
    }

    #[test]
    fn the_status_bar_warns_in_red_while_the_active_environment_skips_checks() {
        let mut app = sample_app();
        app.environments = vec![environment("Dev", true), environment("Prod", false)];
        app.status_message = Some("ready".to_string());

        app.active_env_idx = Some(0);
        let (text, bg) = status_bar_as_drawn(&mut app);
        assert!(
            text.contains("certificate checks off (Dev) │ ready"),
            "{text}"
        );
        assert_eq!(bg, Color::Red);

        for active in [Some(1), None] {
            app.active_env_idx = active;
            let (text, bg) = status_bar_as_drawn(&mut app);
            assert!(
                text.ends_with("┘ready") && !text.contains("certificate"),
                "{text}"
            );
            assert_eq!(bg, Color::Blue);
        }
    }

    #[test]
    fn a_long_status_message_wraps_onto_more_rows_up_to_a_limit() {
        let mut app = sample_app();
        app.status_message = Some("short".to_string());
        assert!(
            draw(&mut app)
                .lines()
                .last()
                .unwrap()
                .trim_end()
                .ends_with("short")
        );

        let long = format!("❌ Request failed: {} the end", "cause ".repeat(30));
        app.status_message = Some(long);
        let screen = draw(&mut app);
        assert!(screen.contains("the end"), "the whole message is shown");
        let width = 90; // the main panel: 75% of the test screen's 120 columns
        let bar = status_bar(&app);
        assert_eq!(status_rows(&bar, width), 3);
        assert_eq!(status_rows(&status_bar(&sample_app()), width), 1);

        app.status_message = Some("word ".repeat(200));
        assert_eq!(status_rows(&status_bar(&app), width), MAX_STATUS_ROWS);
    }

    #[test]
    fn the_response_pane_shows_its_keys_only_when_focused() {
        let mut app = sample_app();
        app.focus = Focus::Response;
        assert!(draw(&mut app).contains("j/k scroll | t tree"));
        app.focus = Focus::Sidebar;
        assert!(!draw(&mut app).contains("j/k scroll | t tree"));
    }
}
