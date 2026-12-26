//! Painting with WebRender into a GL texture that egui then displays.
//!
//! WebRender and egui's `glow` backend share one OpenGL context, so there is a
//! single graphics stack (no wgpu).

use eframe::egui;
use eframe::glow::{self, HasContext};
use gleam::gl;
use rz_layout::{DisplayList, FontId, Fonts, Item, Rect, Source};
use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use webrender::{RenderApi, Renderer, Transaction, WebRenderOptions};
use webrender_api::units::*;
use webrender_api::*;

struct Notifier(mpsc::Sender<()>, egui::Context);

impl RenderNotifier for Notifier {
    fn clone(&self) -> Box<dyn RenderNotifier> {
        Box::new(Notifier(self.0.clone(), self.1.clone()))
    }
    fn wake_up(&self, _: bool) {}
    fn new_frame_ready(&self, _: DocumentId, _: FramePublishId, _: &FrameReadyParams) {
        let _ = self.0.send(());
        self.1.request_repaint();
    }
}

/// A decoded image in premultiplied BGRA.
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    pub pixels: Arc<Vec<u8>>,
    /// Distinguishes successive contents (canvas redraws).
    pub revision: u64,
}

pub struct Painter {
    renderer: Option<Renderer>,
    api: RenderApi,
    document: DocumentId,
    ready: mpsc::Receiver<()>,
    fonts: Arc<Mutex<Fonts>>,
    font_keys: HashMap<FontId, FontKey>,
    instances: HashMap<(FontId, u32), FontInstanceKey>,
    images: HashMap<Source, (ImageKey, u64)>,
    gl: Arc<glow::Context>,
    fbo: glow::Framebuffer,
    texture: glow::Texture,
    texture_id: Option<egui::TextureId>,
    size: (i32, i32),
    epoch: u32,
}

type ProcAddress = dyn Fn(&CStr) -> *const c_void + Send + Sync;

fn load_gleam(get: &ProcAddress) -> Rc<dyn gl::Gl> {
    let load = |name: &str| std::ffi::CString::new(name).map_or(std::ptr::null(), |n| get(&n));
    // SAFETY: the loader resolves symbols of the current context, which is the
    // one these functions are called on (the UI thread's).
    let probe = unsafe { gl::GlFns::load_with(load) };
    if probe.get_string(gl::VERSION).starts_with("OpenGL ES") {
        // SAFETY: as above.
        unsafe { gl::GlesFns::load_with(load) }
    } else {
        probe
    }
}

/// Set while painting a light page under the dark theme.
static DARKEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Invert lightness and keep the hue, so that white becomes near black.
fn darkened(c: rz_css::Color) -> rz_css::Color {
    let shift = 255 - i32::from(c.r.max(c.g).max(c.b)) - i32::from(c.r.min(c.g).min(c.b));
    let map = |v: u8| (27 + (i32::from(v) + shift).clamp(0, 255) * 203 / 255) as u8;
    rz_css::Color { r: map(c.r), g: map(c.g), b: map(c.b), a: c.a }
}

/// For a large pale shape on a page whose light colours are being inverted, a
/// copy darkened to match. Small images are icons, which stay pale.
/// Pixels are premultiplied BGRA.
fn sunk(pixels: &[u8]) -> Option<Vec<u8>> {
    let grey = |p: &[u8]| p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2]) <= 24;
    let pale = |p: &[u8]| grey(p) && u32::from(p[0].min(p[1]).min(p[2])) * 10 >= u32::from(p[3]) * 9;
    let total = pixels.len() / 4;
    let shown = pixels.chunks_exact(4).filter(|p| p[3] > 0).count();
    let light = pixels.chunks_exact(4).filter(|p| p[3] > 0 && pale(p)).count();
    // Some transparency, so that pictures on white are left alone.
    if total < 4000 || shown * 20 > total * 19 || light * 10 < shown * 9 {
        return None;
    }
    let mut out = pixels.to_vec();
    for p in out.chunks_exact_mut(4).filter(|p| p[3] > 0 && grey(p)) {
        let a = u32::from(p[3]);
        for c in 0..3 {
            let inverted = 255 - u32::from(p[c]).min(a) * 255 / a;
            p[c] = ((27 + inverted * 203 / 255) * a / 255) as u8;
        }
    }
    Some(out)
}

