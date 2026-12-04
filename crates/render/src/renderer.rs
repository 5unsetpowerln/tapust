//! Draws a frame into a viewport of a target in one render pass:
//! 1. When asked, the viewport is filled with the window background.
//! 2. Backgrounds: one quad per pane whose fragment shader looks up the cell
//!    under each pixel in the pane's `cols x rows` texture, and shows the
//!    pane's background around the cells.
//! 3. Foreground: one instanced draw of quads for glyphs, underlines and
//!    images (from one RGBA atlas) and rectangles (cursors, strikethroughs,
//!    box-drawing lines, the frame's rects).
//!
//! Only dirty grid rows rebuild their background texels and instances.

use std::collections::HashMap;
use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use font::{Bitmap, Face, Fonts, face_for};
use term::Underline;
use wgpu::{TextureFormat, TextureUsages};

use crate::frame::{BOLD, CLUSTER, CursorStyle, Frame, FrameCell, Grid, ITALIC, STRIKE, TRANSLUCENT, WIDE};
use crate::gpu::{Gpu, Target};
use crate::underline;

/// The glyph atlas starts at this size and doubles as it fills, up to
/// ATLAS_MAX.
const ATLAS_START: u32 = 512;
const ATLAS_MAX: u32 = 2048;
const FLAG_COLORED: u32 = 1;
const FLAG_RECT: u32 = 2;

/// A quad whose top-left corner is at `pos`.
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
struct Instance {
    pos: [i16; 2],
    size: [u16; 2],
    uv: [u16; 2],
    color: [u8; 4],
    flags: u32,
}

/// The quad of a grid's backgrounds: its pane's rectangle (x, y, width,
/// height), the grid's cell (0, 0) at `origin`, `size` columns and rows.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct Background {
    rect: [f32; 4],
    origin: [f32; 2],
    size: [u16; 2],
    pad: [u8; 4],
    extend: u32,
}

#[derive(Clone, Copy)]
struct Glyph {
    uv: [u16; 2],
    size: [u16; 2],
    offset: [i16; 2],
    colored: bool,
}

/// What the renderers of one device and target format share.
pub(crate) struct Pipelines {
    globals: wgpu::BindGroupLayout,
    cells: wgpu::BindGroupLayout,
    backgrounds: wgpu::RenderPipeline,
    quads: wgpu::RenderPipeline,
    /// The quads' pipeline without blending, to fill the viewport.
    fill: wgpu::RenderPipeline,
}

impl Pipelines {
    pub(crate) fn new(device: &wgpu::Device, format: TextureFormat) -> Pipelines {
        let shader = device.create_shader_module(wgpu::include_wgsl!("shader.wgsl"));
        let texture = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let uniform = wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let layout = |entries: &[wgpu::BindGroupLayoutEntry]| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: None, entries })
        };
        let (globals, cells) = (layout(&[uniform, texture(1)]), layout(&[texture(0)]));
        let pipeline = |groups: &[Option<&wgpu::BindGroupLayout>],
                        entry: (&str, &str),
                        stride: usize,
                        attributes: &[wgpu::VertexAttribute],
                        blend: Option<wgpu::BlendState>| {
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: groups,
                immediate_size: 0,
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(entry.0),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(entry.0),
                    compilation_options: Default::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: stride as u64,
                        step_mode: wgpu::VertexStepMode::Instance,
                        attributes,
                    })],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(entry.1),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format, blend, write_mask: wgpu::ColorWrites::ALL })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let quad = wgpu::vertex_attr_array![0 => Sint16x2, 1 => Uint16x2, 2 => Uint16x2, 3 => Unorm8x4, 4 => Uint32];
        let background =
            wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x2, 2 => Uint16x2, 3 => Unorm8x4, 4 => Uint32];
        let (instance, quads) = (size_of::<Instance>(), ("vs_quad", "fs_quad"));
        let blend = Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING);
        Pipelines {
            backgrounds: pipeline(
                &[Some(&globals), Some(&cells)],
                ("vs_background", "fs_background"),
                size_of::<Background>(),
                &background,
                None,
            ),
            quads: pipeline(&[Some(&globals)], quads, instance, &quad, blend),
            fill: pipeline(&[Some(&globals)], quads, instance, &quad, None),
            globals,
            cells,
        }
    }
}

