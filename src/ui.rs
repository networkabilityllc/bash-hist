//! Terminal drawing: colours, the frame buffer, clickable regions, and box-drawing helpers.

// Several colours and helpers are not used yet; they will be as the UI is ported.
#![allow(dead_code)]

use std::io::{self, Write};
use std::sync::{Mutex, OnceLock};

use crossterm::cursor::{Hide, Show};
use crossterm::event::{DisableMouseCapture, EnableMouseCapture};
use crossterm::execute;
use crossterm::terminal::{
    self, Clear, ClearType, DisableLineWrap, EnableLineWrap, EnterAlternateScreen,
    LeaveAlternateScreen,
};

use crate::input::Key;

pub const RESET: &str = "\x1b[0m";

/// Build an SGR colour sequence at compile time, like sgr() in the Python version.
macro_rules! sgr {
    ($fg:literal, $bg:literal) => {
        concat!("\x1b[0;", $fg, ";", $bg, "m")
    };
}

// Classic 16-colour palette, in the spirit of mid-80s DOS menu shells.
pub const MENUBAR: &str = sgr!(30, 47);
pub const MENUBAR_HOT: &str = sgr!(31, 47);
pub const DESKTOP: &str = sgr!(94, 44);
pub const SHADOW: &str = sgr!(37, 40);
pub const WIN_BORDER: &str = sgr!(97, 44);
pub const WIN_TITLE: &str = sgr!(93, 44);
pub const WIN_TEXT: &str = sgr!(37, 44);
pub const WIN_DIM: &str = sgr!(36, 44);
pub const WIN_KEY: &str = sgr!(93, 44);
pub const WIN_SEL: &str = sgr!(30, 46);
pub const WIN_ERR: &str = sgr!(91, 44);
pub const SCROLL: &str = sgr!(36, 44);
pub const SCROLL_THUMB: &str = sgr!(96, 44);
pub const DLG_BORDER: &str = sgr!(30, 47);
pub const DLG_TITLE: &str = sgr!(30, 47);
pub const DLG_TEXT: &str = sgr!(30, 47);
pub const DLG_HOT: &str = sgr!(31, 47);
pub const DLG_BANNER: &str = sgr!(34, 47);
pub const DLG_DIM: &str = sgr!(90, 47);
pub const MENU_SEL: &str = sgr!(30, 42);
pub const MENU_SEL_HOT: &str = sgr!(93, 42);
pub const BTN: &str = sgr!(30, 42);
pub const BTN_FOCUS: &str = sgr!(97, 42);
pub const BTN_HOT: &str = sgr!(93, 42);
pub const BTN_SHADOW: &str = sgr!(30, 47);
pub const FIELD: &str = sgr!(97, 44);
pub const FIELD_KEY: &str = sgr!(93, 44);

pub const MIN_WIDTH: i32 = 50;
pub const MIN_HEIGHT: i32 = 16;

/// Environment variable that picks the colour mode: "16" for the terminal's
/// own 16-colour palette, "truecolor" for exact RGB.
pub const COLOR_ENV: &str = "BASH_HIST_COLORS";

/// The IBM CGA/EGA text-mode palette, indexed like ANSI colours 0-15.
const CGA: [(u8, u8, u8); 16] = [
    (0x00, 0x00, 0x00), // black
    (0xAA, 0x00, 0x00), // red
    (0x00, 0xAA, 0x00), // green
    (0xAA, 0x55, 0x00), // brown
    (0x00, 0x00, 0xAA), // blue
    (0xAA, 0x00, 0xAA), // magenta
    (0x00, 0xAA, 0xAA), // cyan
    (0xAA, 0xAA, 0xAA), // light grey
    (0x55, 0x55, 0x55), // dark grey
    (0xFF, 0x55, 0x55), // light red
    (0x55, 0xFF, 0x55), // light green
    (0xFF, 0xFF, 0x55), // yellow
    (0x55, 0x55, 0xFF), // light blue
    (0xFF, 0x55, 0xFF), // light magenta
    (0x55, 0xFF, 0xFF), // light cyan
    (0xFF, 0xFF, 0xFF), // white
];

