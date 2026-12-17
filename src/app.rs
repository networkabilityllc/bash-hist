//! The interactive browser: history list, details, search, and run/edit dialogs.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};
use rusqlite::Connection;

use crate::db::{self, CommandRow, Run, Scope};
use crate::highlight;
use crate::input::{self, Button, Input, Key, Mouse, MouseKind};
use crate::ui::{
    self, DLG_BORDER, DLG_DIM, DLG_HOT, DLG_TEXT, DLG_TITLE, FIELD, FIELD_KEY, SCROLL,
    SCROLL_THUMB, Screen, WIN_BORDER, WIN_DIM, WIN_ERR, WIN_KEY, WIN_SEL, WIN_TEXT, WIN_TITLE,
};

/// Two left clicks on the same spot within this time count as a double-click.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

/// What the user picked, handed back to the shell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Put the command on the prompt and run it.
    Run(String),
    /// Put the command on the prompt for editing; don't run it.
    Insert(String),
}

/// The three views of history, cycled with F.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Filter {
    ThisHost,
    ThisDirectory,
    AllHosts,
}

impl Filter {
    fn next(self) -> Filter {
        match self {
            Filter::ThisHost => Filter::ThisDirectory,
            Filter::ThisDirectory => Filter::AllHosts,
            Filter::AllHosts => Filter::ThisHost,
        }
    }
}

/// Everything the history browser needs to draw itself.
pub struct BrowseState {
    query: String,
    filter: Filter,
    show_host: bool,
    rows: Vec<CommandRow>,
    selected: usize,
    top: usize,
}

/// A key, or a mouse event that didn't land on a clickable region.
enum Event {
    Key(Key),
    Mouse(Mouse),
}

/// What the user chose in the Run Command dialog.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RunChoice {
    Run,
    Edit,
    Insert,
}

/// Position and size of the browser window: (top, left, height, width).
fn browse_geometry(scr: &Screen) -> (i32, i32, i32, i32) {
    (3, 3, scr.height - 5, scr.width - 6)
}

/// The browser's date column: local time, or a note for undated imports.
fn row_time(row: &CommandRow) -> String {
    if row.last_source == db::UNDATED {
        "no date (import)".to_string()
    } else {
        local_time(&row.last_started)
    }
}

/// The details list's time column.
fn run_time(run: &Run) -> String {
    if run.source == db::UNDATED {
        "no date (imported)".to_string()
    } else {
        local_time_secs(&run.started_at)
    }
}

/// "2026-12-16 22:38" in local time, from a stored UTC stamp.
fn local_time(stamp: &str) -> String {
    DateTime::parse_from_rfc3339(stamp)
        .map(|t| t.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|_| stamp.to_string())
}

/// Same, with seconds, for the details list.
fn local_time_secs(stamp: &str) -> String {
    DateTime::parse_from_rfc3339(stamp)
        .map(|t| t.with_timezone(&Local).format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|_| stamp.to_string())
}

/// How long a run took: "0s", "42s", "3m05s", "2h04m", or "-" if unknown.
fn duration(run: &Run) -> String {
    let (Some(finished), Ok(started)) = (
        run.finished_at
            .as_deref()
            .and_then(|f| DateTime::parse_from_rfc3339(f).ok()),
        DateTime::parse_from_rfc3339(&run.started_at),
    ) else {
        return "-".to_string();
    };
    let secs = (finished - started).num_seconds().max(0);
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m{:02}s", secs / 60, secs % 60),
        _ => format!("{}h{:02}m", secs / 3600, (secs % 3600) / 60),
    }
}

/// Apply a mouse event to the browser. Returns a key for actions:
/// Enter for a double-click on a row, D for a right-click.
fn browse_mouse(
    st: &mut BrowseState,
    mouse: Mouse,
    geometry: (i32, i32, i32, i32),
    page: usize,
) -> Option<Key> {
    let (t, l, _, w) = geometry;
    let total = st.rows.len();
    match mouse.kind {
        MouseKind::WheelUp => st.selected = st.selected.saturating_sub(3),
        MouseKind::WheelDown => st.selected += 3,
        MouseKind::Press | MouseKind::Double => {
            let last_row = t + page as i32;
            let has_scrollbar = total > page && page >= 3;
            let on_scrollbar =
                has_scrollbar && mouse.col == l + w - 1 && mouse.row > t && mouse.row <= last_row;
            if on_scrollbar {
                if mouse.button == Button::Left {
                    if mouse.row == t + 1 {
                        st.selected = st.selected.saturating_sub(1);
                    } else if mouse.row == last_row {
                        st.selected += 1;
                    } else {
                        let track = page - 2;
                        let fraction = st.selected as f64 / (total - 1).max(1) as f64;
                        let thumb = t + 2 + (fraction * (track - 1) as f64).round() as i32;
                        if mouse.row < thumb {
                            st.selected = st.selected.saturating_sub(page);
                        } else if mouse.row > thumb {
                            st.selected += page;
                        }
                    }
                }
            } else if mouse.row > t
                && mouse.row <= last_row
                && mouse.col > l
                && mouse.col < l + w - 1
            {
                let idx = st.top + (mouse.row - t - 1) as usize;
                if idx < total {
                    st.selected = idx;
                    if mouse.button == Button::Right {
                        return Some(Key::Char('d'));
                    }
                    if mouse.kind == MouseKind::Double && mouse.button == Button::Left {
                        return Some(Key::Enter);
                    }
                }
            }
        }
    }
    None
}

