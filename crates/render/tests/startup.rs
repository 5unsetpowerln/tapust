//! How long opening the GPU and drawing the first frames take; prints them.
//! `cargo test -p tapust-render --release --test startup -- --ignored --nocapture`

use std::time::Instant;

use render::frame::{Frame, FrameCell, Grid, TRANSLUCENT};
use render::{Gpu, Renderer, Target};

fn ms(start: Instant) -> String {
    format!("{:.2} ms", start.elapsed().as_secs_f64() * 1e3)
}

/// Waits until the GPU has done what was submitted.
fn finish(gpu: &Gpu) {
    gpu.device.poll(wgpu::PollType::wait_indefinitely()).expect("the GPU");
}

#[test]
#[ignore = "prints timings"]
fn startup_timings() {
    let start = Instant::now();
    let gpu = Gpu::new(None).expect("a GPU");
    println!("Gpu::new: {} ({:?})", ms(start), gpu.adapter.get_info().backend);
    let start = Instant::now();
    let fonts = font::Fonts::new(font::DEFAULT_FAMILY, 12.0, 1.0).expect("the bundled font");
    println!("Fonts::new (not the renderer's): {}", ms(start));

    let (cols, rows) = (80, 24);
    let (cw, ch) = (fonts.cell_width, fonts.cell_height);
    let (width, height) = (cols * cw + 8, rows * ch + 8);
    let mut target = Target::offscreen(&gpu, width, height);
    let start = Instant::now();
    let mut renderer = Renderer::new(&gpu, target.format(), fonts.clone());
    println!("first Renderer::new (makes the pipelines): {}", ms(start));
    let start = Instant::now();
    let other = Renderer::new(&gpu, target.format(), fonts);
    println!("second Renderer::new (shares them): {}", ms(start));
    drop(other);

    let text: Vec<char> = "The quick brown fox jumps over the lazy dog; 0123456789 {}[]()<>=+-*/ ".chars().collect();
    let mut grid = Grid::new(1, (0, 0, width, height), (4, 4), (cols as u16, rows as u16), [40, 44, 52, 255]);
    for y in 0..rows as u16 {
        for (x, cell) in grid.row_mut(y).iter_mut().enumerate() {
            let ch = text[(x + y as usize * 7) % text.len()];
            *cell = FrameCell { ch: ch as u32, fg: [220, 220, 220, 255], flags: TRANSLUCENT, ..*cell };
        }
    }
    let mut frame = Frame::new([40, 44, 52, 255], 230);
    frame.grids.push(grid);
    let viewport = (0, 0, width, height);
    let start = Instant::now();
    renderer.draw(&gpu, &mut target, &mut frame, viewport, true);
    println!("first draw, 80 x 24 cells (rasterizes the glyphs): {}", ms(start));
    finish(&gpu);
    println!("  and done on the GPU: {}", ms(start));

    for dirty in [rows, 1] {
        let mut target = Target::offscreen(&gpu, width, height);
        for y in 0..dirty as u16 {
            frame.grids[0].row_mut(y);
        }
        let start = Instant::now();
        renderer.draw(&gpu, &mut target, &mut frame, viewport, true);
        println!("next draw, {dirty} dirty rows: {}", ms(start));
        finish(&gpu);
        println!("  and done on the GPU: {}", ms(start));
    }
}