/// Shelf packer for the glyph atlas, which owns the atlas texture.
struct Atlas {
    device: wgpu::Device,
    queue: wgpu::Queue,
    texture: wgpu::Texture,
    x: u32,
    y: u32,
    shelf_height: u32,
}

impl Atlas {
    fn new(gpu: &Gpu) -> Atlas {
        let texture = new_texture(&gpu.device, "atlas", ATLAS_START, ATLAS_START);
        Atlas { device: gpu.device.clone(), queue: gpu.queue.clone(), texture, x: 0, y: 0, shelf_height: 0 }
    }

    fn reserve(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        let size = self.texture.width();
        if w > size || h > size {
            return None;
        }
        if self.x + w > size {
            self.y += self.shelf_height + 1;
            self.x = 0;
            self.shelf_height = 0;
        }
        if self.y + h > size {
            return None;
        }
        let pos = (self.x, self.y);
        self.x += w + 1;
        self.shelf_height = self.shelf_height.max(h);
        Some(pos)
    }

    /// Copies a `width x height` RGBA bitmap into the atlas; returns its
    /// position there, or None when the atlas is full.
    fn add(&mut self, width: u32, height: u32, rgba: &[u8]) -> Option<[u16; 2]> {
        let (x, y) = loop {
            match self.reserve(width, height) {
                Some(position) => break position,
                None => self.grow()?,
            }
        };
        let destination = wgpu::TexelCopyTextureInfo {
            texture: &self.texture,
            mip_level: 0,
            origin: wgpu::Origin3d { x, y, z: 0 },
            aspect: wgpu::TextureAspect::All,
        };
        let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(width * 4), rows_per_image: None };
        let size = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
        self.queue.write_texture(destination, rgba, layout, size);
        Some([x as u16, y as u16])
    }

    /// Doubles the atlas, keeping its glyphs where they are; None when it is
    /// at its largest.
    fn grow(&mut self) -> Option<()> {
        let old = self.texture.width();
        if old >= ATLAS_MAX {
            return None;
        }
        let texture = new_texture(&self.device, "atlas", old * 2, old * 2);
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_texture(self.texture.as_image_copy(), texture.as_image_copy(), self.texture.size());
        // Glyphs written into the old texture so far land before the copy,
        // and the ones written into the new one after it.
        self.queue.submit([encoder.finish()]);
        self.texture = texture;
        Some(())
    }
}

/// An RGBA texture that can be drawn from, written and copied.
fn new_texture(device: &wgpu::Device, label: &str, width: u32, height: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST | TextureUsages::COPY_SRC,
        view_formats: &[],
    })
}

/// A vertex buffer that grows to fit what is written to it.
#[derive(Default)]
struct Vertices(Option<wgpu::Buffer>);

impl Vertices {
    fn write(&mut self, gpu: &Gpu, data: &[u8]) -> &wgpu::Buffer {
        let size = data.len() as u64;
        if self.0.as_ref().is_none_or(|buffer| buffer.size() < size) {
            self.0 = Some(gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("instances"),
                size: size.next_power_of_two(),
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }
        let buffer = self.0.as_ref().expect("a buffer");
        gpu.queue.write_buffer(buffer, 0, data);
        buffer
    }
}

/// What the renderer keeps for one pane grid between frames.
struct GridCache {
    texture: wgpu::Texture,
    cells: wgpu::BindGroup,
    size: (u16, u16),
    origin: (i32, i32),
    rows: Vec<Vec<Instance>>,
}

impl GridCache {
    fn new(gpu: &Gpu, layout: &wgpu::BindGroupLayout, grid: &Grid) -> GridCache {
        let (cols, rows) = (grid.cols(), grid.rows());
        let texture = new_texture(&gpu.device, "cells", u32::from(cols).max(1), u32::from(rows).max(1));
        let view = texture.create_view(&Default::default());
        let cells = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("cells"),
            layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }],
        });
        GridCache {
            texture,
            cells,
            size: (cols, rows),
            origin: (grid.x, grid.y),
            rows: vec![Vec::new(); rows as usize],
        }
    }
}