/// The average colour of the part of a background tile that shows, if that
/// part is a plain pale surface such as a button gradient. `area` and `tile`
/// are in page pixels, `from` is where one copy of the tile starts.
fn pale_surface(bitmap: &Bitmap, from: (f32, f32), tile: (f32, f32), area: Rect) -> Option<rz_css::Color> {
    let (width, height) = (bitmap.width as usize, bitmap.height as usize);
    let (mut sum, mut pale) = ([0u32; 3], 0u32);
    const STEPS: u32 = 16;
    for i in 0..STEPS {
        for j in 0..STEPS {
            let at = |start: f32, len: f32, origin: f32, step: f32, k: u32, size: usize| {
                let point = start + len * (k as f32 + 0.5) / STEPS as f32;
                (((point - origin).rem_euclid(step) / step * size as f32) as usize).min(size.saturating_sub(1))
            };
            let x = at(area.x, area.w, from.0, tile.0, i, width);
            let y = at(area.y, area.h, from.1, tile.1, j, height);
            let p = bitmap.pixels.get((y * width + x) * 4..(y * width + x) * 4 + 4)?;
            let (low, high) = (p[0].min(p[1]).min(p[2]), p[0].max(p[1]).max(p[2]));
            if p[3] == 255 && low >= 200 && high - low <= 24 {
                pale += 1;
                for c in 0..3 {
                    sum[c] += u32::from(p[c]);
                }
            }
        }
    }
    if pale * 10 < STEPS * STEPS * 9 {
        return None;
    }
    let mean = |c: usize| (sum[c] / pale) as u8;
    Some(rz_css::Color { r: mean(2), g: mean(1), b: mean(0), a: 255 })
}

/// For a flat logo on an opaque white ground, a copy with the ground removed,
/// so that it does not sit in a white box on a darkened page. Photographs and
/// pictures with many colours are left alone. Pixels are premultiplied BGRA.
fn unboxed(pixels: &[u8], width: usize) -> Option<Vec<u8>> {
    let total = pixels.len() / 4;
    if width == 0 || total < 4000 {
        return None;
    }
    let white = |p: &[u8]| p[3] == 255 && p[0].min(p[1]).min(p[2]) >= 250;
    let height = total / width;
    let edge = |i: usize| i < width || i >= total - width || i % width == 0 || i % width == width - 1;
    let border = 2 * (width + height);
    let white_border = pixels.chunks_exact(4).enumerate().filter(|(i, p)| edge(*i) && white(p)).count();
    let ground = pixels.chunks_exact(4).filter(|p| white(p)).count();
    if white_border * 100 < border.saturating_sub(4) * 75 || ground * 2 < total {
        return None;
    }
    let colours: std::collections::HashSet<_> = pixels.chunks_exact(4).map(|p| (p[0] >> 5, p[1] >> 5, p[2] >> 5)).collect();
    if colours.len() > 48 {
        return None;
    }
    let mut out = pixels.to_vec();
    for p in out.chunks_exact_mut(4) {
        let low = p[0].min(p[1]).min(p[2]);
        if white(p) {
            p.fill(0);
        } else if low > 200 {
            // A soft edge: take the white out of it.
            let alpha = 255 - low;
            for c in 0..3 {
                p[c] -= low;
            }
            p[3] = alpha;
        }
    }
    Some(out)
}