/// Whether to send exact RGB colours instead of palette numbers.
///
/// Palette numbers look however the terminal's theme says (a "blue" that is
/// light periwinkle washes the whole screen out), so RGB is the default.
/// Terminals known not to handle it, and COLOR_ENV=16, get palette numbers.
fn truecolor() -> bool {
    static TRUECOLOR: OnceLock<bool> = OnceLock::new();
    *TRUECOLOR.get_or_init(|| {
        let var = |name: &str| std::env::var(name).unwrap_or_default();
        decide_truecolor(
            &var(COLOR_ENV).to_lowercase(),
            &var("TERM"),
            !var("STY").is_empty(),
            !var("TMUX").is_empty(),
        )
    })
}

/// `in_screen`: running inside GNU screen (it sets STY in every session).
/// `in_tmux`: running inside tmux (it sets TMUX).
fn decide_truecolor(setting: &str, term: &str, in_screen: bool, in_tmux: bool) -> bool {
    match setting {
        "16" | "ansi" | "palette" => false,
        "truecolor" | "24bit" | "rgb" => true,
        _ => {
            // GNU screen before 5.0, and 5.x without "truecolor on", reads
            // the parts of an RGB colour code as separate codes, one of
            // which resets all colours. TERM=screen* without TMUX is screen
            // too (STY can be lost when changing user).
            let screen = in_screen || (term.starts_with("screen") && !in_tmux);
            !screen
                && !matches!(
                    term,
                    "linux" | "dumb" | "vt100" | "vt102" | "vt220" | "ansi" | "cons25"
                )
        }
    }
}

/// ANSI colour code (30-37, 90-97 foreground; 40-47, 100-107 background)
/// to a CGA palette index and whether it is a background.
fn ansi_index(code: u16) -> Option<(usize, bool)> {
    match code {
        30..=37 => Some(((code - 30) as usize, false)),
        90..=97 => Some(((code - 90 + 8) as usize, false)),
        40..=47 => Some(((code - 40) as usize, true)),
        100..=107 => Some(((code - 100 + 8) as usize, true)),
        _ => None,
    }
}

/// Rewrite an SGR sequence such as "\x1b[0;97;44m" with exact CGA RGB values.
/// Anything it doesn't recognise is passed through unchanged.
fn to_truecolor(style: &str) -> String {
    let Some(body) = style.strip_prefix("\x1b[").and_then(|s| s.strip_suffix('m')) else {
        return style.to_string();
    };
    let mut parts = Vec::new();
    for part in body.split(';') {
        let Ok(code) = part.parse::<u16>() else {
            return style.to_string();
        };
        match ansi_index(code) {
            Some((index, background)) => {
                let (r, g, b) = CGA[index];
                let layer = if background { 48 } else { 38 };
                parts.push(format!("{layer};2;{r};{g};{b}"));
            }
            None => parts.push(part.to_string()),
        }
    }
    format!("\x1b[{}m", parts.join(";"))
}

/// The bytes to send for a style in the current colour mode.
fn render_style(style: &str) -> String {
    if truecolor() {
        to_truecolor(style)
    } else {
        style.to_string()
    }
}

/// One character position on screen: the character and an index into the
/// frame's style table.
#[derive(Clone, Copy)]
struct Cell {
    ch: char,
    style: u16,
}

/// What was last written to the terminal, so the next frame can send only changes.
struct Frame {
    width: i32,
    height: i32,
    cells: Vec<Cell>,
    styles: Vec<String>,
}

/// A clickable area: one row, from column `first` to `last`, standing for a key.
#[derive(Clone, Copy)]
struct Region {
    row: i32,
    first: i32,
    last: i32,
    key: Key,
}

/// The previous frame. None means the next flush must repaint everything.
static PREVIOUS: Mutex<Option<Frame>> = Mutex::new(None);

/// Clickable regions of the frame currently on screen.
static REGIONS: Mutex<Vec<Region>> = Mutex::new(Vec::new());

/// Force the next flush to repaint the whole screen, and forget old click targets.
fn forget_previous_frame() {
    let mut previous = PREVIOUS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *previous = None;
    let mut regions = REGIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    regions.clear();
}

/// The key a region list maps (row, col) to. Later regions win, so a dialog's
/// buttons take precedence over what is under it.
fn find_region(regions: &[Region], row: i32, col: i32) -> Option<Key> {
    regions
        .iter()
        .rev()
        .find(|region| region.row == row && region.first <= col && col <= region.last)
        .map(|region| region.key)
}