/// Draws frames of one pane, or of one UI layer, keeping their glyphs and
/// grids between frames.
pub struct Renderer {
    pub fonts: Fonts,
    pipelines: Arc<Pipelines>,
    globals: wgpu::Buffer,
    /// The globals and the atlas, and the atlas texture they bind.
    bindings: (wgpu::BindGroup, wgpu::Texture),
    atlas: Atlas,
    grids: HashMap<u32, GridCache>,
    quads: Vertices,
    backgrounds: Vertices,
    ascii: Box<[[Option<Glyph>; 128]; 4]>,
    glyphs: HashMap<(u32, Face), Option<Glyph>>,
    clusters: HashMap<(Box<str>, Face), Option<Glyph>>,
    /// The images by their pixels' id, put in the atlas; None when it was full.
    images: HashMap<u64, Option<Glyph>>,
    /// The instance of each underline kind (by `Underline as usize`) for a
    /// cell at (0, 0) in color 0, measured from `fonts`; empty until the
    /// first frame drawn with these fonts.
    underlines: Vec<Instance>,
    upload: Vec<Instance>,
    texels: Vec<[u8; 4]>,
}

/// An opaque color at `alpha`, premultiplied as the compositor takes the
/// window's pixels.
fn premultiply(c: [u8; 4], alpha: u8) -> [u8; 4] {
    let mul = |v: u8| ((u16::from(v) * u16::from(alpha) + 127) / 255) as u8;
    [mul(c[0]), mul(c[1]), mul(c[2]), alpha]
}

/// Arms (left, right, up, down) of the light box-drawing characters, drawn
/// as lines so adjacent cells join without gaps.
fn box_arms(ch: u32) -> Option<[bool; 4]> {
    Some(match ch {
        0x2500 => [true, true, false, false],
        0x2502 => [false, false, true, true],
        0x250C => [false, true, false, true],
        0x2510 => [true, false, false, true],
        0x2514 => [false, true, true, false],
        0x2518 => [true, false, true, false],
        0x251C => [false, true, true, true],
        0x2524 => [true, false, true, true],
        0x252C => [true, true, false, true],
        0x2534 => [true, true, true, false],
        0x253C => [true, true, true, true],
        _ => return None,
    })
}

impl Renderer {
    /// A renderer that draws into targets of `format`.
    pub fn new(gpu: &Gpu, format: TextureFormat, fonts: Fonts) -> Renderer {
        let pipelines = gpu.pipelines(format);
        let globals = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals"),
            size: 32,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let atlas = Atlas::new(gpu);
        let bindings = (bind(gpu, &pipelines, &globals, &atlas.texture), atlas.texture.clone());
        Renderer {
            fonts,
            pipelines,
            globals,
            bindings,
            atlas,
            grids: HashMap::new(),
            quads: Vertices::default(),
            backgrounds: Vertices::default(),
            ascii: Box::new([[None; 128]; 4]),
            glyphs: HashMap::new(),
            clusters: HashMap::new(),
            images: HashMap::new(),
            underlines: Vec::new(),
            upload: Vec::new(),
            texels: Vec::new(),
        }
    }

    /// Switches to fonts of another size or scale: every cached glyph and
    /// grid is drawn again.
    pub fn set_fonts(&mut self, fonts: Fonts) {
        self.fonts = fonts;
        *self.ascii = [[None; 128]; 4];
        self.glyphs.clear();
        self.clusters.clear();
        self.images.clear();
        self.underlines.clear();
        self.grids.clear();
        self.atlas.x = 0;
        self.atlas.y = 0;
        self.atlas.shelf_height = 0;
    }

