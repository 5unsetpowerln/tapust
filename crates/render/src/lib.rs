//! Draws tapust's cell grids and its own UI with wgpu: every pane of a
//! window, then its UI layers, into one texture of the window's surface.

pub mod frame;
mod gpu;
mod renderer;
pub mod underline;

pub use gpu::{Gpu, Target, WindowSurface};
pub use renderer::Renderer;