/// The key a left click at this 1-based position stands for, if any.
pub fn hit(row: i32, col: i32) -> Option<Key> {
    let regions = REGIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    find_region(&regions, row, col)
}

/// Enter full-screen raw mode with mouse reporting.
pub fn resume() -> io::Result<()> {
    forget_previous_frame();
    terminal::enable_raw_mode()?;
    execute!(
        io::stdout(),
        EnterAlternateScreen,
        DisableLineWrap,
        Hide,
        EnableMouseCapture,
        Clear(ClearType::All)
    )
}

/// Leave full-screen raw mode and give the normal console back.
pub fn suspend() -> io::Result<()> {
    forget_previous_frame();
    let mut stdout = io::stdout();
    stdout.write_all(RESET.as_bytes())?;
    execute!(
        stdout,
        DisableMouseCapture,
        Clear(ClearType::All),
        EnableLineWrap,
        Show,
        LeaveAlternateScreen
    )?;
    terminal::disable_raw_mode()
}

/// Puts the terminal into full-screen raw mode, and restores it when dropped.
///
/// Because restoring happens in Drop, the terminal is put back even if the
/// program returns early with an error or panics.
pub struct Terminal;

impl Terminal {
    pub fn enter() -> io::Result<Terminal> {
        resume()?;
        Ok(Terminal)
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = suspend();
    }
}

/// One frame of styled text, held as a grid of cells.
///
/// flush() compares the grid with the previous frame and writes only the
/// changed part of each row.
pub struct Screen {
    pub width: i32,
    pub height: i32,
    pub blocked: bool,
    cells: Vec<Cell>,
    styles: Vec<String>,
    regions: Vec<Region>,
    full: bool,
    raw: String,
}

impl Screen {
    pub fn new() -> Screen {
        let (width, height) = terminal::size().unwrap_or((100, 28));
        let (width, height) = (width as i32, height as i32);
        let blank = Cell { ch: ' ', style: 0 };
        Screen {
            width,
            height,
            blocked: false,
            cells: vec![blank; (width.max(0) * height.max(0)) as usize],
            styles: vec![RESET.to_string()],
            regions: Vec::new(),
            full: false,
            raw: String::new(),
        }
    }

    /// Repaint the whole terminal with this frame (used after a resize).
    pub fn clear(&mut self) {
        self.full = true;
    }

    /// Make `width` columns from (row, col) click as `key`.
    pub fn region(&mut self, row: i32, col: i32, width: i32, key: Key) {
        if !self.blocked && width > 0 {
            self.regions.push(Region {
                row,
                first: col,
                last: col + width - 1,
                key,
            });
        }
    }

    /// A dialog is about to be drawn: nothing underneath it may be clicked.
    pub fn modal(&mut self) {
        self.regions.clear();
    }

    /// Forget the clickable regions on one row (used when redrawing the status bar).
    pub fn clear_row_regions(&mut self, row: i32) {
        self.regions.retain(|region| region.row != row);
    }

    fn style_index(&mut self, style: &str) -> u16 {
        if let Some(index) = self.styles.iter().position(|known| known == style) {
            return index as u16;
        }
        self.styles.push(style.to_string());
        (self.styles.len() - 1) as u16
    }

    /// Draw text at a 1-based row and column, clipped to the screen edges.
    pub fn at(&mut self, row: i32, col: i32, text: &str, style: &str) {
        if self.blocked || row < 1 || row > self.height {
            return;
        }
        let mut col = col;
        let mut skip = 0;
        if col < 1 {
            skip = (1 - col) as usize;
            col = 1;
        }
        let room = (self.width - col + 1).max(0) as usize;
        if room == 0 {
            return;
        }
        let style = self.style_index(style);
        let start = ((row - 1) * self.width + (col - 1)) as usize;
        for (offset, ch) in text.chars().skip(skip).take(room).enumerate() {
            self.cells[start + offset] = Cell { ch, style };
        }
    }