pub struct App {
    conn: Connection,
    host_id: i64,
    host_label: String,
    cwd: String,
    status: String,
    last_size: Option<(i32, i32)>,
    last_click: Option<(Instant, i32, i32)>,
    quit: bool,
    outcome: Option<Outcome>,
    /// The bash history file to delete lines from, if known.
    histfile: Option<PathBuf>,
    /// Commands deleted this time, for the shell to remove from its memory.
    deleted: Vec<String>,
}

impl App {
    pub fn new(
        conn: Connection,
        host_id: i64,
        host_label: String,
        cwd: String,
        histfile: Option<PathBuf>,
    ) -> App {
        App {
            conn,
            host_id,
            host_label,
            cwd,
            status: String::new(),
            last_size: None,
            last_click: None,
            quit: false,
            outcome: None,
            histfile,
            deleted: Vec::new(),
        }
    }

    /// Enter full-screen mode, browse until the user picks a command or exits,
    /// and return what was picked plus the commands that were deleted.
    pub fn run(mut self, query: String) -> db::Result<(Option<Outcome>, Vec<String>)> {
        {
            let _terminal = ui::Terminal::enter()?;
            self.browse(query)?;
        }
        Ok((self.outcome, self.deleted))
    }

    /// Start a new frame, clearing the screen first if its size changed.
    fn frame(&mut self) -> Screen {
        let mut scr = Screen::new();
        if self.last_size != Some((scr.width, scr.height)) {
            scr.clear();
            self.last_size = Some((scr.width, scr.height));
        }
        scr
    }

    /// Turn a second quick left click on the same spot into a Double.
    fn classify_click(&mut self, mouse: Mouse) -> Mouse {
        let now = Instant::now();
        let (mouse, last) = classify(mouse, self.last_click, now);
        self.last_click = last;
        mouse
    }

    /// Block for a key or mouse event. Returns None when the screen needs
    /// redrawing (resize or clock tick). Left clicks on buttons and status-bar
    /// hints come back as the key they stand for. Ctrl+C anywhere quits.
    fn wait_event(&mut self) -> db::Result<Option<Event>> {
        let clock = ui::clock();
        loop {
            match input::read(Duration::from_millis(500))? {
                Input::Key(Key::CtrlC) => {
                    self.quit = true;
                    return Ok(Some(Event::Key(Key::Esc)));
                }
                Input::Key(key) => return Ok(Some(Event::Key(key))),
                Input::Mouse(mouse) => {
                    let mouse = self.classify_click(mouse);
                    let clicked = matches!(mouse.kind, MouseKind::Press | MouseKind::Double);
                    if clicked
                        && mouse.button == Button::Left
                        && let Some(key) = ui::hit(mouse.row, mouse.col)
                    {
                        self.last_click = None;
                        return Ok(Some(Event::Key(key)));
                    }
                    return Ok(Some(Event::Mouse(mouse)));
                }
                Input::Resize => return Ok(None),
                Input::Timeout => {
                    if ui::clock() != clock {
                        return Ok(None);
                    }
                }
            }
        }
    }

    /// Like wait_event, but only keys (including clicked regions) come back.
    fn wait_key(&mut self) -> db::Result<Option<Key>> {
        loop {
            match self.wait_event()? {
                None => return Ok(None),
                Some(Event::Key(key)) => return Ok(Some(key)),
                Some(Event::Mouse(_)) => continue,
            }
        }
    }

    fn scope(&self, filter: Filter) -> Scope {
        match filter {
            Filter::ThisHost => Scope::Host(self.host_id),
            Filter::ThisDirectory => Scope::Directory(self.host_id, self.cwd.clone()),
            Filter::AllHosts => Scope::All,
        }
    }

    fn filter_label(&self, filter: Filter) -> String {
        match filter {
            Filter::ThisHost => self.host_label.clone(),
            Filter::ThisDirectory => format!("{} · {}", self.host_label, self.cwd),
            Filter::AllHosts => "All hosts".to_string(),
        }
    }

    fn reload(&self, st: &mut BrowseState) -> db::Result<()> {
        st.rows = db::visible_commands(&self.conn, &st.query, &self.scope(st.filter))?;
        st.show_host = st.filter == Filter::AllHosts && db::host_count(&self.conn)? > 1;
        Ok(())
    }

    // ── dialogs ──