    pub fn cell_size(&self) -> (u32, u32) {
        (self.fonts.cell_width, self.fonts.cell_height)
    }

    fn glyph(&mut self, ch: u32, face: Face) -> Option<Glyph> {
        if ch < 128 {
            if let Some(glyph) = self.ascii[face][ch as usize] {
                return Some(glyph);
            }
        } else if let Some(glyph) = self.glyphs.get(&(ch, face)) {
            return *glyph;
        }
        let glyph = char::from_u32(ch).and_then(|c| self.fonts.rasterize(c, face)).and_then(|b| self.place(b));
        if ch < 128 {
            self.ascii[face][ch as usize] = glyph;
        } else {
            self.glyphs.insert((ch, face), glyph);
        }
        glyph
    }

    fn cluster_glyph(&mut self, text: &str, face: Face) -> Option<Glyph> {
        if let Some(glyph) = self.clusters.get(&(text.into(), face)) {
            return *glyph;
        }
        let glyph = self.fonts.rasterize_cluster(text, face).and_then(|b| self.place(b));
        self.clusters.insert((text.into(), face), glyph);
        glyph
    }

    /// The glyph of `bitmap`, put in the atlas.
    fn place(&mut self, bitmap: Bitmap) -> Option<Glyph> {
        if bitmap.width == 0 || bitmap.height == 0 {
            // Blank glyphs are cached as empty, not as None, so they are not rasterized again.
            return Some(Glyph { uv: [0, 0], size: [0, 0], offset: [0, 0], colored: false });
        }
        Some(Glyph {
            uv: self.atlas.add(bitmap.width, bitmap.height, &bitmap.rgba)?,
            size: [bitmap.width as u16, bitmap.height as u16],
            offset: [bitmap.left as i16, (self.fonts.baseline - bitmap.top) as i16],
            colored: bitmap.colored,
        })
    }

    /// Draws the underline kinds for the current fonts into the atlas, as
    /// coverage like glyphs.
    fn build_underlines(&mut self) -> Vec<Instance> {
        let metrics = underline::Metrics {
            cell_width: self.fonts.cell_width,
            cell_height: self.fonts.cell_height,
            position: self.fonts.underline_y,
            thickness: self.fonts.underline_thickness as u32,
        };
        let mut underlines = vec![Instance::default(); Underline::Dashed as usize + 1];
        for kind in [Underline::Single, Underline::Double, Underline::Curly, Underline::Dotted, Underline::Dashed] {
            let s = underline::sprite(kind, metrics);
            let rgba: Vec<u8> = s.alpha.iter().flat_map(|&a| [255, 255, 255, a]).collect();
            // The atlas was emptied with the fonts the sprites are measured from.
            let uv = self.atlas.add(s.width, s.height, &rgba).expect("atlas space for the underlines");
            let (pos, size) = ([s.left as i16, s.top as i16], [s.width as u16, s.height as u16]);
            underlines[kind as usize] = Instance { pos, size, uv, color: [0; 4], flags: 0 };
        }
        underlines
    }

    fn rect(x: i32, y: i32, w: i32, h: i32, color: [u8; 4]) -> Instance {
        let clamp = |v: i32| v.clamp(0, i32::from(u16::MAX)) as u16;
        Instance { pos: [x as i16, y as i16], size: [clamp(w), clamp(h)], uv: [0, 0], color, flags: FLAG_RECT }
    }