    /// Write the frame. With a cursor position, show the cursor there; otherwise hide it.
    ///
    /// Only rows that differ from the previous frame are sent, and of those only
    /// the span from the first to the last changed cell. The output is also
    /// wrapped in synchronized-output markers (DEC mode 2026), so terminals that
    /// support them render the frame in one go; others ignore the markers.
    pub fn flush(self, cursor: Option<(i32, i32)>) -> io::Result<()> {
        let mut previous = PREVIOUS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut out = String::with_capacity(4096);
        out.push_str("\x1b[?2026h");

        if self.blocked {
            out.push_str(&self.raw);
            *previous = None;
        } else {
            let width = self.width.max(0) as usize;
            let height = self.height.max(0) as usize;
            let reuse = !self.full
                && previous
                    .as_ref()
                    .map(|frame| frame.width == self.width && frame.height == self.height)
                    .unwrap_or(false);
            if !reuse {
                out.push_str(RESET);
                out.push_str("\x1b[2J");
            }

            if width > 0 {
                for row in 0..height {
                    let line = &self.cells[row * width..(row + 1) * width];
                    let (first, last) = match (reuse, previous.as_ref()) {
                        (true, Some(frame)) => {
                            let old = &frame.cells[row * width..(row + 1) * width];
                            let same = |i: usize| {
                                line[i].ch == old[i].ch
                                    && self.styles[line[i].style as usize]
                                        == frame.styles[old[i].style as usize]
                            };
                            match (0..width).find(|&i| !same(i)) {
                                None => continue,
                                Some(first) => {
                                    let last =
                                        (0..width).rev().find(|&i| !same(i)).unwrap_or(first);
                                    (first, last)
                                }
                            }
                        }
                        _ => (0, width - 1),
                    };

                    out.push_str(&format!("\x1b[{};{}H", row + 1, first + 1));
                    let mut current: Option<u16> = None;
                    for cell in &line[first..=last] {
                        if current != Some(cell.style) {
                            out.push_str(&render_style(&self.styles[cell.style as usize]));
                            current = Some(cell.style);
                        }
                        out.push(cell.ch);
                    }
                }
            }
            out.push_str(RESET);
        }

        match cursor {
            Some((row, col)) if !self.blocked => {
                out.push_str(&format!("\x1b[{};{}H\x1b[?25h", row, col));
            }
            _ => out.push_str("\x1b[?25l"),
        }
        out.push_str("\x1b[?2026l");

        let mut stdout = io::stdout().lock();
        stdout.write_all(out.as_bytes())?;
        stdout.flush()?;

        let blocked = self.blocked;
        {
            let mut regions = REGIONS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *regions = if blocked { Vec::new() } else { self.regions };
        }
        if !blocked {
            *previous = Some(Frame {
                width: self.width,
                height: self.height,
                cells: self.cells,
                styles: self.styles,
            });
        }
        Ok(())
    }
}

pub fn clock() -> String {
    chrono::Local::now().format("%H:%M").to_string()
}

/// Format a number with thousands separators: 4538 -> "4,538".
pub fn thousands(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    if n < 0 { format!("-{}", out) } else { out }
}

/// Visible width of hotkey markup, ignoring the ~ markers.
pub fn plain_len(markup: &str) -> i32 {
    markup.chars().filter(|&ch| ch != '~').count() as i32
}

/// Draw text where ~X~ marks a hotkey highlight. Returns the visible width.
pub fn hot(scr: &mut Screen, row: i32, col: i32, markup: &str, normal: &str, accent: &str) -> i32 {
    let start = col;
    let mut col = col;
    for (i, part) in markup.split('~').enumerate() {
        if !part.is_empty() {
            let style = if i % 2 == 1 { accent } else { normal };
            scr.at(row, col, part, style);
            col += part.chars().count() as i32;
        }
    }
    col - start
}

/// The key a status-bar hint label stands for.
fn hint_key(name: &str) -> Option<Key> {
    let key = match name {
        "Enter" => Key::Enter,
        "Esc" => Key::Esc,
        "/" => Key::Char('/'),
        "Del" => Key::Delete,
        "Backspace" => Key::Backspace,
        "Home" => Key::Home,
        "End" => Key::End,
        "E" => Key::Char('e'),
        "C" => Key::Char('c'),
        "D" => Key::Char('d'),
        "F" => Key::Char('f'),
        "I" => Key::Char('i'),
        "R" => Key::Char('r'),
        "X" => Key::Char('x'),
        _ => return None,
    };
    Some(key)
}