    /// One-line text entry. Returns the text on Enter, None on Esc.
    fn input_dialog(
        &mut self,
        title: &str,
        label: &str,
        initial: &str,
        under: &BrowseState,
    ) -> db::Result<Option<String>> {
        let mut value = initial.to_string();
        loop {
            if self.quit {
                return Ok(None);
            }
            let mut scr = self.frame();
            self.draw_browse(&mut scr, under);
            scr.modal();
            let mut cursor = None;
            if !scr.blocked {
                let w = (scr.width - 8).min(60);
                let h = 8;
                let (top, left) = ui::centered(&scr, h, w);
                ui::draw_box(&mut scr, top, left, h, w, DLG_BORDER, title, DLG_TITLE);
                scr.at(top + 2, left + 3, label, DLG_TEXT);

                // Show the end of the text if it is wider than the field.
                let field = (w - 6).max(1) as usize;
                let chars: Vec<char> = value.chars().collect();
                let keep = field - 1;
                let shown: String = chars[chars.len().saturating_sub(keep)..].iter().collect();
                scr.at(top + 3, left + 3, &format!("{:<field$}", shown), FIELD);

                ui::draw_buttons(
                    &mut scr,
                    top + 5,
                    left,
                    w,
                    &["OK", "Cancel"],
                    &[Key::Enter, Key::Esc],
                    0,
                );
                ui::status_bar(&mut scr, "~Enter~ Accept  ~Esc~ Cancel  ~Backspace~ Erase");
                cursor = Some((top + 3, left + 3 + shown.chars().count() as i32));
            }
            scr.flush(cursor)?;
            match self.wait_key()? {
                Some(Key::Enter) => return Ok(Some(value)),
                Some(Key::Esc) => return Ok(None),
                Some(Key::Backspace) => {
                    value.pop();
                }
                Some(Key::Char(ch)) if !ch.is_control() => value.push(ch),
                _ => {}
            }
        }
    }

    /// Show the full command and ask what to do with it.
    fn confirm_run(&mut self, command: &str, under: &BrowseState) -> db::Result<Option<RunChoice>> {
        const ACTIONS: [Option<RunChoice>; 4] = [
            Some(RunChoice::Run),
            Some(RunChoice::Edit),
            Some(RunChoice::Insert),
            None,
        ];
        let mut focus = 0;
        let mut scroll = 0usize;
        loop {
            if self.quit {
                return Ok(None);
            }
            let mut scr = self.frame();
            self.draw_browse(&mut scr, under);
            scr.modal();
            let mut page = 1usize;
            let mut total = 0usize;
            // Running is only allowed while the full preview is on screen.
            let visible = !scr.blocked;
            if visible {
                let w = (scr.width - 8).min(78);
                let inner = (w - 6).max(1) as usize;
                let lines = preview_lines(command, inner);
                total = lines.len();
                page = ((scr.height - 13).max(1) as usize).min(total.max(1));
                scroll = scroll.min(total.saturating_sub(page));
                let scrolling = total > page;

                let h = page as i32 + 7 + i32::from(scrolling);
                let (top, left) = ui::centered(&scr, h, w);
                ui::draw_box(
                    &mut scr,
                    top,
                    left,
                    h,
                    w,
                    DLG_BORDER,
                    "Run Command",
                    DLG_TITLE,
                );
                scr.at(top + 2, left + 3, "Run this command in bash?", DLG_TEXT);
                for i in 0..page {
                    let line = lines.get(scroll + i).map(String::as_str).unwrap_or("");
                    highlight::draw_command(
                        &mut scr,
                        top + 3 + i as i32,
                        left + 3,
                        inner as i32,
                        line,
                        FIELD,
                        FIELD_KEY,
                    );
                }
                if scrolling {
                    let note = format!(
                        "Lines {}-{} of {}  ·  ↑↓ PgUp PgDn to see the rest",
                        scroll + 1,
                        scroll + page,
                        total
                    );
                    let note: String = note.chars().take(inner).collect();
                    scr.at(top + 3 + page as i32, left + 3, &note, DLG_HOT);
                }
                ui::draw_buttons(
                    &mut scr,
                    top + h - 3,
                    left,
                    w,
                    &["~R~un", "~E~dit", "~I~nsert", "Cancel"],
                    &[Key::Char('r'), Key::Char('e'), Key::Char('i'), Key::Esc],
                    focus,
                );
                ui::status_bar(
                    &mut scr,
                    "~←→~ Choose  ~Enter~ Confirm  ~R~ Run  ~E~ Edit  ~I~ Insert at prompt  ~Esc~ Cancel",
                );
            }
            scr.flush(None)?;
            let Some(event) = self.wait_event()? else {
                continue;
            };
            let key = match event {
                Event::Key(key) => key,
                Event::Mouse(mouse) => {
                    match mouse.kind {
                        MouseKind::WheelUp => scroll = scroll.saturating_sub(3),
                        MouseKind::WheelDown => scroll += 3,
                        _ => {}
                    }
                    continue;
                }
            };
            if !visible && key != Key::Esc {
                continue;
            }
            match key {
                Key::Up => scroll = scroll.saturating_sub(1),
                Key::Down => scroll += 1,
                Key::PageUp => scroll = scroll.saturating_sub(page),
                Key::PageDown => scroll += page,
                Key::Home => scroll = 0,
                Key::End => scroll = total,
                Key::Left => focus = (focus + ACTIONS.len() - 1) % ACTIONS.len(),
                Key::Right | Key::Tab => focus = (focus + 1) % ACTIONS.len(),
                Key::Enter => return Ok(ACTIONS[focus]),
                Key::Char('r' | 'R') => return Ok(Some(RunChoice::Run)),
                Key::Char('e' | 'E') => return Ok(Some(RunChoice::Edit)),
                Key::Char('i' | 'I') => return Ok(Some(RunChoice::Insert)),
                Key::Esc => return Ok(None),
                _ => {}
            }
        }
    }

