//! A text screen for a guest's serial port: the lines a serial console shows, with a cursor on the
//! last one. It understands what a line-based console prints (carriage return, line feed, backspace,
//! tab and the erase and cursor-in-line sequences of a VT100) and drops every other control and
//! escape sequence, so colours and full-screen programs show as plain text. The desktop's serial
//! terminal and `serial-send` both read guest output through it.
//!
//! craft-libs has no terminal parser at its current revision. This one is kept small on purpose: move
//! it there if a second app needs one, and replace it if BoxCraft ever needs full-screen programs.

/// Lines kept for scrolling back. Older ones are dropped.
pub const SCROLLBACK: usize = 2000;
/// Characters kept on one line. Longer lines are cut.
const WIDTH: usize = 1000;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Escape {
    /// Plain text.
    None,
    /// After ESC.
    Start,
    /// Inside `ESC [`, with the parameter bytes so far.
    Csi(String),
    /// Inside `ESC ]` (an operating system command), up to BEL or `ESC \`.
    Osc { escaped: bool },
    /// After an ESC that takes one more byte, such as a character set choice.
    Skip,
}

/// The guest's output as lines, and where the cursor stands on the last one.
#[derive(Clone, Debug)]
pub struct Screen {
    lines: std::collections::VecDeque<Vec<char>>,
    column: usize,
    escape: Escape,
    /// A UTF-8 character split between two reads.
    partial: Vec<u8>,
}

impl Default for Screen {
    fn default() -> Self {
        Self { lines: std::iter::once(Vec::new()).collect(), column: 0, escape: Escape::None, partial: Vec::new() }
    }
}

impl Screen {
    /// Interpret bytes as the guest wrote them.
    pub fn feed(&mut self, bytes: &[u8]) {
        let mut data = std::mem::take(&mut self.partial);
        data.extend_from_slice(bytes);
        let mut rest = &data[..];
        while !rest.is_empty() {
            match std::str::from_utf8(rest) {
                Ok(text) => {
                    text.chars().for_each(|c| self.put(c));
                    break;
                }
                Err(error) => {
                    let (good, bad) = rest.split_at(error.valid_up_to());
                    String::from_utf8_lossy(good).chars().for_each(|c| self.put(c));
                    match error.error_len() {
                        Some(len) => {
                            self.put(char::REPLACEMENT_CHARACTER);
                            rest = &bad[len..];
                        }
                        None => {
                            // The rest may be the start of a character the next read completes.
                            self.partial = bad.to_vec();
                            break;
                        }
                    }
                }
            }
        }
    }

    fn line(&mut self) -> &mut Vec<char> {
        if self.lines.is_empty() {
            self.lines.push_back(Vec::new());
        }
        let last = self.lines.len() - 1;
        &mut self.lines[last]
    }

    fn newline(&mut self) {
        self.lines.push_back(Vec::new());
        self.column = 0;
        while self.lines.len() > SCROLLBACK {
            self.lines.pop_front();
        }
    }

    fn put(&mut self, c: char) {
        match std::mem::replace(&mut self.escape, Escape::None) {
            Escape::None => self.plain(c),
            Escape::Start => {
                self.escape = match c {
                    '[' => Escape::Csi(String::new()),
                    ']' => Escape::Osc { escaped: false },
                    '(' | ')' | '*' | '+' | '#' | '%' => Escape::Skip,
                    _ => Escape::None,
                }
            }
            Escape::Skip => {}
            Escape::Osc { escaped } => {
                if !(c == '\u{7}' || escaped && c == '\\') {
                    self.escape = Escape::Osc { escaped: c == '\u{1b}' };
                }
            }
            Escape::Csi(mut params) => {
                if ('\u{40}'..='\u{7e}').contains(&c) {
                    self.csi(&params, c);
                } else {
                    // A sequence too long to be a real one is still read to its end, then dropped.
                    if params.len() < 32 {
                        params.push(c);
                    }
                    self.escape = Escape::Csi(params);
                }
            }
        }
    }

