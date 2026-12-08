use crate::Error;

/// Surface configuration for a `width * height` surface.
///
/// Rendering happens in the non-sRGB variant of the surface format: colors
/// stay sRGB encoded and alpha is premultiplied in that space, which is how
/// Wayland compositors interpret buffers.
pub fn wgpu_get_surface_config(
    surface: &wgpu::Surface,
    adapter: &wgpu::Adapter,
    width: u32,
    height: u32,
    copy_dst: bool,
) -> Result<wgpu::SurfaceConfiguration, Error> {
    let caps = surface.get_capabilities(adapter);

    // an empty capability list means the adapter cannot present to this surface
    let first_format = *caps.formats.first().ok_or(Error::WgpuWindowError)?;
    let format = caps
        .formats
        .iter()
        .find(|f| matches!(f, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm))
        .copied()
        .unwrap_or(first_format);
    let view_format = format.remove_srgb_suffix();
    let view_formats = if view_format == format { vec![] } else { vec![view_format] };

    // premultiplied alpha is needed for the window transparency
    let alpha_mode = if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::PreMultiplied) {
        wgpu::CompositeAlphaMode::PreMultiplied
    } else {
        caps.alpha_modes.first().copied().unwrap_or(wgpu::CompositeAlphaMode::Auto)
    };
    // frames are paced with wayland frame callbacks, like alacritty does, so
    // the swapchain must not block: mailbox when available, fifo otherwise
    let present_mode = if caps.present_modes.contains(&wgpu::PresentMode::Mailbox) {
        wgpu::PresentMode::Mailbox
    } else {
        wgpu::PresentMode::Fifo
    };

    // incremental rendering copies a persistent texture into the swapchain
    let mut usage = wgpu::TextureUsages::RENDER_ATTACHMENT;
    if copy_dst && caps.usages.contains(wgpu::TextureUsages::COPY_DST) {
        usage |= wgpu::TextureUsages::COPY_DST;
    }

    Ok(wgpu::SurfaceConfiguration {
        usage,
        format,
        width,
        height,
        present_mode,
        alpha_mode,
        view_formats,
        desired_maximum_frame_latency: 2,
    })
}