    /// Multi-line, cursor-aware editor for one command. Enter runs, Esc cancels.
    fn edit_dialog(&mut self, initial: &str, under: &BrowseState) -> db::Result<Option<String>> {
        let mut value: Vec<char> = initial.chars().collect();
        let mut cur = value.len();
        let mut first = 0;
        let mut inner = 72;

        loop {
            if self.quit {
                return Ok(None);
            }
            let mut scr = self.frame();
            self.draw_browse(&mut scr, under);
            scr.modal();
            let mut cursor = None;
            let mut area: Option<(i32, i32, usize)> = None;
            if !scr.blocked {
                let w = (scr.width - 8).min(78);
                inner = (w - 6).max(1) as usize;
                let rows = (scr.height - 14).clamp(1, 6) as usize;

                // Hard-wrap by character so the cursor maps straight onto (row, col).
                let mut lines: Vec<String> = Vec::new();
                let mut start = 0;
                while start <= value.len() {
                    let end = (start + inner).min(value.len());
                    lines.push(value[start..end].iter().collect());
                    start += inner;
                }
                let (crow, ccol) = (cur / inner, cur % inner);
                if crow < first {
                    first = crow;
                } else if crow >= first + rows {
                    first = crow + 1 - rows;
                }
                first = first.min(lines.len().saturating_sub(rows));

                let h = rows as i32 + 7;
                let (top, left) = ui::centered(&scr, h, w);
                ui::draw_box(
                    &mut scr,
                    top,
                    left,
                    h,
                    w,
                    DLG_BORDER,
                    "Edit Command",
                    DLG_TITLE,
                );
                scr.at(
                    top + 2,
                    left + 3,
                    "Edit the command, then press Enter to run it:",
                    DLG_TEXT,
                );
                for i in 0..rows {
                    let line = lines.get(first + i).map(String::as_str).unwrap_or("");
                    highlight::draw_command(
                        &mut scr,
                        top + 3 + i as i32,
                        left + 3,
                        inner as i32,
                        line,
                        FIELD,
                        FIELD_KEY,
                    );
                }
                if first > 0 {
                    scr.at(top + 3, left + 3 + inner as i32, "▲", DLG_TEXT);
                }
                if first + rows < lines.len() {
                    scr.at(
                        top + 2 + rows as i32,
                        left + 3 + inner as i32,
                        "▼",
                        DLG_TEXT,
                    );
                }
                ui::draw_buttons(
                    &mut scr,
                    top + h - 3,
                    left,
                    w,
                    &["Run", "Cancel"],
                    &[Key::Enter, Key::Esc],
                    0,
                );
                ui::status_bar(
                    &mut scr,
                    "~←→~ Move  ~Ctrl+←→~ Word  ~Home~/~End~ Start/End  ~Del~ Delete  ~Enter~ Run  ~Esc~ Cancel",
                );
                cursor = Some((top + 3 + (crow - first) as i32, left + 3 + ccol as i32));
                area = Some((top + 3, left + 3, rows));
            }
            scr.flush(cursor)?;

            let Some(event) = self.wait_event()? else {
                continue;
            };
            let key = match event {
                Event::Key(key) => key,
                Event::Mouse(mouse) => {
                    if let Some((row0, col0, rows)) = area {
                        let inside = mouse.row >= row0
                            && mouse.row < row0 + rows as i32
                            && mouse.col >= col0
                            && mouse.col < col0 + inner as i32;
                        match mouse.kind {
                            MouseKind::Press | MouseKind::Double
                                if inside && mouse.button == Button::Left =>
                            {
                                let line = first + (mouse.row - row0) as usize;
                                let offset = line * inner + (mouse.col - col0) as usize;
                                cur = offset.min(value.len());
                            }
                            MouseKind::WheelUp => {
                                if cur >= inner {
                                    cur -= inner;
                                }
                            }
                            MouseKind::WheelDown => cur = (cur + inner).min(value.len()),
                            _ => {}
                        }
                    }
                    continue;
                }
            };
            match key {
                Key::Enter => return Ok(Some(value.iter().collect())),
                Key::Esc => return Ok(None),
                Key::Left => cur = cur.saturating_sub(1),
                Key::Right => cur = (cur + 1).min(value.len()),
                Key::Up => {
                    if cur >= inner {
                        cur -= inner;
                    }
                }
                Key::Down => cur = (cur + inner).min(value.len()),
                Key::Home => cur = 0,
                Key::End => cur = value.len(),
                Key::WordLeft => {
                    while cur > 0 && value[cur - 1].is_whitespace() {
                        cur -= 1;
                    }
                    while cur > 0 && !value[cur - 1].is_whitespace() {
                        cur -= 1;
                    }
                }
                Key::WordRight => {
                    while cur < value.len() && !value[cur].is_whitespace() {
                        cur += 1;
                    }
                    while cur < value.len() && value[cur].is_whitespace() {
                        cur += 1;
                    }
                }
                Key::Backspace => {
                    if cur > 0 {
                        value.remove(cur - 1);
                        cur -= 1;
                    }
                }
                Key::Delete => {
                    if cur < value.len() {
                        value.remove(cur);
                    }
                }
                Key::Char(ch) if !ch.is_control() => {
                    value.insert(cur, ch);
                    cur += 1;
                }
                _ => {}
            }
        }
    }