/// For a logo or icon drawn in dark ink on a transparent ground, a copy with
/// that ink made light. `None` for other images, photographs included.
/// Pixels are premultiplied BGRA.
fn lifted(pixels: &[u8]) -> Option<Vec<u8>> {
    let ink = |p: &[u8]| {
        let (low, high) = (p[0].min(p[1]).min(p[2]), p[0].max(p[1]).max(p[2]));
        p[3] > 0 && u32::from(high) * 2 <= u32::from(p[3]) && high - low <= 40
    };
    let total = pixels.len() / 4;
    let shown = pixels.chunks_exact(4).filter(|p| p[3] > 0).count();
    let dark = pixels.chunks_exact(4).filter(|p| ink(p)).count();
    // A quarter or more must be see-through, and most of the rest dark.
    if total == 0 || shown * 4 > total * 3 || dark == 0 || dark * 12 < shown {
        return None;
    }
    let mut out = pixels.to_vec();
    for p in out.chunks_exact_mut(4).filter(|p| ink(p)) {
        for c in 0..3 {
            // Black becomes near white; mid grey stays readably grey.
            p[c] = (u32::from(p[3] - p[c].min(p[3]) / 2) * 230 / 255) as u8;
        }
    }
    Some(out)
}

fn color(c: rz_css::Color) -> ColorF {
    let c = if DARKEN.load(std::sync::atomic::Ordering::Relaxed) { darkened(c) } else { c };
    ColorF::from(ColorU::new(c.r, c.g, c.b, c.a))
}

impl Painter {
    pub fn new(cc: &eframe::CreationContext, frame_fonts: Arc<Mutex<Fonts>>) -> Result<Painter, String> {
        let glow_ctx = cc.gl.clone().ok_or("no OpenGL context")?;
        let get = cc.get_proc_address.clone().ok_or("no GL loader")?;
        let gleam = load_gleam(&*get);
        let (tx, ready) = mpsc::channel();
        let notifier = Box::new(Notifier(tx, cc.egui_ctx.clone()));
        let options = WebRenderOptions { clear_color: ColorF::WHITE, ..Default::default() };
        let (renderer, sender) = webrender::create_webrender_instance(gleam, notifier, options, None).map_err(|e| format!("WebRender: {e:?}"))?;
        let api = sender.create_api();
        let document = api.add_document(DeviceIntSize::new(1, 1));
        // SAFETY: the context is current during app creation.
        let (fbo, texture) = unsafe {
            let fbo = glow_ctx.create_framebuffer()?;
            let texture = glow_ctx.create_texture()?;
            allocate(&glow_ctx, fbo, texture, 1, 1);
            (fbo, texture)
        };
        Ok(Painter {
            renderer: Some(renderer),
            api,
            document,
            ready,
            fonts: frame_fonts,
            font_keys: HashMap::new(),
            instances: HashMap::new(),
            images: HashMap::new(),
            gl: glow_ctx,
            fbo,
            texture,
            texture_id: None,
            size: (1, 1),
            epoch: 0,
        })
    }

    fn font(&mut self, txn: &mut Transaction, font: FontId, px: f32) -> FontInstanceKey {
        let size = (px * 4.0).round() as u32;
        if let Some(&k) = self.instances.get(&(font, size)) {
            return k;
        }
        let key = match self.font_keys.get(&font) {
            Some(&k) => k,
            None => {
                let k = self.api.generate_font_key();
                let fonts = self.fonts.lock().unwrap_or_else(|e| e.into_inner());
                let face = fonts.face(font);
                txn.add_raw_font(k, face.data.to_vec(), face.index);
                self.font_keys.insert(font, k);
                k
            }
        };
        let instance = self.api.generate_font_instance_key();
        // Grey anti-aliasing: the page is a texture, so subpixel colours would fringe.
        let options = FontInstanceOptions { render_mode: FontRenderMode::Alpha, ..Default::default() };
        txn.add_font_instance(instance, key, size as f32 / 4.0, Some(options), None, Vec::new());
        self.instances.insert((font, size), instance);
        instance
    }

