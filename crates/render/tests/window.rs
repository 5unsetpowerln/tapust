//! A real window on the Wayland display of the environment. Run in a
//! Wayland session: `cargo test -p tapust-render --test window -- --ignored --nocapture`.

#![cfg(target_os = "linux")]

use std::sync::Arc;

use render::frame::{Frame, Grid, Rect};
use render::{Gpu, Renderer, WindowSurface};
use wgpu::rwh::{HasDisplayHandle, HasWindowHandle};

/// `WindowSurface::new` takes any shared window that has its handles.
#[allow(dead_code)]
fn takes_shared_windows<T>(gpu: &Gpu, window: Arc<T>) -> Result<WindowSurface, String>
where
    T: HasWindowHandle + HasDisplayHandle + Send + Sync + 'static,
{
    WindowSurface::new(gpu, window)
}

#[test]
#[ignore = "needs a Wayland display"]
fn a_window_takes_premultiplied_frames_that_tests_can_read() {
    use winit::platform::wayland::EventLoopBuilderExtWayland;
    let event_loop = winit::event_loop::EventLoop::builder().with_any_thread(true).build().expect("an event loop");
    let gpu = Gpu::new(Some(Box::new(event_loop.owned_display_handle()))).expect("a GPU");
    println!("adapter: {:?}", gpu.adapter.get_info());
    let attributes = winit::window::Window::default_attributes().with_transparent(true);
    #[allow(deprecated)]
    let window = Arc::new(event_loop.create_window(attributes).expect("a window"));
    let caps = gpu.instance.create_surface(window.clone()).expect("a surface").get_capabilities(&gpu.adapter);
    println!("formats: {:?}", caps.formats);
    println!("alpha modes: {:?}", caps.alpha_modes);
    println!("present modes: {:?}", caps.present_modes);
    println!("usages: {:?}", caps.usages);

    let mut surface = WindowSurface::new(&gpu, window).expect("a window surface");
    surface.resize(&gpu, 64, 48);
    let config = surface.config();
    println!("configured: {:?} {:?} {:?} {:?}", config.format, config.alpha_mode, config.present_mode, config.usage);
    assert_eq!(config.alpha_mode, wgpu::CompositeAlphaMode::PreMultiplied);
    assert!(config.usage.contains(wgpu::TextureUsages::COPY_SRC));

    let fonts = font::Fonts::new(font::DEFAULT_FAMILY, 12.0, 1.0).expect("the bundled font");
    let mut renderer = Renderer::new(&gpu, surface.format(), fonts);
    let mut frame = Frame::new([40, 44, 52, 255], 204);
    frame.grids.push(Grid::new(1, (0, 0, 32, 48), (2, 2), (2, 1), [200, 30, 30, 255]));
    frame.rects.push(Rect { x: 40, y: 0, w: 8, h: 48, color: [0, 0, 255, 255] });
    let mut target = surface.frame(&gpu).expect("a frame");
    renderer.draw(&gpu, &mut target, &mut frame, (0, 0, 64, 48), true);
    let pixels = target.pixels(&gpu);
    let at = |x: usize, y: usize| &pixels[(y * 64 + x) * 4..][..4];
    // RGBA, premultiplied by the opacity, whatever the surface's channel order.
    assert_eq!(at(2, 2), [200, 30, 30, 255], "an opaque cell");
    assert_eq!(at(0, 0), [160, 24, 24, 204], "the pane's padding");
    assert_eq!(at(33, 0), [32, 35, 42, 204], "the window background");
    assert_eq!(at(41, 10), [0, 0, 255, 255], "a rect");
    target.present(&gpu);
}
