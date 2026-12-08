//! A launcher-style menu centered on the screen, navigated with the keyboard
//! or the mouse. Prints the selected entry and exits.
//!
//! Run with: `cargo run --example menu`
//!
//! Keys: Up/Down or j/k to move, Enter to select, Esc or q to quit.
//! Mouse: hover or scroll to move, click to select.
//!
//! The event handling is the same as with ratatui's crossterm backend, only
//! the imports differ.

use std::time::Duration;

use raclettui::{
    WindowBuilder,
    event::{self, Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind},
    layer::{KeyboardInteractivity, Layer},
};
use ratatui::{
    Terminal,
    layout::{Constraint, Layout, Position, Rect},
    style::{Color, Modifier, Style},
    widgets::{Block, List, ListState, Paragraph},
};

const ENTRIES: [&str; 6] = ["Terminal", "Browser", "Files", "Editor", "Music", "Settings"];

fn main() -> std::io::Result<()> {
    // no anchors: the compositor centers the surface
    let window = WindowBuilder::new()
        .set_namespace("menu")
        .set_width(360)
        .set_height(240)
        .set_layer(Layer::Overlay)
        .set_keyboard_interactivity(KeyboardInteractivity::Exclusive)
        .set_bg_alpha(0.85)
        .build()?;
    let mut terminal = Terminal::new(window)?;

    let mut state = ListState::default().with_selected(Some(0));
    // area of the list items, used to map mouse rows to entries
    let mut items_area = Rect::default();

    let selected = loop {
        terminal.draw(|f| {
            let [list_area, help_area] =
                Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(f.area());

            let block = Block::bordered().title(" Launch ");
            items_area = block.inner(list_area);
            let list = List::new(ENTRIES)
                .block(block)
                .style(Style::new().fg(Color::White))
                // REVERSED swaps the foreground and background of the selected row
                .highlight_style(Style::new().fg(Color::Yellow).add_modifier(Modifier::REVERSED | Modifier::BOLD))
                .highlight_symbol("> ");
            f.render_stateful_widget(list, list_area, &mut state);

            let help = Paragraph::new("↑/↓ move · enter/click select · esc quit")
                .style(Style::new().fg(Color::DarkGray));
            f.render_widget(help, help_area);
        })?;

        if !event::poll(Duration::from_millis(250))? {
            continue;
        }
        // the entry under the mouse, if any
        let entry_at = |column: u16, row: u16| {
            items_area
                .contains(Position::new(column, row))
                .then(|| state.offset() + usize::from(row - items_area.y))
                .filter(|index| *index < ENTRIES.len())
        };
        match event::read()? {
            Event::Key(key) if key.kind == KeyEventKind::Press => match key.code {
                KeyCode::Up | KeyCode::Char('k') => state.select_previous(),
                KeyCode::Down | KeyCode::Char('j') => state.select_next(),
                KeyCode::Enter => break state.selected(),
                KeyCode::Esc | KeyCode::Char('q') => break None,
                _ => {}
            },
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollDown => state.select_next(),
                MouseEventKind::ScrollUp => state.select_previous(),
                MouseEventKind::Moved => {
                    if let Some(index) = entry_at(mouse.column, mouse.row) {
                        state.select(Some(index));
                    }
                }
                MouseEventKind::Down(MouseButton::Left) => {
                    if let Some(index) = entry_at(mouse.column, mouse.row) {
                        break Some(index);
                    }
                }
                _ => {}
            },
            Event::Closed => break None,
            _ => {}
        }
    };

    if let Some(index) = selected {
        println!("{}", ENTRIES[index.min(ENTRIES.len() - 1)]);
    }
    Ok(())
}
