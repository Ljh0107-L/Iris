//! Output above, an input line below. In a pipe there is no input line.

use std::io::{self, Write};

use crossterm::cursor::{MoveToColumn, MoveUp};
use crossterm::terminal::{Clear, ClearType};
use crossterm::{queue, style};

use crate::render::{Piece, Style};

pub struct Screen {
    interactive: bool,
    /// The unfinished output line.
    partial: Vec<(String, Style)>,
    /// In a pipe, only whether a line is open matters.
    pipe_open: bool,
    /// Terminal rows the live area occupies below the first one.
    live_rows: u16,
    pub input: String,
    /// Cursor position in `input`, counted in characters.
    pub cursor: usize,
}

fn columns(c: char) -> usize {
    // Wide for East Asian scripts and emoji; good enough to wrap the prompt.
    match c {
        '\t' => 4,
        c if (c as u32) >= 0x2E80 => 2,
        _ => 1,
    }
}

impl Screen {
    pub fn new(interactive: bool) -> Self {
        Screen {
            interactive,
            partial: Vec::new(),
            pipe_open: false,
            live_rows: 0,
            input: String::new(),
            cursor: 0,
        }
    }

    pub fn print(&mut self, pieces: Vec<Piece>) -> io::Result<()> {
        if pieces.is_empty() {
            return Ok(());
        }
        let mut out = io::stdout().lock();
        if !self.interactive {
            for piece in pieces {
                match piece {
                    Piece::Inline(text, _) => {
                        write!(out, "{text}")?;
                        if !text.is_empty() {
                            self.pipe_open = !text.ends_with('\n');
                        }
                    }
                    Piece::Line(text, _) => {
                        if self.pipe_open {
                            writeln!(out)?;
                            self.pipe_open = false;
                        }
                        if !text.is_empty() {
                            writeln!(out, "{text}")?;
                        }
                    }
                }
            }
            return out.flush();
        }
        self.erase(&mut out)?;
        for piece in pieces {
            match piece {
                Piece::Inline(text, kind) => {
                    for (index, segment) in text.split('\n').enumerate() {
                        if index > 0 {
                            self.finish_partial(&mut out)?;
                        }
                        if !segment.is_empty() {
                            self.partial.push((segment.to_string(), kind));
                        }
                    }
                }
                Piece::Line(text, kind) => {
                    if !self.partial.is_empty() {
                        self.finish_partial(&mut out)?;
                    }
                    if !text.is_empty() {
                        paint_lines(&mut out, &text, kind)?;
                    }
                }
            }
        }
        self.draw(&mut out)
    }

    /// A remark from the interface itself. In a terminal it goes above a
    /// reply that is still arriving instead of cutting it in two.
    pub fn remark(&mut self, text: &str) -> io::Result<()> {
        if !self.interactive {
            return self.print(vec![Piece::Line(text.to_string(), Style::Dim)]);
        }
        let mut out = io::stdout().lock();
        self.erase(&mut out)?;
        paint_lines(&mut out, text, Style::Dim)?;
        self.draw(&mut out)
    }

    fn finish_partial(&mut self, out: &mut impl Write) -> io::Result<()> {
        for (text, kind) in self.partial.drain(..) {
            paint(out, &text, kind)?;
        }
        write!(out, "\r\n")
    }

    /// Removes the live area, leaving the cursor where it began.
    fn erase(&mut self, out: &mut impl Write) -> io::Result<()> {
        if self.live_rows > 0 {
            queue!(out, MoveUp(self.live_rows))?;
        }
        queue!(out, MoveToColumn(0), Clear(ClearType::FromCursorDown))?;
        self.live_rows = 0;
        Ok(())
    }

    fn draw(&mut self, out: &mut impl Write) -> io::Result<()> {
        let cols = crossterm::terminal::size()
            .map(|(cols, _)| cols as usize)
            .unwrap_or(80)
            .max(20);
        let mut rows = 0;
        if !self.partial.is_empty() {
            let mut length = 0usize;
            for (text, kind) in &self.partial {
                paint(out, text, *kind)?;
                length += text.chars().map(columns).sum::<usize>();
            }
            write!(out, "\r\n")?;
            rows = length.div_ceil(cols);
        }
        // Only the end of a long input is shown, on one row.
        let room = cols - 3;
        let mut start = self.byte_index(self.cursor);
        let mut used = 0;
        for (index, c) in self.input[..start].char_indices().rev() {
            if used + columns(c) > room {
                break;
            }
            start = index;
            used += columns(c);
        }
        let mut shown = String::new();
        let mut shown_width = 0;
        for c in self.input[start..].chars() {
            if shown_width + columns(c) > room {
                break;
            }
            shown_width += columns(c);
            shown.push(if c == '\n' { '⏎' } else { c });
        }
        write!(out, "› {shown}")?;
        queue!(out, MoveToColumn(2 + used as u16))?;
        self.live_rows = rows as u16;
        out.flush()
    }

    pub fn refresh(&mut self) -> io::Result<()> {
        if !self.interactive {
            return Ok(());
        }
        let mut out = io::stdout().lock();
        self.erase(&mut out)?;
        self.draw(&mut out)
    }

    /// Leaves the terminal with the output complete and no input line.
    pub fn close(&mut self) -> io::Result<()> {
        let mut out = io::stdout().lock();
        if self.interactive {
            self.erase(&mut out)?;
            if !self.partial.is_empty() {
                self.finish_partial(&mut out)?;
            }
        } else if self.pipe_open {
            writeln!(out)?;
        }
        out.flush()
    }

    pub fn insert(&mut self, text: &str) {
        let at = self.byte_index(self.cursor);
        self.input.insert_str(at, text);
        self.cursor += text.chars().count();
    }

    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            let at = self.byte_index(self.cursor);
            self.input.remove(at);
        }
    }

    pub fn move_left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn move_right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.input.chars().count());
    }

    pub fn take_input(&mut self) -> String {
        self.cursor = 0;
        std::mem::take(&mut self.input)
    }

    pub fn set_input(&mut self, text: String) {
        self.cursor = text.chars().count();
        self.input = text;
    }

    fn byte_index(&self, character: usize) -> usize {
        self.input
            .char_indices()
            .nth(character)
            .map_or(self.input.len(), |(index, _)| index)
    }
}

fn paint_lines(out: &mut impl Write, text: &str, kind: Style) -> io::Result<()> {
    for segment in text.split('\n') {
        paint(out, segment, kind)?;
        write!(out, "\r\n")?;
    }
    Ok(())
}

fn paint(out: &mut impl Write, text: &str, kind: Style) -> io::Result<()> {
    if kind == Style::Dim {
        queue!(out, style::SetAttribute(style::Attribute::Dim))?;
        write!(out, "{text}")?;
        queue!(out, style::SetAttribute(style::Attribute::Reset))
    } else {
        write!(out, "{text}")
    }
}