/// Draw status-bar hints and make each "~Key~ Label" pair clickable. Returns the visible width.
pub fn hints(scr: &mut Screen, row: i32, col: i32, markup: &str) -> i32 {
    let width = hot(scr, row, col, markup, MENUBAR, MENUBAR_HOT);
    let parts: Vec<&str> = markup.split('~').collect();
    let mut pos = col;
    for (i, part) in parts.iter().enumerate() {
        if i % 2 == 1 {
            if let Some(key) = hint_key(part) {
                let label = parts
                    .get(i + 1)
                    .map(|next| next.split("  ").next().unwrap_or(""))
                    .unwrap_or("");
                let span = (part.chars().count() + label.chars().count()) as i32;
                scr.region(row, pos, span, key);
            }
        }
        pos += part.chars().count() as i32;
    }
    width
}

/// A double-line box with a drop shadow and an optional centred title.
pub fn draw_box(
    scr: &mut Screen,
    top: i32,
    left: i32,
    h: i32,
    w: i32,
    style: &str,
    title: &str,
    title_style: &str,
) {
    let inner = (w - 2).max(0) as usize;
    for row in top + 1..top + h + 1 {
        scr.at(row, left + w, "  ", SHADOW);
    }
    scr.at(top + h, left + 2, &" ".repeat(w.max(0) as usize), SHADOW);
    scr.at(top, left, &format!("╔{}╗", "═".repeat(inner)), style);
    let middle = format!("║{}║", " ".repeat(inner));
    for row in top + 1..top + h - 1 {
        scr.at(row, left, &middle, style);
    }
    scr.at(
        top + h - 1,
        left,
        &format!("╚{}╝", "═".repeat(inner)),
        style,
    );
    if !title.is_empty() {
        let label: String = format!(" {} ", title)
            .chars()
            .take(inner.saturating_sub(2))
            .collect();
        let len = label.chars().count() as i32;
        let title_style = if title_style.is_empty() {
            style
        } else {
            title_style
        };
        scr.at(top, left + (w - len) / 2, &label, title_style);
    }
}

/// A single-line divider across a box, joined to its double-line sides.
pub fn separator(scr: &mut Screen, row: i32, left: i32, w: i32, style: &str) {
    let inner = (w - 2).max(0) as usize;
    scr.at(row, left, &format!("╟{}╢", "─".repeat(inner)), style);
}

/// Top-left corner that centres an h×w box on the screen.
pub fn centered(scr: &Screen, h: i32, w: i32) -> (i32, i32) {
    let top = ((scr.height - h) / 2 + 1).max(2);
    let left = ((scr.width - w) / 2 + 1).max(1);
    (top, left)
}

/// A centred row of push-buttons with shadows. `keys[i]` is what clicking
/// button i does; `focus` is the highlighted one.
pub fn draw_buttons(
    scr: &mut Screen,
    row: i32,
    left: i32,
    w: i32,
    labels: &[&str],
    keys: &[Key],
    focus: usize,
) {
    let widths: Vec<i32> = labels.iter().map(|label| plain_len(label) + 3).collect();
    let total: i32 = widths.iter().sum::<i32>() + 2 * (labels.len() as i32 - 1);
    let mut col = left + (w - total) / 2;
    for (i, label) in labels.iter().enumerate() {
        let text = format!(" {} ", label);
        let width = plain_len(&text);
        let normal = if i == focus { BTN_FOCUS } else { BTN };
        hot(scr, row, col, &text, normal, BTN_HOT);
        scr.at(row, col + width, "▄", BTN_SHADOW);
        scr.at(row + 1, col + 1, &"▀".repeat(width as usize), BTN_SHADOW);
        if let Some(&key) = keys.get(i) {
            scr.region(row, col, width + 1, key);
        }
        col += widths[i] + 2;
    }
}

/// Menu bar, patterned desktop, and status bar with clickable key hints.
pub fn desktop(scr: &mut Screen, hint_markup: &str, status: &str) {
    if scr.width < MIN_WIDTH || scr.height < MIN_HEIGHT {
        scr.raw.push_str(&format!(
            "{}\x1b[2J\x1b[1;1HWindow too small - enlarge to at least {}x{}.",
            RESET, MIN_WIDTH, MIN_HEIGHT
        ));
        scr.blocked = true;
        return;
    }
    let (w, h) = (scr.width, scr.height);
    scr.at(1, 1, &" ".repeat(w as usize), MENUBAR);
    hot(
        scr,
        1,
        2,
        "~≡~  BASH-HIST  ·  Bash Command History",
        MENUBAR,
        MENUBAR_HOT,
    );
    scr.at(1, w - 6, &clock(), MENUBAR);
    let fill = "░".repeat(w as usize);
    for row in 2..h {
        scr.at(row, 1, &fill, DESKTOP);
    }
    scr.at(h, 1, &" ".repeat(w as usize), MENUBAR);
    let used = hints(scr, h, 2, hint_markup) + 2;
    let status_len = status.chars().count() as i32;
    if !status.is_empty() && used + status_len + 4 < w {
        scr.at(h, w - status_len - 1, status, MENUBAR);
    }
}