    fn sync_images(&mut self, txn: &mut Transaction, images: &HashMap<Source, Bitmap>) {
        self.images.retain(|node, (key, _)| {
            let keep = images.contains_key(node);
            if !keep {
                txn.delete_image(*key);
            }
            keep
        });
        let dark = rz_css::DARK.load(std::sync::atomic::Ordering::Relaxed);
        for (node, bitmap) in images {
            // The theme is part of the revision: dark ink is redrawn light.
            let inverting = DARKEN.load(std::sync::atomic::Ordering::Relaxed);
            let revision = bitmap.revision | u64::from(dark) << 63 | u64::from(inverting) << 62;
            if self.images.get(node).is_some_and(|(_, r)| *r == revision) {
                continue;
            }
            if let Some((old, _)) = self.images.remove(node) {
                txn.delete_image(old);
            }
            let key = self.api.generate_image_key();
            let size = DeviceIntSize::new(bitmap.width as i32, bitmap.height as i32);
            let descriptor = ImageDescriptor::new(size.width, size.height, ImageFormat::BGRA8, ImageDescriptorFlags::empty());
            let adapted = inverting
                .then(|| sunk(&bitmap.pixels).or_else(|| unboxed(&bitmap.pixels, bitmap.width as usize)))
                .flatten()
                .or_else(|| dark.then(|| lifted(&bitmap.pixels)).flatten());
            let pixels = adapted.map_or_else(|| bitmap.pixels.clone(), Arc::new);
            txn.add_image(key, descriptor, ImageData::Raw(pixels), None);
            self.images.insert(node.clone(), (key, revision));
        }
    }

    /// The id egui knows the render target by.
    pub fn texture_id(&mut self, frame: &mut eframe::Frame) -> egui::TextureId {
        *self.texture_id.get_or_insert_with(|| frame.register_native_glow_texture(self.texture))
    }

    /// Forget images belonging to a previous page.
    pub fn reset_images(&mut self) {
        let mut txn = Transaction::new();
        for (_, (key, _)) in self.images.drain() {
            txn.delete_image(key);
        }
        self.api.send_transaction(self.document, txn);
    }

