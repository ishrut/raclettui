//! A minimal ratatui app using the wgpu (GPU) backend.
//!
//! Run with: `cargo run --example wgpu_ratatui`
//! Set `RACLETTUI_FONT=/path/to/font.ttf` to use a specific font.
//! Press `q` or `Esc` to quit, click anywhere to see the clicked cell.

use std::time::Duration;

use raclettui::{
    WindowBuilder,
    event::{self, Event, KeyCode, KeyEventKind, MouseEventKind},
    layer::{Anchor, KeyboardInteractivity, Layer},
};
use ratatui::{
    Terminal,
    layout::Alignment,
    style::{Color, Style},
    widgets::{Block, Paragraph},
};

fn main() -> std::io::Result<()> {
    let mut builder = WindowBuilder::new()
        .set_namespace("wgpu-example")
        .set_width(500)
        .set_height(300)
        .set_layer(Layer::Top)
        .set_anchor(Anchor::Top)
        .set_margin(20, 0, 0, 0)
        .set_keyboard_interactivity(KeyboardInteractivity::OnDemand)
        .set_bg_alpha(0.8);
    if let Ok(font) = std::env::var("RACLETTUI_FONT") {
        builder = builder.set_font_path(font);
    }

    let window = builder.build()?;
    let mut terminal = Terminal::new(window)?;

    let mut presses = 0;
    let mut last_click = None;
    loop {
        terminal.draw(|f| {
            let click = match last_click {
                Some((column, row)) => format!("column {column}, row {row}"),
                None => "-".to_string(),
            };
            let text = format!("Hello World!\n\nkeys pressed: {presses}\nlast click: {click}\n\npress q to quit");
            let paragraph = Paragraph::new(text)
                .alignment(Alignment::Center)
                .block(Block::bordered().title(" raclettui · wgpu "))
                .style(Style::new().fg(Color::Red).bg(Color::Blue));
            f.render_widget(paragraph, f.area());
        })?;

        if event::poll(Duration::from_millis(250))? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => match key.code {
                    KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                    _ => presses += 1,
                },
                Event::Mouse(mouse) if matches!(mouse.kind, MouseEventKind::Down(_)) => {
                    last_click = Some((mouse.column, mouse.row));
                }
                Event::Closed => return Ok(()),
                _ => {}
            }
        }
    }
}
