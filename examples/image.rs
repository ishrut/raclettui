//! Shows a picture in a layer surface with the image widget.
//!
//! ```sh
//! cargo run --example image --features image -- picture.png
//! ```
//!
//! - `f`, `s`, `c`: fit, scale or crop the picture to the window
//! - `q` or Esc: quit
//!
//! The picture is resized on a worker thread ([`ThreadProtocol`]), so the
//! window stays responsive while a large picture is resized. Without an
//! argument a generated test pattern is shown.

use std::sync::mpsc;
use std::time::Duration;

use raclettui::widgets::image::thread::{ResizeRequest, ThreadProtocol};
use raclettui::widgets::image::{DynamicImage, Resize, StatefulImage};
use raclettui::{
    Anchor, KeyboardInteractivity, Layer, WindowBuilder,
    event::{self, Event, KeyCode, KeyEventKind},
};
use ratatui::{
    Terminal,
    layout::{Constraint, Layout},
    style::{Color, Stylize},
    widgets::{Block, BorderType, Paragraph},
};

/// A test pattern with fine detail: one pixel checkers, lines and a gradient.
fn pattern() -> DynamicImage {
    let image = image::RgbaImage::from_fn(480, 320, |x, y| {
        if (x / 40 + y / 40) % 2 == 0 {
            let c = if (x + y) % 2 == 0 { 255 } else { 0 };
            image::Rgba([c, c, c, 255])
        } else {
            image::Rgba([(x * 255 / 480) as u8, (y * 255 / 320) as u8, 160, 255])
        }
    });
    DynamicImage::ImageRgba8(image)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let picture = match std::env::args().nth(1) {
        Some(path) => image::open(path)?,
        None => pattern(),
    };

    let window = WindowBuilder::new()
        .set_namespace("raclettui-image")
        .set_width(640)
        .set_height(480)
        .set_layer(Layer::Top)
        .set_anchor(Anchor::Top)
        .set_keyboard_interactivity(KeyboardInteractivity::OnDemand)
        .set_font_size(16.0)
        .build()?;
    let mut picker = window.picker();
    let mut terminal = Terminal::new(window)?;

    let (to_worker, requests) = mpsc::channel::<ResizeRequest>();
    let (to_ui, responses) = mpsc::channel();
    std::thread::spawn(move || {
        for request in requests {
            if let Ok(response) = request.perform() {
                let _ = to_ui.send(response);
            }
        }
    });
    let mut state = ThreadProtocol::new(to_worker, Some(picker.new_resize_protocol(picture)));
    let mut resize = Resize::Fit(None);

    loop {
        terminal.draw(|frame| {
            let [image_area, help_area] = Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(frame.area());
            let block = Block::bordered().border_type(BorderType::Rounded).title(format!(" {resize:?} "));
            let inner = block.inner(image_area);
            frame.render_widget(block, image_area);
            frame.render_stateful_widget(StatefulImage::default().resize(resize), inner, &mut state);
            let help = Paragraph::new(" f fit · s scale · c crop · q quit").fg(Color::DarkGray);
            frame.render_widget(help, help_area);
        })?;

        // wake up for finished resizes as well as for input
        if event::poll(Duration::from_millis(50))? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => match key.code {
                    KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                    KeyCode::Char('f') => resize = Resize::Fit(None),
                    KeyCode::Char('s') => resize = Resize::Scale(None),
                    KeyCode::Char('c') => resize = Resize::Crop(None),
                    _ => {}
                },
                Event::Resize(..) => {
                    // the output scale may have changed the cell size
                    let fresh = terminal.backend().picker();
                    if fresh.font_size() != picker.font_size() {
                        picker = fresh;
                        if let Some(protocol) = state.protocol_mut() {
                            protocol.set_font_size(picker.font_size());
                        }
                    }
                }
                Event::Closed => return Ok(()),
                _ => {}
            }
        }
        while let Ok(response) = responses.try_recv() {
            state.update_resize_protocol(response);
        }
    }
}