    /// The instances of `cell` with its top-left corner at (`px`, `py`), in
    /// the cell's colors or all in `over`.
    /// `cluster` is the cell's grapheme cluster when it has the CLUSTER flag.
    fn push_cell(
        &mut self,
        out: &mut Vec<Instance>,
        px: i32,
        py: i32,
        cell: &FrameCell,
        cluster: Option<&str>,
        over: Option<[u8; 4]>,
    ) {
        let (cw, chh) = (self.fonts.cell_width as i32, self.fonts.cell_height as i32);
        let fg = over.unwrap_or(cell.fg);
        // ghostty draws underlines under the glyphs, so that a colored one
        // does not cover the descenders.
        if cell.underline != Underline::None {
            let sprite = self.underlines[cell.underline as usize];
            let pos = [(px + sprite.pos[0] as i32) as i16, (py + sprite.pos[1] as i32) as i16];
            out.push(Instance { pos, color: over.or(cell.underline_color).unwrap_or(cell.fg), ..sprite });
        }
        if let Some([left, right, up, down]) = box_arms(cell.ch) {
            let t = (chh / 16).max(1);
            let (mx, my) = ((cw - t) / 2, (chh - t) / 2);
            if left {
                out.push(Self::rect(px, py + my, mx + t, t, fg));
            }
            if right {
                out.push(Self::rect(px + mx, py + my, cw - mx, t, fg));
            }
            if up {
                out.push(Self::rect(px + mx, py, t, my + t, fg));
            }
            if down {
                out.push(Self::rect(px + mx, py + my, t, chh - my, fg));
            }
        } else if cell.ch > b' ' as u32 {
            let face = face_for(cell.flags & BOLD != 0, cell.flags & ITALIC != 0);
            let glyph = match cluster {
                Some(text) => self.cluster_glyph(text, face),
                None => self.glyph(cell.ch, face),
            };
            if let Some(g) = glyph.filter(|g| g.size[0] > 0) {
                out.push(Instance {
                    pos: [(px + g.offset[0] as i32) as i16, (py + g.offset[1] as i32) as i16],
                    size: g.size,
                    uv: g.uv,
                    color: fg,
                    flags: if g.colored { FLAG_COLORED } else { 0 },
                });
            }
        }
        if cell.flags & STRIKE != 0 {
            let width = if cell.flags & WIDE != 0 { 2 * cw } else { cw };
            out.push(Self::rect(px, py + self.fonts.strike_y, width, self.fonts.underline_thickness, fg));
        }
    }

    fn rebuild_row(&mut self, cache: &mut GridCache, grid: &Grid, y: u16) {
        let (cw, ch) = (self.fonts.cell_width as i32, self.fonts.cell_height as i32);
        let mut out = std::mem::take(&mut cache.rows[y as usize]);
        out.clear();
        let py = grid.y + y as i32 * ch;
        for (x, cell) in grid.row(y).iter().enumerate() {
            if cell.ch != 0 || cell.underline != Underline::None || cell.flags & STRIKE != 0 {
                let cluster = if cell.flags & CLUSTER != 0 { grid.cluster(x as u16, y) } else { None };
                self.push_cell(&mut out, grid.x + x as i32 * cw, py, cell, cluster, None);
            }
        }
        cache.rows[y as usize] = out;
    }