    /// Render the part of `list` scrolled to `scroll` into the texture.
    /// `size` is in device pixels; `scale` is device pixels per CSS pixel.
    pub fn paint(&mut self, list: &DisplayList, images: &HashMap<Source, Bitmap>, scroll: f32, size: (i32, i32), scale: f32) {
        // Pages that are dark already, with their own style, are left alone.
        let b = list.background;
        let light = u32::from(b.r) * 3 + u32::from(b.g) * 6 + u32::from(b.b) > 1280;
        DARKEN.store(light && rz_css::DARK.load(std::sync::atomic::Ordering::Relaxed), std::sync::atomic::Ordering::Relaxed);
        let size = (size.0.clamp(1, 16384), size.1.clamp(1, 16384));
        if size != self.size {
            // SAFETY: called from the UI thread with its context current.
            unsafe { allocate(&self.gl, self.fbo, self.texture, size.0, size.1) };
            self.size = size;
        }
        let pipeline = PipelineId(0, 0);
        let mut txn = Transaction::new();
        self.sync_images(&mut txn, images);

        let device = DeviceIntRect::from_size(DeviceIntSize::new(size.0, size.1));
        txn.set_document_view(device);
        let mut builder = DisplayListBuilder::new(pipeline);
        builder.begin();
        let root = SpatialId::root_scroll_node(pipeline);
        // The current coordinate system, and its origin in page device pixels.
        let frame = std::cell::Cell::new((root, 0.0f32, 0.0f32));
        let everything = LayoutRect::from_size(LayoutSize::new(size.0 as f32, size.1 as f32));
        let to_device = |r: Rect| {
            let (_, ox, oy) = frame.get();
            LayoutRect::from_origin_and_size(
                LayoutPoint::new(r.x * scale - ox, (r.y - scroll) * scale - oy),
                LayoutSize::new(r.w * scale, r.h * scale),
            )
        };
        let common = |clip: LayoutRect, chain: ClipChainId| CommonItemProperties {
            clip_rect: clip,
            clip_chain_id: chain,
            spatial_id: frame.get().0,
            flags: PrimitiveFlags::default(),
        };
        builder.push_rect(&common(everything, ClipChainId::INVALID), everything, color(list.background));
        // Inside a transform, coordinates are relative to its centre.
        let everything = LayoutRect::from_origin_and_size(LayoutPoint::new(-1e6, -1e6), LayoutSize::new(2e6, 2e6));

        // The clip chain of each enclosing overflow clip.
        let mut clips: Vec<ClipChainId> = vec![ClipChainId::INVALID];
        // For each open clip or transform, the frame to return to.
        let mut frames: Vec<Option<(SpatialId, f32, f32)>> = Vec::new();
        let viewport_top = scroll - 64.0;
        let viewport_bottom = scroll + size.1 as f32 / scale + 64.0;
        let visible = |r: &Rect| r.y + r.h >= viewport_top && r.y <= viewport_bottom;
        let corners = |r: &[f32; 4]| BorderRadius {
            top_left: LayoutSize::new(r[0] * scale, r[0] * scale),
            top_right: LayoutSize::new(r[1] * scale, r[1] * scale),
            bottom_right: LayoutSize::new(r[2] * scale, r[2] * scale),
            bottom_left: LayoutSize::new(r[3] * scale, r[3] * scale),
        };
        // `chain` further restricted to a rounded rectangle.
        let rounded = |builder: &mut DisplayListBuilder, chain: ClipChainId, bounds: LayoutRect, radius: &[f32; 4]| {
            let parent = (chain != ClipChainId::INVALID).then_some(chain);
            let id = if radius.iter().any(|&r| r > 0.0) {
                builder.define_clip_rounded_rect(frame.get().0, ComplexClipRegion::new(bounds, corners(radius), ClipMode::Clip))
            } else {
                builder.define_clip_rect(frame.get().0, bounds)
            };
            builder.define_clip_chain(parent, [id])
        };
        for item in &list.items {
            let chain = *clips.last().expect("root clip is never popped");
            match item {
                Item::Rect { rect, color: c, radius } if visible(rect) => {
                    let bounds = to_device(*rect);
                    let chain = if radius.iter().any(|&r| r > 0.0) { rounded(&mut builder, chain, bounds, radius) } else { chain };
                    builder.push_rect(&common(everything, chain), bounds, color(*c));
                }
                Item::Border { rect, widths, colors, dash, radius } if visible(rect) => {
                    let bounds = to_device(*rect);
                    let side = |i: usize| BorderSide {
                        color: color(colors[i]),
                        style: match (widths[i] > 0.0, dash[i]) {
                            (false, _) => BorderStyle::None,
                            (true, 1) => BorderStyle::Dashed,
                            (true, 2) => BorderStyle::Dotted,
                            _ => BorderStyle::Solid,
                        },
                    };
                    let details = BorderDetails::Normal(NormalBorder {
                        top: side(0),
                        right: side(1),
                        bottom: side(2),
                        left: side(3),
                        radius: corners(radius),
                        do_aa: true,
                    });
                    let w = LayoutSideOffsets::new(widths[0] * scale, widths[1] * scale, widths[2] * scale, widths[3] * scale);
                    builder.push_border(&common(everything, chain), bounds, w, details);
                }
                Item::Shadow { rect, shadow, radius } if visible(rect) => {
                    let grow = (shadow.blur * 2.0 + shadow.spread.abs() + shadow.dx.abs() + shadow.dy.abs()) * scale;
                    let bounds = to_device(*rect);
                    builder.push_box_shadow(
                        &common(bounds.inflate(grow, grow), chain),
                        bounds,
                        LayoutVector2D::new(shadow.dx * scale, shadow.dy * scale),
                        color(shadow.color),
                        shadow.blur * scale,
                        shadow.spread * scale,
                        BorderRadius::uniform(radius * scale),
                        BorderRadius::uniform(radius * scale),
                        BoxShadowClipMode::Outset,
                    );
                }
                Item::Text { rect, baseline, font, size: px, color: c, glyphs, .. } if visible(rect) && *px > 0.0 => {
                    let instance = self.font(&mut txn, *font, px * scale);
                    let y = (rect.y + baseline - scroll) * scale;
                    let glyphs: Vec<GlyphInstance> = glyphs
                        .iter()
                        .map(|g| {
                            let (_, ox, oy) = frame.get();
                            GlyphInstance { index: g.index, point: LayoutPoint::new((rect.x + g.x) * scale - ox, (y + g.y * scale).round() - oy) }
                        })
                        .collect();
                    // Glyphs may overhang their advance box.
                    let bounds = to_device(*rect).inflate(px * scale, px * scale / 2.0);
                    builder.push_text(&common(bounds, chain), bounds, &glyphs, instance, color(*c), None);
                }
                Item::Gradient { rect, radius, line, radial, stops, repeating } if visible(rect) => {
                    let bounds = to_device(*rect);
                    let chain = if radius.iter().any(|&r| r > 0.0) { rounded(&mut builder, chain, bounds, radius) } else { chain };
                    let stops = stops.iter().map(|&(offset, c)| GradientStop { offset, color: color(c) }).collect();
                    let extend = if *repeating { ExtendMode::Repeat } else { ExtendMode::Clamp };
                    let point = |p: (f32, f32)| LayoutPoint::new(p.0 * scale, p.1 * scale);
                    let (size, none) = (bounds.size(), LayoutSize::zero());
                    match radial {
                        Some((center, (rx, ry))) => {
                            let gradient = builder.create_radial_gradient(point(*center), LayoutSize::new(rx * scale, ry * scale), stops, extend);
                            builder.push_radial_gradient(&common(everything, chain), bounds, gradient, size, none);
                        }
                        None => {
                            let gradient = builder.create_gradient(point(line.0), point(line.1), stops, extend);
                            builder.push_gradient(&common(everything, chain), bounds, gradient, size, none);
                        }
                    }
                }
                Item::Image { rect, area, tile, source } if visible(area) => {
                    let Some(&(key, _)) = self.images.get(source) else { continue };
                    let (bounds, clip) = (to_device(*rect), to_device(*area));
                    match tile {
                        None => builder.push_image(&common(clip, chain), bounds, ImageRendering::Auto, AlphaType::PremultipliedAlpha, key, ColorF::WHITE),
                        Some((w, h)) => {
                            let (w, h) = (*w, *h);
                            // Start a whole number of tiles before the area.
                            let back = |at: f32, from: f32, step: f32| at - ((at - from) / step).ceil().max(0.0) * step;
                            let x = back(rect.x, area.x, w);
                            let y = back(rect.y, area.y, h);
                            // A pale gradient under darkened text would hide it.
                            let surface = DARKEN.load(std::sync::atomic::Ordering::Relaxed).then(|| images.get(source)).flatten().and_then(|b| pale_surface(b, (x, y), (w, h), *area));
                            if let Some(surface) = surface {
                                builder.push_rect(&common(clip, chain), clip, color(surface));
                                continue;
                            }
                            let whole = to_device(Rect { x, y, w: area.x + area.w - x, h: area.y + area.h - y });
                            builder.push_repeating_image(
                                &common(clip, chain),
                                whole,
                                LayoutSize::new(w * scale, h * scale),
                                LayoutSize::zero(),
                                ImageRendering::Auto,
                                AlphaType::PremultipliedAlpha,
                                key,
                                ColorF::WHITE,
                            );
                        }
                    }
                }
                Item::PushClip { rect, radius } => {
                    let next = rounded(&mut builder, chain, to_device(*rect), radius);
                    clips.push(next);
                    frames.push(None);
                }
                Item::PushTransform { rect, matrix: [a, b, c, d] } => {
                    let parent = frame.get();
                    let bounds = to_device(*rect);
                    let centre = bounds.center();
                    let matrix = LayoutTransform::new(*a, *b, 0.0, 0.0, *c, *d, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0);
                    let spatial = builder.push_reference_frame(
                        centre,
                        parent.0,
                        TransformStyle::Flat,
                        PropertyBinding::Value(matrix),
                        ReferenceFrameKind::Transform { is_2d_scale_translation: false, should_snap: false, paired_with_perspective: false },
                    );
                    frame.set((spatial, parent.1 + centre.x, parent.2 + centre.y));
                    clips.push(chain);
                    frames.push(Some(parent));
                }
                Item::Frame { .. } => {}
                Item::PopClip => {
                    if let Some(entry) = frames.pop() {
                        clips.pop();
                        if let Some(parent) = entry {
                            builder.pop_reference_frame();
                            frame.set(parent);
                        }
                    }
                }
                _ => {}
            }
        }

        self.epoch += 1;
        txn.set_root_pipeline(pipeline);
        txn.set_display_list(Epoch(self.epoch), builder.end());
        txn.generate_frame(u64::from(self.epoch), true, false, RenderReasons::empty());
        while self.ready.try_recv().is_ok() {}
        self.api.send_transaction(self.document, txn);
        if self.ready.recv_timeout(Duration::from_millis(500)).is_err() {
            log::warn!("WebRender did not produce a frame in time");
        }

        let Some(renderer) = self.renderer.as_mut() else { return };
        // SAFETY: the context is current; WebRender records the bound
        // framebuffer as its render target at the start of the frame.
        unsafe { self.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbo)) };
        renderer.update();
        if let Err(e) = renderer.render(DeviceIntSize::new(size.0, size.1), 0) {
            log::error!("WebRender render failed: {e:?}");
        }
        renderer.flush_pipeline_info();
        // SAFETY: restores the window framebuffer for egui.
        unsafe { self.gl.bind_framebuffer(glow::FRAMEBUFFER, None) };
    }

    /// Read the rendered page back (for `--screenshot`), top row first.
    pub fn read_pixels(&self) -> (u32, u32, Vec<u8>) {
        let (w, h) = self.size;
        let mut data = vec![0u8; w as usize * h as usize * 4];
        // SAFETY: the buffer holds exactly w*h RGBA pixels.
        unsafe {
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbo));
            self.gl.read_pixels(0, 0, w, h, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut data)));
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        }
        let row = w as usize * 4;
        let flipped: Vec<u8> = data.chunks_exact(row).rev().flatten().copied().collect();
        (w as u32, h as u32, flipped)
    }

    pub fn shut_down(&mut self) {
        if let Some(r) = self.renderer.take() {
            self.api.shut_down(true);
            r.deinit();
        }
    }
}