/// Replace the status-bar hints (used while a dialog is open).
pub fn status_bar(scr: &mut Screen, hint_markup: &str) {
    if scr.blocked {
        return;
    }
    let (w, h) = (scr.width, scr.height);
    scr.clear_row_regions(h);
    scr.at(h, 1, &" ".repeat(w as usize), MENUBAR);
    hints(scr, h, 2, hint_markup);
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thousands_separators() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(4538), "4,538");
        assert_eq!(thousands(1234567), "1,234,567");
        assert_eq!(thousands(-1200), "-1,200");
    }

    #[test]
    fn styles_become_cga_rgb() {
        assert_eq!(
            to_truecolor(sgr!(97, 44)),
            "\x1b[0;38;2;255;255;255;48;2;0;0;170m"
        );
        assert_eq!(
            to_truecolor(sgr!(36, 44)),
            "\x1b[0;38;2;0;170;170;48;2;0;0;170m"
        );
        assert_eq!(to_truecolor(RESET), "\x1b[0m");
        assert_eq!(to_truecolor("plain"), "plain");
    }

    #[test]
    fn colour_mode_choice() {
        assert!(decide_truecolor("", "xterm-256color", false, false));
        assert!(!decide_truecolor("", "linux", false, false));
        assert!(!decide_truecolor("16", "xterm-256color", false, false));
        assert!(decide_truecolor("truecolor", "linux", false, false));
    }

    #[test]
    fn gnu_screen_gets_the_palette() {
        // Inside screen: STY is set.
        assert!(!decide_truecolor("", "screen.xterm-256color", true, false));
        // STY lost (sudo), TERM still says screen.
        assert!(!decide_truecolor("", "screen", false, false));
        // tmux also uses TERM=screen*, and handles RGB.
        assert!(decide_truecolor("", "screen-256color", false, true));
        // tmux started from inside screen: screen is still underneath.
        assert!(!decide_truecolor("", "tmux-256color", true, true));
        // screen 5 with "truecolor on" can ask for RGB.
        assert!(decide_truecolor("truecolor", "screen", true, false));
    }

    #[test]
    fn plain_len_ignores_markers() {
        assert_eq!(plain_len("~R~un"), 3);
        assert_eq!(plain_len("E~x~it"), 4);
    }

    #[test]
    fn later_regions_win() {
        let regions = [
            Region {
                row: 5,
                first: 1,
                last: 20,
                key: Key::Char('b'),
            },
            Region {
                row: 5,
                first: 8,
                last: 12,
                key: Key::Enter,
            },
        ];
        assert_eq!(find_region(&regions, 5, 10), Some(Key::Enter));
        assert_eq!(find_region(&regions, 5, 3), Some(Key::Char('b')));
        assert_eq!(find_region(&regions, 6, 10), None);
    }

    #[test]
    fn hints_cover_key_and_label() {
        let mut scr = Screen {
            width: 80,
            height: 25,
            blocked: false,
            cells: vec![Cell { ch: ' ', style: 0 }; 80 * 25],
            styles: vec![RESET.to_string()],
            regions: Vec::new(),
            full: false,
            raw: String::new(),
        };
        hints(&mut scr, 25, 2, "~↑↓~ Move  ~Enter~ Run  ~Esc~ Menu");
        // "↑↓ Move  " occupies columns 2-10, so "Enter Run" starts at 11.
        assert_eq!(find_region(&scr.regions, 25, 11), Some(Key::Enter));
        assert_eq!(find_region(&scr.regions, 25, 19), Some(Key::Enter));
        assert_eq!(find_region(&scr.regions, 25, 2), None);
        assert_eq!(find_region(&scr.regions, 25, 22), Some(Key::Esc));
    }
}