    /// Uploads the dirty background rows of `grid`, (re)creating its cache;
    /// translucent cells take `opacity`.
    fn upload_background(&mut self, gpu: &Gpu, grid: &mut Grid, opacity: u8) {
        let (cols, rows) = (grid.cols(), grid.rows());
        if self.grids.get(&grid.id).is_none_or(|cache| cache.size != (cols, rows)) {
            self.grids.insert(grid.id, GridCache::new(gpu, &self.pipelines.cells, grid));
            grid.mark_dirty();
        }
        let cache = self.grids.get_mut(&grid.id).expect("the grid's cache");
        if cache.origin != (grid.x, grid.y) {
            // Instances are in viewport pixels: a moved grid rebuilds them all.
            cache.origin = (grid.x, grid.y);
            grid.mark_dirty();
        }
        // The dirty rows and the clean ones between them, in one write.
        let Some(first) = (0..rows).find(|&y| grid.is_dirty(y)).filter(|_| cols > 0) else { return };
        let last = (0..rows).rev().find(|&y| grid.is_dirty(y)).expect("a dirty row");
        let texel = |c: &FrameCell| if c.flags & TRANSLUCENT != 0 { premultiply(c.bg, opacity) } else { c.bg };
        self.texels.clear();
        for y in first..=last {
            self.texels.extend(grid.row(y).iter().map(texel));
        }
        let destination = wgpu::TexelCopyTextureInfo {
            texture: &cache.texture,
            mip_level: 0,
            origin: wgpu::Origin3d { x: 0, y: u32::from(first), z: 0 },
            aspect: wgpu::TextureAspect::All,
        };
        let layout =
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(u32::from(cols) * 4), rows_per_image: None };
        let size = wgpu::Extent3d { width: cols.into(), height: u32::from(last - first) + 1, depth_or_array_layers: 1 };
        gpu.queue.write_texture(destination, bytemuck::cast_slice(&self.texels), layout, size);
    }

    /// Draws `frame` into the rectangle `viewport` (x, y, width, height) of
    /// `target`, over what is there, or over the frame's window background
    /// when `clear`, and clears its grids' dirty marks. The frame's
    /// positions are relative to the viewport, and nothing is drawn outside
    /// it.
    pub fn draw(
        &mut self,
        gpu: &Gpu,
        target: &mut Target,
        frame: &mut Frame,
        viewport: (i32, i32, u32, u32),
        clear: bool,
    ) {
        self.grids.retain(|id, _| frame.grids.iter().any(|g| g.id == *id));
        for grid in &mut frame.grids {
            self.upload_background(gpu, grid, frame.opacity);
        }
        if self.underlines.is_empty() {
            self.underlines = self.build_underlines();
        }
        let (vx, vy, vw, vh) = viewport;
        let mut upload = std::mem::take(&mut self.upload);
        upload.clear();
        // The fill of the viewport, drawn first and only when `clear`.
        let [r, g, b, _] = frame.window_bg;
        upload.push(Self::rect(0, 0, vw as i32, vh as i32, [r, g, b, frame.opacity]));
        for grid in &mut frame.grids {
            let mut cache = self.grids.remove(&grid.id).expect("grid cache");
            for y in (0..grid.rows()).filter(|&y| grid.is_dirty(y)) {
                self.rebuild_row(&mut cache, grid, y);
            }
            grid.clear_dirty();
            for row in &cache.rows {
                upload.extend_from_slice(row);
            }
            self.grids.insert(grid.id, cache);
        }
        for image in &frame.images {
            let pixels = &image.pixels;
            let glyph = match self.images.get(&pixels.id) {
                Some(glyph) => *glyph,
                None => {
                    let uv = self.atlas.add(pixels.width, pixels.height, &pixels.rgba);
                    let size = [pixels.width as u16, pixels.height as u16];
                    let glyph = uv.map(|uv| Glyph { uv, size, offset: [0, 0], colored: true });
                    self.images.insert(pixels.id, glyph);
                    glyph
                }
            };
            if let Some(g) = glyph {
                upload.push(Instance {
                    pos: [image.x as i16, image.y as i16],
                    size: g.size,
                    uv: g.uv,
                    color: [255; 4],
                    flags: FLAG_COLORED,
                });
            }
        }
        let (cw, ch) = (self.fonts.cell_width as i32, self.fonts.cell_height as i32);
        for cursor in &frame.cursors {
            let Some(grid) = frame.grids.get(cursor.grid).filter(|g| cursor.x < g.cols() && cursor.y < g.rows()) else {
                continue;
            };
            let (x, y) = (grid.x + cursor.x as i32 * cw, grid.y + cursor.y as i32 * ch);
            let width = if cursor.wide { 2 * cw } else { cw };
            match cursor.style {
                CursorStyle::Block => {
                    upload.push(Self::rect(x, y, width, ch, cursor.color));
                    // Both cells of a wide character, as each draws its own underline.
                    let cells = grid.row(cursor.y)[cursor.x as usize..].iter().take(1 + cursor.wide as usize);
                    for (i, cell) in cells.enumerate() {
                        let column = cursor.x + i as u16;
                        let cluster = if cell.flags & CLUSTER != 0 { grid.cluster(column, cursor.y) } else { None };
                        self.push_cell(&mut upload, x + i as i32 * cw, y, cell, cluster, Some(cursor.text_color));
                    }
                }
                CursorStyle::Underline => upload.push(Self::rect(x, y + ch - 2, width, 2, cursor.color)),
                CursorStyle::Bar => upload.push(Self::rect(x, y, 2, ch, cursor.color)),
                CursorStyle::Lock => {
                    // ghostty renders U+F023 (the Nerd Font lock) in the
                    // cursor color in place of a cursor shape.
                    let lock = FrameCell { ch: 0xF023, fg: cursor.color, ..FrameCell::blank([0; 4]) };
                    self.push_cell(&mut upload, x, y, &lock, None, None);
                }
                CursorStyle::Hollow => {
                    // A 1px outline, like ghostty's block_hollow with cursor_thickness 1.
                    upload.push(Self::rect(x, y, width, 1, cursor.color));
                    upload.push(Self::rect(x, y + ch - 1, width, 1, cursor.color));
                    upload.push(Self::rect(x, y, 1, ch, cursor.color));
                    upload.push(Self::rect(x + width - 1, y, 1, ch, cursor.color));
                }
            }
        }
        for rect in &frame.rects {
            upload.push(Self::rect(rect.x, rect.y, rect.w as i32, rect.h as i32, rect.color));
        }
        let backgrounds: Vec<Background> = frame
            .grids
            .iter()
            .map(|grid| {
                let (x, y, w, h) = grid.pane;
                let e = grid.extend;
                // A grid without cells is all padding.
                let extend = if grid.cols() == 0 || grid.rows() == 0 {
                    0
                } else {
                    e.left as u32 | (e.right as u32) << 1 | (e.up as u32) << 2 | (e.down as u32) << 3
                };
                Background {
                    rect: [x as f32, y as f32, w as f32, h as f32],
                    origin: [grid.x as f32, grid.y as f32],
                    size: [grid.cols(), grid.rows()],
                    pad: premultiply(grid.bg, frame.opacity),
                    extend,
                }
            })
            .collect();

        let (tw, th) = target.size();
        let (left, top) = (vx.max(0), vy.max(0));
        let (right, bottom) =
            (vx.saturating_add_unsigned(vw).min(tw as i32), vy.saturating_add_unsigned(vh).min(th as i32));
        if right > left && bottom > top {
            let origin_and_size = [vx as f32, vy as f32, tw as f32, th as f32, cw as f32, ch as f32, 0.0, 0.0];
            gpu.queue.write_buffer(&self.globals, 0, bytemuck::cast_slice(&origin_and_size));
            if self.bindings.1 != self.atlas.texture {
                self.bindings =
                    (bind(gpu, &self.pipelines, &self.globals, &self.atlas.texture), self.atlas.texture.clone());
            }
            // The viewport covers the target: clearing all of it fills the viewport.
            let covers = (left, top, right, bottom) == (0, 0, tw as i32, th as i32);
            let load = if clear && covers {
                wgpu::LoadOp::Clear(color(premultiply(frame.window_bg, frame.opacity)))
            } else if target.fresh {
                wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
            } else {
                wgpu::LoadOp::Load
            };
            target.fresh = false;
            let quads = self.quads.write(gpu, bytemuck::cast_slice(&upload));
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("frame"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &target.view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_scissor_rect(left as u32, top as u32, (right - left) as u32, (bottom - top) as u32);
                pass.set_bind_group(0, &self.bindings.0, &[]);
                pass.set_vertex_buffer(0, quads.slice(..));
                if clear && !covers {
                    pass.set_pipeline(&self.pipelines.fill);
                    pass.draw(0..4, 0..1);
                }
                if !backgrounds.is_empty() {
                    let buffer = self.backgrounds.write(gpu, bytemuck::cast_slice(&backgrounds));
                    pass.set_pipeline(&self.pipelines.backgrounds);
                    pass.set_vertex_buffer(0, buffer.slice(..));
                    for (i, grid) in (0..).zip(&frame.grids) {
                        pass.set_bind_group(1, &self.grids[&grid.id].cells, &[]);
                        pass.draw(0..4, i..i + 1);
                    }
                }
                if upload.len() > 1 {
                    pass.set_pipeline(&self.pipelines.quads);
                    pass.set_vertex_buffer(0, quads.slice(..));
                    pass.draw(0..4, 1..upload.len() as u32);
                }
            }
            gpu.queue.submit([encoder.finish()]);
        }
        self.upload = upload;
    }
}

