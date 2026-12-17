//! Command display: newline markers, truncation, and bash highlighting.

use crate::ui::Screen;

/// Bash reserved words and a few builtins that shape a command line.
const KEYWORDS: &[&str] = &[
    "if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done", "case", "esac",
    "in", "function", "select", "time", "sudo", "export", "local", "source", "eval", "exec",
];

/// Show embedded newlines as ↵ and blank out other control characters,
/// so a multi-line command fits on one row.
pub fn display_command(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if ch == '\r' || ch == '\n' {
                '↵'
            } else if ch.is_control() {
                ' '
            } else {
                ch
            }
        })
        .collect()
}

/// Character ranges (start, end) in `chars` to draw in the accent style:
/// keywords, $variables and ${...}, and the operators | || && ; > >> < 2>&1.
fn accent_spans(chars: &[char]) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let n = chars.len();
    let mut i = 0;
    let word_char = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    while i < n {
        let c = chars[i];
        if c == '$' {
            let start = i;
            i += 1;
            if i < n && chars[i] == '{' {
                while i < n && chars[i] != '}' {
                    i += 1;
                }
                i = (i + 1).min(n);
            } else if i < n && (chars[i] == '?' || chars[i] == '$' || chars[i] == '!' || chars[i] == '#' || chars[i] == '@' || chars[i] == '*') {
                i += 1;
            } else {
                while i < n && (chars[i].is_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
            }
            if i - start > 1 {
                spans.push((start, i));
            }
            continue;
        }
        if c == '|' || c == '&' || c == ';' || c == '>' || c == '<' {
            let start = i;
            while i < n && matches!(chars[i], '|' | '&' | ';' | '>' | '<') {
                i += 1;
            }
            spans.push((start, i));
            continue;
        }
        if word_char(c) && (i == 0 || !word_char(chars[i - 1])) {
            let start = i;
            while i < n && word_char(chars[i]) {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            if KEYWORDS.contains(&word.as_str()) {
                spans.push((start, i));
            }
            continue;
        }
        i += 1;
    }
    spans
}

/// Draw a command in exactly `width` columns: truncated with … if too long,
/// padded with spaces if short, with keywords in the accent style.
pub fn draw_command(
    scr: &mut Screen,
    row: i32,
    col: i32,
    width: i32,
    text: &str,
    base: &str,
    accent: &str,
) {
    if width <= 0 {
        return;
    }
    let mut chars: Vec<char> = display_command(text).chars().collect();
    if chars.len() as i32 > width {
        chars.truncate((width - 1) as usize);
        chars.push('…');
    }

    let mut pos = 0;
    let mut c = col;
    for (start, end) in accent_spans(&chars) {
        if start > pos {
            let part: String = chars[pos..start].iter().collect();
            scr.at(row, c, &part, base);
            c += (start - pos) as i32;
        }
        let part: String = chars[start..end].iter().collect();
        scr.at(row, c, &part, accent);
        c += (end - start) as i32;
        pos = end;
    }
    if pos < chars.len() {
        let part: String = chars[pos..].iter().collect();
        scr.at(row, c, &part, base);
        c += (chars.len() - pos) as i32;
    }

    let drawn = c - col;
    if drawn < width {
        scr.at(row, c, &" ".repeat((width - drawn) as usize), base);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spans(text: &str) -> Vec<String> {
        let chars: Vec<char> = text.chars().collect();
        accent_spans(&chars)
            .into_iter()
            .map(|(a, b)| chars[a..b].iter().collect())
            .collect()
    }

    #[test]
    fn keywords_variables_and_operators() {
        assert_eq!(
            spans("for f in $HOME/*; do echo \"${f}\" | wc -l; done"),
            ["for", "in", "$HOME", ";", "do", "${f}", "|", ";", "done"]
        );
        assert_eq!(spans("make 2>&1 >> log && echo $?"), [">&", ">>", "&&", "$?"]);
    }

    #[test]
    fn keywords_inside_words_are_plain() {
        assert_eq!(spans("git done-branch fifo"), Vec::<String>::new());
    }
}
