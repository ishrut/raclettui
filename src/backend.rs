use ratatui_core::backend::{ClearType, WindowSize};
use ratatui_core::layout::{Position, Size};

use super::window::WgpuWindow;
use crate::Error;

/// Whether ratatui asks to leave a cell alone (the trailing half of an
/// image protocol cell, for example), with the old and the new API.
pub(crate) fn skipped(cell: &ratatui_core::buffer::Cell) -> bool {
    #[allow(deprecated)]
    let old = cell.skip;
    old || cell.diff_option == ratatui_core::buffer::CellDiffOption::Skip
}

impl ratatui_core::backend::Backend for WgpuWindow {

    type Error = crate::Error;

    /// Updates the changed cells of the grid. The grid is rendered on `flush`.
    fn draw<'a, I>(&mut self, content: I) -> Result<(), Self::Error>
        where I: Iterator<Item = (u16, u16, &'a ratatui_core::buffer::Cell)>
    {
        self.sync_size();
        let (cols, rows) = (self.grid_renderer.cols(), self.grid_renderer.rows());
        for (x, y, cell) in content {
            let (x, y) = (u32::from(x), u32::from(y));
            // cells outside of the grid can show up for one frame after a resize
            if skipped(cell) || x >= cols || y >= rows {
                continue;
            }
            self.grid_renderer.set_ratatui_cell(x, y, cell)?;
        }
        Ok(())
    }

    /// Renders the grid if anything changed, waiting for the compositor to
    /// be ready for a new frame first. Returns immediately otherwise.
    fn flush(&mut self) -> Result<(), Self::Error> {
        self.render()
    }

    fn clear(&mut self) -> Result<(), Self::Error> {
        self.sync_size();
        self.grid_renderer.clear();
        Ok(())
    }

    fn clear_region(&mut self, clear_type: ClearType) -> Result<(), Self::Error> {
        match clear_type {
            ClearType::All => self.clear(),
            _ => Err(Error::UnsupportedBackendFeature),
        }
    }

    fn size(&self) -> Result<Size, Self::Error> {
        let (cols, rows) = self.grid_size();
        Ok(Size::new(cols.min(u16::MAX.into()) as u16, rows.min(u16::MAX.into()) as u16))
    }

    fn window_size(&mut self) -> Result<WindowSize, Self::Error> {
        Ok(WindowSize {
            columns_rows: self.size()?,
            pixels: {
                let (width, height) = self.physical_size();
                Size::new(width.min(u16::MAX.into()) as u16, height.min(u16::MAX.into()) as u16)
            },
        })
    }

    /// Shows a block cursor at the cursor position.
    fn show_cursor(&mut self) -> Result<(), Self::Error> {
        self.cursor_visible = true;
        let Position { x, y } = self.cursor;
        self.grid_renderer.set_cursor(Some((x.into(), y.into())));
        Ok(())
    }

    fn hide_cursor(&mut self) -> Result<(), Self::Error> {
        self.cursor_visible = false;
        self.grid_renderer.set_cursor(None);
        Ok(())
    }

    fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
        Ok(self.cursor)
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> Result<(), Self::Error> {
        self.cursor = position.into();
        if self.cursor_visible {
            self.show_cursor()?;
        }
        Ok(())
    }

    fn append_lines(&mut self, _n: u16) -> Result<(), Self::Error> {
        Err(Error::UnsupportedBackendFeature)
    }
}