/// The bind group of the globals and the atlas `texture`.
fn bind(gpu: &Gpu, pipelines: &Pipelines, globals: &wgpu::Buffer, texture: &wgpu::Texture) -> wgpu::BindGroup {
    let view = texture.create_view(&Default::default());
    gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("globals"),
        layout: &pipelines.globals,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: globals.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
        ],
    })
}

fn color(c: [u8; 4]) -> wgpu::Color {
    let [r, g, b, a] = c.map(|v| f64::from(v) / 255.0);
    wgpu::Color { r, g, b, a }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_are_premultiplied_by_the_opacity() {
        assert_eq!(premultiply([40, 44, 52, 255], 255), [40, 44, 52, 255]);
        assert_eq!(premultiply([40, 44, 52, 255], 204), [32, 35, 42, 204]);
        assert_eq!(premultiply([255, 0, 128, 255], 0), [0, 0, 0, 0]);
    }

    #[test]
    fn a_full_atlas_grows_and_keeps_its_glyphs() {
        let gpu = Gpu::new(None).expect("a GPU");
        let mut atlas = Atlas::new(&gpu);
        let (a, b) = ([1, 2, 3, 4].repeat(300 * 300), [5, 6, 7, 8].repeat(300 * 300));
        assert_eq!(atlas.add(300, 300, &a), Some([0, 0]));
        // Neither beside nor below the first in 512 x 512.
        assert_eq!(atlas.add(300, 300, &b), Some([0, 301]));
        assert_eq!(atlas.texture.width(), 1024);
        let pixels = Target::new(atlas.texture.clone(), None).pixels(&gpu);
        let at = |x: usize, y: usize| &pixels[(y * 1024 + x) * 4..][..4];
        assert_eq!((at(0, 0), at(299, 299), at(300, 0)), (&[1, 2, 3, 4][..], &[1, 2, 3, 4][..], &[0; 4][..]));
        assert_eq!((at(0, 301), at(299, 600), at(0, 300)), (&[5, 6, 7, 8][..], &[5, 6, 7, 8][..], &[0; 4][..]));
    }

    // An image is drawn at its own size, each premultiplied pixel blended
    // over what is under it.
    #[test]
    fn an_image_is_drawn_pixel_for_pixel() {
        use crate::frame::{Image, Pixels};
        let gpu = Gpu::new(None).expect("a GPU");
        let fonts = Fonts::new(font::DEFAULT_FAMILY, 12.0, 1.0).expect("the bundled font");
        let mut renderer = Renderer::new(&gpu, TextureFormat::Rgba8Unorm, fonts);
        let mut target = Target::offscreen(&gpu, 8, 8);
        let mut frame = Frame::new([0, 0, 0, 255], 255);
        // Red, green at half alpha, blue and nothing, on black.
        let rgba = [[255, 0, 0, 255], [0, 128, 0, 128], [0, 0, 255, 255], [0, 0, 0, 0]].concat();
        frame.images.push(Image { x: 3, y: 2, pixels: Arc::new(Pixels::new(2, 2, rgba)) });
        renderer.draw(&gpu, &mut target, &mut frame, (0, 0, 8, 8), true);
        let pixels = target.pixels(&gpu);
        let at = |x: usize, y: usize| <[u8; 4]>::try_from(&pixels[(y * 8 + x) * 4..][..4]).unwrap();
        assert_eq!([at(3, 2), at(4, 2), at(3, 3), at(4, 3)], [[255, 0, 0, 255], [0, 128, 0, 255], [0, 0, 255, 255], [0, 0, 0, 255]]);
        assert_eq!([at(2, 2), at(5, 2), at(3, 4)], [[0, 0, 0, 255]; 3]);
    }
}