    /// Ask before deleting a command everywhere. Cancel has the focus, so a
    /// stray Enter does nothing.
    fn confirm_delete(&mut self, command: &str, under: &BrowseState) -> db::Result<bool> {
        let runs = db::command_runs(&self.conn, command)?;
        let file = self
            .histfile
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "(no history file)".to_string());
        let mut focus = 1;
        loop {
            if self.quit {
                return Ok(false);
            }
            let mut scr = self.frame();
            self.draw_browse(&mut scr, under);
            scr.modal();
            let visible = !scr.blocked;
            if visible {
                let w = (scr.width - 8).min(78);
                let inner = (w - 6).max(1) as usize;
                let mut lines = preview_lines(command, inner);
                let shown = ((scr.height - 18).max(1) as usize).min(lines.len());
                let cut = lines.len() > shown;
                lines.truncate(shown);
                let text = [
                    format!(
                        "Removes {} run{} from the bash-hist database",
                        ui::thousands(runs),
                        if runs == 1 { "" } else { "s" }
                    ),
                    format!("and every matching line from {file},"),
                    "and from this shell's memory. This can't be undone.".to_string(),
                    "Other open shells keep their own copy until they close.".to_string(),
                ];
                let h = shown as i32 + text.len() as i32 + 9 + i32::from(cut);
                let (top, left) = ui::centered(&scr, h, w);
                ui::draw_box(
                    &mut scr,
                    top,
                    left,
                    h,
                    w,
                    DLG_BORDER,
                    "Delete Command",
                    DLG_TITLE,
                );
                scr.at(top + 2, left + 3, "Delete this command everywhere?", DLG_TEXT);
                let mut y = top + 3;
                for line in &lines {
                    highlight::draw_command(&mut scr, y, left + 3, inner as i32, line, FIELD, FIELD_KEY);
                    y += 1;
                }
                if cut {
                    scr.at(y, left + 3, "…", DLG_DIM);
                    y += 1;
                }
                y += 1;
                for (i, line) in text.iter().enumerate() {
                    let line: String = line.chars().take(inner).collect();
                    let style = if i == 2 { DLG_HOT } else { DLG_TEXT };
                    scr.at(y, left + 3, &line, style);
                    y += 1;
                }
                ui::draw_buttons(
                    &mut scr,
                    top + h - 3,
                    left,
                    w,
                    &["~D~elete", "Cancel"],
                    &[Key::Char('d'), Key::Esc],
                    focus,
                );
                ui::status_bar(&mut scr, "~←→~ Choose  ~Enter~ Confirm  ~D~ Delete  ~Esc~ Cancel");
            }
            scr.flush(None)?;
            let Some(key) = self.wait_key()? else {
                continue;
            };
            if !visible && key != Key::Esc {
                continue;
            }
            match key {
                Key::Left | Key::Right | Key::Tab => focus = 1 - focus,
                Key::Enter => return Ok(focus == 0),
                Key::Char('d' | 'D') => return Ok(true),
                Key::Esc | Key::Char('c' | 'C') => return Ok(false),
                _ => {}
            }
        }
    }

    /// Delete a command from the database and the history file, and remember
    /// it for the shell. Returns the status-bar text.
    fn delete_everywhere(&mut self, command: &str) -> db::Result<String> {
        let runs = db::delete_command(&self.conn, command)?;
        let lines = match &self.histfile {
            Some(path) => match db::remove_from_history_file(path, command) {
                Ok(n) => n.to_string(),
                Err(e) => format!("history file not changed ({e})"),
            },
            None => "no history file".to_string(),
        };
        self.deleted.push(command.to_string());
        Ok(format!("Deleted: {runs} runs, {lines} history-file lines"))
    }

    /// Every run of one command: when, how long, exit code, host, directory.
    fn details_dialog(&mut self, row: &CommandRow, under: &BrowseState) -> db::Result<()> {
        let runs = db::runs_of(&self.conn, &row.command, &self.scope(under.filter))?;
        let failures = runs
            .iter()
            .filter(|run| run.exit_code.is_some_and(|code| code != 0))
            .count();
        let dated: Vec<&Run> = runs.iter().filter(|run| run.source != db::UNDATED).collect();
        let first = dated
            .last()
            .map(|run| local_time(&run.started_at))
            .unwrap_or_else(|| "no date".to_string());
        let last = dated
            .first()
            .map(|run| local_time(&run.started_at))
            .unwrap_or_else(|| "no date".to_string());
        let mut scroll = 0usize;
        loop {
            if self.quit {
                return Ok(());
            }
            let mut scr = self.frame();
            self.draw_browse(&mut scr, under);
            scr.modal();
            let mut page = 1usize;
            if !scr.blocked {
                let w = (scr.width - 8).min(110);
                let inner = (w - 6).max(1);
                page = ((scr.height - 14).max(1) as usize).min(runs.len().max(1));
                scroll = scroll.min(runs.len().saturating_sub(page));
                let h = page as i32 + 10;
                let (top, left) = ui::centered(&scr, h, w);
                ui::draw_box(
                    &mut scr,
                    top,
                    left,
                    h,
                    w,
                    DLG_BORDER,
                    "Command History",
                    DLG_TITLE,
                );
                highlight::draw_command(
                    &mut scr,
                    top + 2,
                    left + 3,
                    inner,
                    &row.command,
                    FIELD,
                    FIELD_KEY,
                );
                let summary = format!(
                    "Run {} time{}  ·  {} failed  ·  first {}  ·  last {}",
                    ui::thousands(runs.len() as i64),
                    if runs.len() == 1 { "" } else { "s" },
                    failures,
                    first,
                    last
                );
                let summary: String = summary.chars().take(inner as usize).collect();
                scr.at(top + 3, left + 3, &summary, DLG_TEXT);

                let header = format!(
                    "{:<19}  {:>6}  {:>4}  {:<14}  {}",
                    "Started", "Took", "Exit", "Host", "Directory"
                );
                let header: String = header.chars().take(inner as usize).collect();
                scr.at(top + 5, left + 3, &header, DLG_DIM);

                for i in 0..page {
                    let Some(run) = runs.get(scroll + i) else {
                        break;
                    };
                    let y = top + 6 + i as i32;
                    let exit = run
                        .exit_code
                        .map(|code| code.to_string())
                        .unwrap_or_else(|| "-".to_string());
                    let host: String = run.hostname.chars().take(14).collect();
                    let line = format!(
                        "{:<19}  {:>6}  {:>4}  {:<14}  {}",
                        run_time(run),
                        duration(run),
                        exit,
                        host,
                        run.cwd.as_deref().unwrap_or("-")
                    );
                    let line: String = line.chars().take(inner as usize).collect();
                    let failed = run.exit_code.is_some_and(|code| code != 0);
                    scr.at(y, left + 3, &line, if failed { DLG_HOT } else { DLG_TEXT });
                }
                if runs.len() > page {
                    let note = format!(
                        "Runs {}-{} of {}  ·  ↑↓ PgUp PgDn to see the rest",
                        scroll + 1,
                        scroll + page,
                        runs.len()
                    );
                    scr.at(top + 6 + page as i32, left + 3, &note, DLG_DIM);
                }
                ui::draw_buttons(&mut scr, top + h - 3, left, w, &["~O~K"], &[Key::Enter], 0);
                ui::status_bar(&mut scr, "~↑↓~ Scroll  ~Enter~ Close  ~Esc~ Close");
            }
            scr.flush(None)?;
            let Some(event) = self.wait_event()? else {
                continue;
            };
            let key = match event {
                Event::Key(key) => key,
                Event::Mouse(mouse) => {
                    match mouse.kind {
                        MouseKind::WheelUp => scroll = scroll.saturating_sub(3),
                        MouseKind::WheelDown => scroll += 3,
                        _ => {}
                    }
                    continue;
                }
            };
            match key {
                Key::Up => scroll = scroll.saturating_sub(1),
                Key::Down => scroll += 1,
                Key::PageUp => scroll = scroll.saturating_sub(page),
                Key::PageDown => scroll += page,
                Key::Home => scroll = 0,
                Key::End => scroll = runs.len(),
                Key::Enter | Key::Esc | Key::Char('o' | 'O' | 'd' | 'D' | ' ') => return Ok(()),
                _ => {}
            }
        }
    }

    // ── history browser ──

    fn draw_browse(&self, scr: &mut Screen, st: &BrowseState) {
        let back = if st.query.is_empty() {
            "Exit"
        } else {
            "Clear search"
        };
        let hints = format!(
            "~↑↓~ Move  ~/~ Search  ~Enter~ Run  ~E~ Edit  ~D~ Dates  ~F~ Filter  ~Del~ Delete  ~Esc~ {back}"
        );
        ui::desktop(scr, &hints, &self.status);
        if scr.blocked {
            return;
        }

        let (t, l, h, w) = browse_geometry(scr);
        let mut title = self.filter_label(st.filter);
        if !st.query.is_empty() {
            title = format!("{} · Search: {}", title, st.query);
        }
        ui::draw_box(scr, t, l, h, w, WIN_BORDER, &title, WIN_TITLE);

        let page = (h - 2).max(0) as usize;
        let total = st.rows.len();
        // Columns: number │ last run │ runs │ host │ ✗ command
        let num_w = total.max(1).to_string().len() as i32;
        let show_date = w >= 70;
        let date_w = if show_date { 16 } else { 0 };
        let runs_w = st
            .rows
            .iter()
            .map(|row| row.runs.to_string().len())
            .max()
            .unwrap_or(1)
            .max(4) as i32;
        let host_w = if st.show_host {
            st.rows
                .iter()
                .map(|row| row.hostname.chars().count())
                .max()
                .unwrap_or(0)
                .min(15) as i32
        } else {
            0
        };
        let mut text_col = l + 1 + num_w + 4;
        if show_date {
            text_col += date_w + 3;
        }
        text_col += runs_w + 3;
        if host_w > 0 {
            text_col += host_w + 3;
        }
        let mark_col = text_col;
        text_col += 2;
        let text_w = w - (text_col - l) - 2;

        for i in 0..page {
            let y = t + 1 + i as i32;
            let idx = st.top + i;
            if idx >= total {
                continue;
            }
            let row = &st.rows[idx];
            let sel = idx == st.selected;
            let dim = if sel { WIN_SEL } else { WIN_DIM };
            let text = if sel { WIN_SEL } else { WIN_TEXT };
            let key = if sel { WIN_SEL } else { WIN_KEY };
            let err = if sel { WIN_SEL } else { WIN_ERR };

            let mut col = l + 1;
            let mut cell = format!(" {:>nw$} │ ", idx + 1, nw = num_w as usize);
            if show_date {
                cell.push_str(&format!("{} │ ", row_time(row)));
            }
            cell.push_str(&format!("{:>rw$} │ ", row.runs, rw = runs_w as usize));
            if host_w > 0 {
                let name: String = row.hostname.chars().take(host_w as usize).collect();
                cell.push_str(&format!("{:<hw$} │ ", name, hw = host_w as usize));
            }
            scr.at(y, col, &cell, dim);
            col = mark_col;
            let failed = row.last_exit.is_some_and(|code| code != 0);
            scr.at(y, col, if failed { "✗ " } else { "  " }, err);
            highlight::draw_command(scr, y, text_col, text_w, &row.command, text, key);
            scr.at(y, text_col + text_w, " ", text);
        }

        if total == 0 {
            let message = if st.query.is_empty() {
                "No history recorded here yet."
            } else {
                "No matching commands."
            };
            let len = message.chars().count() as i32;
            scr.at(t + page as i32 / 2, l + (w - len) / 2, message, WIN_TEXT);
        }

        // Scrollbar on the right-hand border, Turbo Vision style.
        if total > page && page >= 3 {
            let col = l + w - 1;
            let track = page - 2;
            scr.at(t + 1, col, "▲", SCROLL);
            scr.at(t + page as i32, col, "▼", SCROLL);
            for r in 0..track {
                scr.at(t + 2 + r as i32, col, "▒", SCROLL);
            }
            let fraction = st.selected as f64 / (total - 1).max(1) as f64;
            let thumb = (fraction * (track - 1) as f64).round() as i32;
            scr.at(t + 2 + thumb, col, "█", SCROLL_THUMB);
        }

        if total > 0 {
            let counter = format!(
                " {} of {} ",
                ui::thousands(st.selected as i64 + 1),
                ui::thousands(total as i64)
            );
            scr.at(t + h - 1, l + 2, &counter, WIN_BORDER);
        }
    }

    fn browse(&mut self, query: String) -> db::Result<()> {
        let mut st = BrowseState {
            query,
            filter: Filter::ThisHost,
            show_host: false,
            rows: Vec::new(),
            selected: 0,
            top: 0,
        };
        self.reload(&mut st)?;
        // A prompt prefill that matches nothing would just show an empty
        // list; fall back to everything.
        if st.rows.is_empty() && !st.query.is_empty() {
            st.query.clear();
            self.reload(&mut st)?;
        }

        loop {
            if self.quit {
                return Ok(());
            }
            let mut scr = self.frame();

            let geometry = browse_geometry(&scr);
            let page = (geometry.2 - 2).max(1) as usize;
            let last = st.rows.len().saturating_sub(1);
            st.selected = st.selected.min(last);
            if st.selected < st.top {
                st.top = st.selected;
            } else if st.selected >= st.top + page {
                st.top = st.selected + 1 - page;
            }
            st.top = st.top.min(st.rows.len().saturating_sub(page));

            self.draw_browse(&mut scr, &st);
            scr.flush(None)?;

            let Some(event) = self.wait_event()? else {
                continue;
            };
            let key = match event {
                Event::Key(key) => key,
                Event::Mouse(mouse) => match browse_mouse(&mut st, mouse, geometry, page) {
                    Some(key) => key,
                    None => continue,
                },
            };
            match key {
                Key::Up => st.selected = st.selected.saturating_sub(1),
                Key::Down => st.selected += 1,
                Key::PageUp => st.selected = st.selected.saturating_sub(page),
                Key::PageDown => st.selected += page,
                Key::Home => st.selected = 0,
                Key::End => st.selected = last,
                Key::Esc => {
                    if st.query.is_empty() || self.quit {
                        return Ok(());
                    }
                    st.query.clear();
                    self.reload(&mut st)?;
                    st.selected = 0;
                }
                Key::Char('/' | 's' | 'S') => {
                    let current = st.query.clone();
                    if let Some(query) = self.input_dialog(
                        "Search",
                        "Find commands containing (all words):",
                        &current,
                        &st,
                    )? {
                        st.query = query;
                        self.reload(&mut st)?;
                        st.selected = 0;
                    }
                }
                Key::Char('f' | 'F') => {
                    st.filter = st.filter.next();
                    self.reload(&mut st)?;
                    st.selected = 0;
                    self.status = format!("Showing: {}", self.filter_label(st.filter));
                }
                Key::Delete if !st.rows.is_empty() => {
                    let command = st.rows[st.selected].command.clone();
                    if self.confirm_delete(&command, &st)? {
                        self.status = self.delete_everywhere(&command)?;
                        self.reload(&mut st)?;
                    }
                }
                Key::Char('d' | 'D') if !st.rows.is_empty() => {
                    let row = st.rows[st.selected].clone();
                    self.details_dialog(&row, &st)?;
                }
                Key::Enter | Key::Char('e' | 'E' | 'i' | 'I') if !st.rows.is_empty() => {
                    let command = st.rows[st.selected].command.clone();
                    let choice = match key {
                        Key::Enter => self.confirm_run(&command, &st)?,
                        Key::Char('e' | 'E') => Some(RunChoice::Edit),
                        _ => Some(RunChoice::Insert),
                    };
                    match choice {
                        Some(RunChoice::Run) => {
                            self.outcome = Some(Outcome::Run(command));
                            return Ok(());
                        }
                        Some(RunChoice::Insert) => {
                            self.outcome = Some(Outcome::Insert(command));
                            return Ok(());
                        }
                        Some(RunChoice::Edit) => {
                            if let Some(edited) = self.edit_dialog(&command, &st)?
                                && !edited.trim().is_empty()
                            {
                                self.outcome = Some(Outcome::Run(edited));
                                return Ok(());
                            }
                        }
                        None => {}
                    }
                }
                _ => {}
            }
        }
    }
}