/// (Re)allocate the colour and depth storage behind `fbo`.
///
/// # Safety
/// The GL context owning `fbo` and `texture` must be current.
unsafe fn allocate(gl: &glow::Context, fbo: glow::Framebuffer, texture: glow::Texture, w: i32, h: i32) {
    // SAFETY: guaranteed by the caller.
    unsafe {
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, w, h, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(None));
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::NEAREST as i32);
        gl.bind_texture(glow::TEXTURE_2D, None);
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(texture), 0);
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
    }
}

#[cfg(test)]
mod tests {
    use super::unboxed;

    #[test]
    fn a_flat_logo_loses_its_white_box() {
        let (white, blue) = ([255u8; 4], [244u8, 133, 66, 255]);
        let mut logo = vec![white; 100 * 100];
        logo[50 * 100 + 50] = blue;
        let out = unboxed(&logo.concat(), 100).unwrap();
        assert_eq!(out[3], 0);
        assert_eq!(out[(50 * 100 + 50) * 4..][..4], blue);
        // A photograph has many colours.
        for (i, p) in logo.iter_mut().enumerate().filter(|(i, _)| (2000..6000).contains(i)) {
            *p = [(i % 251) as u8, (i % 83 * 3) as u8, (i / 40) as u8, 255];
        }
        assert!(unboxed(&logo.concat(), 100).is_none());
    }

    use super::lifted;

    #[test]
    fn only_dark_ink_on_transparency_is_lightened() {
        let (clear, black, grey, red) = ([0u8; 4], [0, 0, 0, 255], [110, 99, 89, 255], [0, 0, 200, 255]);
        let icon = |ink: [u8; 4]| [clear, ink, ink, clear].concat();
        assert_eq!(lifted(&icon(black)).unwrap()[4..8], [230, 230, 230, 255]);
        assert!(lifted(&icon(grey)).unwrap()[4] > 160);
        // Dark lettering beside a coloured mark is lightened; the mark is not.
        let logo = [clear, red, red, black].concat();
        let out = lifted(&logo).unwrap();
        assert_eq!((&out[4..8], out[12]), (&red[..], 230));
        // Coloured marks and opaque pictures are left as they are.
        assert!(lifted(&icon(red)).is_none());
        assert!(lifted(&[black, black].concat()).is_none());
    }
}
