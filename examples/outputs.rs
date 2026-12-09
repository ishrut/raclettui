//! Lists the outputs, then shows a small window on each of them for two
//! seconds: `cargo run --example outputs`.

use std::time::{Duration, Instant};

use raclettui::{Anchor, Layer, WindowBuilder, outputs};
use ratatui::{Terminal, widgets::{Block, Paragraph}};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let outputs = outputs()?;
    let mut terminals = Vec::new();
    for output in &outputs {
        println!(
            "{:<10} {}x{} at {},{} scale {} ({})",
            output.name.as_deref().unwrap_or("?"),
            output.width,
            output.height,
            output.x,
            output.y,
            output.scale,
            output.description.as_deref().unwrap_or(""),
        );
        let Some(name) = &output.name else { continue };
        let window = WindowBuilder::new()
            .set_namespace("raclettui-outputs")
            .set_width(320)
            .set_height(80)
            .set_layer(Layer::Overlay)
            .set_anchor(Anchor::Top)
            .set_output(name.clone())
            .build()?;
        terminals.push((name.clone(), Terminal::new(window)?));
    }
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(2) {
        for (name, terminal) in &mut terminals {
            terminal.draw(|f| f.render_widget(Paragraph::new(format!("this is {name}")).block(Block::bordered()), f.area()))?;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}
