//! A dmenu style launcher in an overlay layer surface.
//!
//! Reads one entry per line from stdin (or uses a few built-in entries when
//! stdin is a terminal), lets you filter them by typing and prints the
//! selected entry to stdout:
//!
//! ```sh
//! cargo run --example launcher
//! ls /usr/bin | cargo run --example launcher | xargs -r sh -c
//! ```
//!
//! - Type to filter, Backspace to delete, Ctrl+U to clear
//! - Up / Down, Tab / Shift+Tab or the mouse wheel to move, hover to highlight
//! - Enter or a left click to select, Esc to cancel
//!
//! The event loop is the one of a ratatui + crossterm application: draw,
//! then block on `event::read`. Nothing is rendered while waiting, and a
//! keystroke only re-uploads the cells that changed.

use std::io::{BufRead, IsTerminal};
use std::process::ExitCode;

use raclettui::{
    KeyboardInteractivity, Layer, WindowBuilder,
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind},
};
use ratatui::{
    Frame, Terminal,
    layout::{Constraint, Layout, Position, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, List, ListItem, ListState, Paragraph},
};

const ACCENT: Color = Color::Rgb(250, 179, 135);

struct App {
    entries: Vec<String>,
    query: String,
    /// Indices into `entries` matching `query`, best match first.
    matches: Vec<usize>,
    list: ListState,
    /// Screen area of the list items, to map mouse rows to entries.
    list_area: Rect,
}

impl App {
    fn new(entries: Vec<String>) -> Self {
        let mut app = Self {
            entries,
            query: String::new(),
            matches: Vec::new(),
            list: ListState::default(),
            list_area: Rect::default(),
        };
        app.filter();
        app
    }

    /// Case insensitive filter: prefix matches first, then other substring matches.
    fn filter(&mut self) {
        let query = self.query.to_lowercase();
        let mut prefix = Vec::new();
        let mut contains = Vec::new();
        for (index, entry) in self.entries.iter().enumerate() {
            let entry = entry.to_lowercase();
            if entry.starts_with(&query) {
                prefix.push(index);
            } else if entry.contains(&query) {
                contains.push(index);
            }
        }
        prefix.extend(contains);
        self.matches = prefix;
        self.list.select((!self.matches.is_empty()).then_some(0));
        *self.list.offset_mut() = 0;
    }

    fn selected(&self) -> Option<&str> {
        let index = *self.matches.get(self.list.selected()?)?;
        Some(&self.entries[index])
    }

    /// Index into `matches` of the entry shown at `(column, row)`.
    fn match_at(&self, column: u16, row: u16) -> Option<usize> {
        if !self.list_area.contains(Position::new(column, row)) {
            return None;
        }
        let index = self.list.offset() + usize::from(row - self.list_area.y);
        (index < self.matches.len()).then_some(index)
    }

    fn draw(&mut self, frame: &mut Frame) {
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(ACCENT))
            .title(Line::from(" launch ").bold().fg(ACCENT));
        let inner = block.inner(frame.area());
        frame.render_widget(block, frame.area());

        let [input_area, list_area, status_area] =
            Layout::vertical([Constraint::Length(1), Constraint::Fill(1), Constraint::Length(1)])
                .areas(inner);

        let input = Line::from(vec![Span::from("› ").fg(ACCENT).bold(), Span::from(self.query.as_str())]);
        frame.render_widget(Paragraph::new(input), input_area);
        // the block cursor after the query, like in a shell
        let cursor_x = input_area.x + 2 + self.query.chars().count() as u16;
        frame.set_cursor_position(Position::new(cursor_x.min(input_area.right().saturating_sub(1)), input_area.y));

        self.list_area = list_area;
        let items = self.matches.iter().map(|&index| ListItem::new(self.entries[index].as_str()));
        let list = List::new(items)
            .highlight_symbol("▌ ")
            .highlight_style(Style::new().fg(ACCENT).bg(Color::Rgb(49, 50, 68)).add_modifier(Modifier::BOLD));
        frame.render_stateful_widget(list, list_area, &mut self.list);

        let status = Line::from(vec![
            Span::from(format!("{}/{}", self.matches.len(), self.entries.len())).fg(ACCENT),
            Span::from("  ↑↓ move · enter select · esc cancel").dark_gray(),
        ]);
        frame.render_widget(Paragraph::new(status), status_area);
    }

    /// Handles one event, returns `Some(selection)` when the launcher should exit.
    fn handle(&mut self, event: Event) -> Option<Option<String>> {
        match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                match key.code {
                    KeyCode::Esc => return Some(None),
                    KeyCode::Char('c') if ctrl => return Some(None),
                    KeyCode::Enter => return Some(self.selected().map(str::to_owned)),
                    KeyCode::Up | KeyCode::BackTab => self.list.select_previous(),
                    KeyCode::Char('p') if ctrl => self.list.select_previous(),
                    KeyCode::Down | KeyCode::Tab => self.list.select_next(),
                    KeyCode::Char('n') if ctrl => self.list.select_next(),
                    KeyCode::Char('u') if ctrl => {
                        self.query.clear();
                        self.filter();
                    }
                    KeyCode::Backspace => {
                        self.query.pop();
                        self.filter();
                    }
                    KeyCode::Char(ch) if !ctrl => {
                        self.query.push(ch);
                        self.filter();
                    }
                    _ => {}
                }
            }
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollDown => self.list.select_next(),
                MouseEventKind::ScrollUp => self.list.select_previous(),
                MouseEventKind::Moved => {
                    if let Some(index) = self.match_at(mouse.column, mouse.row) {
                        self.list.select(Some(index));
                    }
                }
                MouseEventKind::Down(MouseButton::Left) => {
                    if let Some(index) = self.match_at(mouse.column, mouse.row) {
                        self.list.select(Some(index));
                        return Some(self.selected().map(str::to_owned));
                    }
                }
                _ => {}
            },
            Event::Closed => return Some(None),
            _ => {}
        }
        None
    }
}

fn entries() -> Vec<String> {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return ["firefox", "foot", "alacritty", "nautilus", "code", "gimp", "inkscape", "spotify", "thunderbird", "obs"]
            .map(String::from)
            .to_vec();
    }
    stdin
        .lock()
        .lines()
        .map_while(Result::ok)
        .filter(|line| !line.trim().is_empty())
        .collect()
}

fn main() -> std::io::Result<ExitCode> {
    let mut app = App::new(entries());

    // no anchors: the compositor centers the surface
    let window = WindowBuilder::new()
        .set_namespace("raclettui-launcher")
        .set_width(520)
        .set_height(340)
        .set_layer(Layer::Overlay)
        .set_keyboard_interactivity(KeyboardInteractivity::Exclusive)
        .set_font_size(18.0)
        .set_bg_alpha(0.92)
        .build()?;
    let mut terminal = Terminal::new(window)?;

    let selection = loop {
        terminal.draw(|frame| app.draw(frame))?;
        if let Some(selection) = app.handle(event::read()?) {
            break selection;
        }
    };

    // drop the window before printing, so it disappears right away
    drop(terminal);
    match selection {
        Some(entry) => {
            println!("{entry}");
            Ok(ExitCode::SUCCESS)
        }
        None => Ok(ExitCode::FAILURE),
    }
}
