//! End-to-end benchmark: a typical ratatui loop (draw + poll 16ms) on a real
//! layer surface. Prints the CPU time the process used.
//!
//! Run with: `MODE=idle cargo run --release --example loop_bench` (static UI)
//! or `MODE=clock ...` (the title changes every frame). `RACLETTUI_SECS`
//! sets the duration, 5 seconds by default.
use std::time::{Duration, Instant};

use raclettui::{WindowBuilder, Anchor, Layer, event::{self, Event}};
use ratatui::{Terminal, widgets::{Block, Paragraph}};

fn cpu_ms() -> f64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
    let fields: Vec<&str> = stat.rsplit(')').next().unwrap().split_whitespace().collect();
    let ticks: f64 = fields[11].parse::<f64>().unwrap() + fields[12].parse::<f64>().unwrap();
    ticks * 10.0
}

fn main() -> std::io::Result<()> {
    let secs: u64 = std::env::var("RACLETTUI_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(5);
    let clock = std::env::var("MODE").as_deref() == Ok("clock");
    let window = WindowBuilder::new()
        .set_namespace("raclettui-bench")
        .set_width(1000)
        .set_height(600)
        .set_layer(Layer::Bottom)
        .set_anchor(Anchor::Bottom)
        .build()?;
    let mut terminal = Terminal::new(window)?;
    let text: String = (0..40).map(|i| format!("line {i:02} lorem ipsum dolor sit amet ─│┌┐ ▁▂▃▄ ⣿\n")).collect();
    let start = Instant::now();
    let cpu0 = cpu_ms();
    let mut frames = 0u64;
    while start.elapsed() < Duration::from_secs(secs) {
        terminal.draw(|f| {
            let title = if clock { format!(" frame {frames} ") } else { " idle ".into() };
            f.render_widget(Paragraph::new(text.as_str()).block(Block::bordered().title(title)), f.area());
        })?;
        frames += 1;
        if event::poll(Duration::from_millis(16))? && matches!(event::read()?, Event::Closed) {
            break;
        }
    }
    let cpu = cpu_ms() - cpu0;
    println!("{:>5}: {frames} loop iterations in {secs}s, cpu {cpu:.0} ms ({:.1}% of a core)", if clock { "clock" } else { "idle" }, cpu / (secs as f64 * 10.0));
    Ok(())
}