    fn plain(&mut self, c: char) {
        match c {
            '\r' => self.column = 0,
            // A serial console usually sends CR LF. A bare LF starts the next line at its start too.
            '\n' | '\u{b}' | '\u{c}' => self.newline(),
            '\u{8}' => self.column = self.column.saturating_sub(1),
            '\t' => self.column = ((self.column / 8 + 1) * 8).min(WIDTH - 1),
            '\u{1b}' => self.escape = Escape::Start,
            c if c.is_control() => {}
            c => {
                let column = self.column;
                if column >= WIDTH {
                    return;
                }
                let line = self.line();
                if line.len() <= column {
                    line.resize(column, ' ');
                    line.push(c);
                } else {
                    line[column] = c;
                }
                self.column += 1;
            }
        }
    }

    fn csi(&mut self, params: &str, end: char) {
        // A private sequence (`ESC [ ?`) sets a mode this screen does not have.
        if params.starts_with(['?', '>', '<', '=']) {
            return;
        }
        let first = params.split(';').next().and_then(|n| n.parse::<usize>().ok());
        let count = first.unwrap_or(1).max(1);
        let column = self.column;
        match end {
            'C' => self.column = column.saturating_add(count).min(WIDTH - 1),
            'D' => self.column = column.saturating_sub(count),
            'G' => self.column = (count - 1).min(WIDTH - 1),
            'K' => {
                let line = self.line();
                match first.unwrap_or(0) {
                    0 => line.truncate(column),
                    1 => line.iter_mut().take(column + 1).for_each(|c| *c = ' '),
                    _ => line.clear(),
                }
            }
            // Delete characters at the cursor, as a line editor does after a backspace.
            'P' => {
                let line = self.line();
                if column < line.len() {
                    let end = column.saturating_add(count).min(line.len());
                    line.drain(column..end);
                }
            }
            // Clearing the screen starts a fresh page and keeps what was there for scrolling back.
            'J' if first.unwrap_or(0) >= 2 => {
                if !self.line().is_empty() {
                    self.newline();
                }
            }
            'J' => self.line().truncate(column),
            // Colours, cursor moves between lines and everything else are dropped.
            _ => {}
        }
    }

    /// The text, one line per line, without a cursor.
    pub fn text(&self) -> String {
        let mut text = String::new();
        for (index, line) in self.lines.iter().enumerate() {
            if index > 0 {
                text.push('\n');
            }
            text.extend(line.iter());
        }
        text
    }

    /// The text with `cursor` drawn where the next character will go.
    pub fn text_with_cursor(&self, cursor: char) -> String {
        let mut text = self.text();
        let last = self.lines.back().map_or(0, Vec::len);
        let start = text.len() - self.lines.back().map_or(0, |line| line.iter().map(|c| c.len_utf8()).sum());
        if self.column >= last {
            text.extend(std::iter::repeat_n(' ', self.column - last));
            text.push(cursor);
        } else {
            let at = start + self.lines.back().map_or(0, |line| line[..self.column].iter().map(|c| c.len_utf8()).sum());
            let width = text[at..].chars().next().map_or(0, char::len_utf8);
            text.replace_range(at..at + width, &cursor.to_string());
        }
        text
    }

    /// How many lines there are, the one being written included.
    pub fn lines(&self) -> usize {
        self.lines.len()
    }
}

/// What the guest wrote, as the lines of a fresh screen. A line the guest was still writing is kept.
pub fn plain_lines(bytes: &[u8]) -> Vec<String> {
    let mut screen = Screen::default();
    screen.feed(bytes);
    let text = screen.text();
    let mut lines: Vec<String> = text.lines().map(|line| line.trim_end().to_owned()).collect();
    if lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}

#[test]
fn a_line_editor_and_colours_leave_the_text_a_reader_sees() {
    let mut screen = Screen::default();
    // A prompt in colour, a typo rubbed out with backspace and an erase, then the answer.
    screen.feed(b"\x1b[1;32mkest>\x1b[0m lz\x08 \x08s\r\nhello\r\n");
    assert_eq!(screen.text(), "kest> ls\nhello\n");
    // A line redrawn from its start, cut where the cursor is.
    screen.feed(b"progress 10%\rprogress 100%\r\n\x1b]0;title\x07done\x1b[K");
    assert!(screen.text().ends_with("progress 100%\ndone"));
    assert_eq!(plain_lines(b"one\r\ntwo  \r\n"), ["one", "two"]);
}

