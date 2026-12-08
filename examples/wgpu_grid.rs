//! Draws a color gradient cell by cell with the wgpu backend, without ratatui.
//!
//! Run with: `cargo run --example wgpu_grid`
//! Press q or Esc to quit (the window takes keyboard focus on click).

use raclettui::{
    Anchor, KeyboardInteractivity, Layer, WindowBuilder,
    colors::RaclettuiColor,
    event::{self, Event, KeyCode},
};

fn main() -> Result<(), raclettui::Error> {
    let mut window = WindowBuilder::new()
        .set_namespace("wgpu-grid")
        .set_width(300)
        .set_height(300)
        .set_layer(Layer::Top)
        .set_anchor(Anchor::Top)
        .set_font_size(18.)
        .set_bg_alpha(0.5)
        .set_keyboard_interactivity(KeyboardInteractivity::OnDemand)
        .build()?;

    let (cols, rows) = window.grid_size();
    println!("cols: {cols}, rows: {rows}");

    for row in 0..rows {
        for col in 0..cols {
            // Character pattern (A-Z cycling)
            let ch = (b'A' + ((row * cols + col) % 26) as u8) as char;

            // Foreground color gradient
            let fg = RaclettuiColor::from_rgb(
                ((row * 40) % 256) as u8,
                ((col * 25) % 256) as u8,
                (((row + col) * 15) % 256) as u8,
            );

            // Background color gradient (different pattern)
            let bg = RaclettuiColor::from_rgb(
                ((col * 30) % 256) as u8,
                ((row * 50) % 256) as u8,
                (((row * col) * 5) % 256) as u8,
            );

            window.set_cell(col, row, ch, fg, bg)?;
        }
    }

    // render() only draws when cells changed, so render once and wait for input
    window.render()?;
    loop {
        match event::read()? {
            Event::Key(key) if matches!(key.code, KeyCode::Char('q') | KeyCode::Esc) => return Ok(()),
            Event::Closed => return Ok(()),
            _ => {}
        }
    }
}