/// A command wrapped to `width` columns for the Run preview. Nothing is
/// dropped, so the preview can always be scrolled to the end.
fn preview_lines(command: &str, width: usize) -> Vec<String> {
    let options =
        textwrap::Options::new(width.max(1)).word_splitter(textwrap::WordSplitter::NoHyphenation);
    let mut lines = Vec::new();
    for part in command.split('\n') {
        let part = part.replace('\t', "    ");
        let wrapped = textwrap::wrap(&part, &options);
        if wrapped.is_empty() {
            lines.push(String::new());
        } else {
            lines.extend(wrapped.into_iter().map(|piece| piece.into_owned()));
        }
    }
    lines
}

/// Decide whether a mouse event completes a double-click.
fn classify(
    mouse: Mouse,
    last: Option<(Instant, i32, i32)>,
    now: Instant,
) -> (Mouse, Option<(Instant, i32, i32)>) {
    if mouse.kind != MouseKind::Press || mouse.button != Button::Left {
        return (mouse, last);
    }
    if let Some((when, row, col)) = last {
        let quick = now.duration_since(when) <= DOUBLE_CLICK;
        if quick && row == mouse.row && (col - mouse.col).abs() <= 1 {
            let double = Mouse {
                kind: MouseKind::Double,
                ..mouse
            };
            return (double, None);
        }
    }
    (mouse, Some((now, mouse.row, mouse.col)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_with(started: &str, finished: Option<&str>) -> Run {
        Run {
            id: 1,
            command: "x".to_string(),
            started_at: started.to_string(),
            finished_at: finished.map(str::to_string),
            exit_code: Some(0),
            cwd: None,
            session: None,
            source: "shell".to_string(),
            hostname: "h".to_string(),
        }
    }

    #[test]
    fn durations() {
        let d = |f: &str| duration(&run_with("2026-01-01T00:00:00Z", Some(f)));
        assert_eq!(d("2026-01-01T00:00:00Z"), "0s");
        assert_eq!(d("2026-01-01T00:00:42Z"), "42s");
        assert_eq!(d("2026-01-01T00:03:05Z"), "3m05s");
        assert_eq!(d("2026-01-01T02:04:00Z"), "2h04m");
        assert_eq!(duration(&run_with("2026-01-01T00:00:00Z", None)), "-");
    }

    #[test]
    fn filter_cycles_through_all_three() {
        let f = Filter::ThisHost;
        assert_eq!(f.next(), Filter::ThisDirectory);
        assert_eq!(f.next().next(), Filter::AllHosts);
        assert_eq!(f.next().next().next(), Filter::ThisHost);
    }

    #[test]
    fn preview_keeps_every_line() {
        let lines = preview_lines("for i in 1 2; do\n\techo $i\ndone", 40);
        assert_eq!(lines, ["for i in 1 2; do", "    echo $i", "done"]);
    }

    #[test]
    fn right_click_opens_details() {
        let mut st = BrowseState {
            query: String::new(),
            filter: Filter::ThisHost,
            show_host: false,
            rows: (0..5)
                .map(|i| CommandRow {
                    command: format!("cmd {i}"),
                    last_started: "2026-01-01T00:00:00Z".to_string(),
                    runs: 1,
                    last_exit: Some(0),
                    hostname: "h".to_string(),
                    last_source: "shell".to_string(),
                })
                .collect(),
            selected: 0,
            top: 0,
        };
        let click = Mouse {
            kind: MouseKind::Press,
            row: 6,
            col: 10,
            button: Button::Right,
        };
        assert_eq!(
            browse_mouse(&mut st, click, (3, 3, 20, 80), 18),
            Some(Key::Char('d'))
        );
        assert_eq!(st.selected, 2);
    }
}