#[test]
fn a_character_split_between_reads_and_invalid_bytes_are_kept_apart() {
    let mut screen = Screen::default();
    let word = "caf\u{e9}".as_bytes();
    screen.feed(&word[..4]);
    screen.feed(&word[4..]);
    screen.feed(b" \xff!");
    assert_eq!(screen.text(), "caf\u{e9} \u{fffd}!");
}

#[test]
fn the_cursor_is_drawn_where_the_next_character_goes() {
    let mut screen = Screen::default();
    screen.feed(b"kest> ");
    assert_eq!(screen.text_with_cursor('_'), "kest> _");
    screen.feed(b"ab\x1b[2D");
    assert_eq!(screen.text_with_cursor('_'), "kest> _b");
    assert_eq!(screen.text(), "kest> ab");
}

#[test]
fn scrollback_and_line_length_stay_bounded_under_a_flood() {
    let mut screen = Screen::default();
    screen.feed(&vec![b'x'; WIDTH * 3]);
    assert!(screen.text().len() <= WIDTH);
    for _ in 0..SCROLLBACK * 2 {
        screen.feed(b"line\n");
    }
    assert!(screen.lines() <= SCROLLBACK);
    // An overlong sequence is dropped whole, and the text after it shows.
    let mut long = vec![0x1b, b'['];
    long.extend(vec![b'1'; 100]);
    long.extend_from_slice(b"Avisible");
    screen.feed(&long);
    assert!(screen.text().ends_with("line\nvisible"));
}

#[test]
fn counts_the_guest_chooses_stay_inside_the_line() {
    // The largest count a 64-bit parameter holds, after two characters and a backspace.
    let mut screen = Screen::default();
    screen.feed(b"ab\x08\x1b[18446744073709551615P\x1b[18446744073709551615Cz\x1b[18446744073709551615G!");
    assert!(screen.text().starts_with('a') && screen.text().chars().count() <= WIDTH);
}

/// Join the end of the serial log to what the socket delivered right after connecting. Both copies of
/// the bytes written in between come from one QEMU write, so the longest start of `live` that ends
/// `earlier` is dropped once.
pub fn join_history(mut earlier: Vec<u8>, live: &[u8]) -> Vec<u8> {
    let overlap = (0..=live.len().min(earlier.len())).rev().find(|&k| earlier.ends_with(&live[..k])).unwrap_or(0);
    earlier.extend_from_slice(&live[overlap..]);
    earlier
}

#[test]
fn output_seen_in_the_log_and_on_the_socket_is_shown_once() {
    assert_eq!(join_history(b"boot\r\nkest> ".to_vec(), b"kest> "), b"boot\r\nkest> ");
    assert_eq!(join_history(b"boot\r\nkes".to_vec(), b"kest> "), b"boot\r\nkest> ");
    assert_eq!(join_history(b"boot\r\n".to_vec(), b"kest> "), b"boot\r\nkest> ");
    assert_eq!(join_history(Vec::new(), b"x"), b"x");
}

/// A connection to a running guest's serial socket. QEMU serves no other client until it is dropped.
pub struct SerialTerminal {
    #[cfg(qemu_host)]
    pub(crate) port: boxcraft_host::managed::serial::Terminal,
    #[cfg(not(qemu_host))]
    pub(crate) port: std::convert::Infallible,
    /// The end of what the guest wrote before the connection, from the serial log, to show first.
    pub earlier: Vec<u8>,
}

impl SerialTerminal {
    /// Send bytes to the guest as typed.
    pub fn send(&mut self, bytes: &[u8]) -> Result<(), String> {
        #[cfg(qemu_host)]
        return self.port.send(bytes);
        #[cfg(not(qemu_host))]
        {
            let _ = bytes;
            match self.port {}
        }
    }
    /// What the guest wrote since the last call, and whether the connection has ended.
    pub fn take(&mut self) -> (Vec<u8>, bool) {
        #[cfg(qemu_host)]
        return self.port.take();
        #[cfg(not(qemu_host))]
        match self.port {}
    }
}
