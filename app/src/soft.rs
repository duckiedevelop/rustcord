//! CPU renderer: winit window + softbuffer + a small triangle rasterizer for egui meshes.
//! The GPU driver's OpenGL/D3D context alone costs ~70 MB here; this whole path costs a few MB.
//! egui only repaints on input or when asked, so idle CPU stays at zero.
use egui::epaint::{ClippedPrimitive, ImageData, Primitive, TextureId, Vertex, textures::TexturesDelta};
use egui::{TextureFilter, ViewportCommand, ViewportId};
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::rc::Rc;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::{Window, WindowAttributes, WindowId};

pub trait App {
	fn ui(&mut self, ui: &mut egui::Ui);
	fn exit(&mut self, ctx: &egui::Context);
}

struct Win {
	window: Rc<Window>,
	surface: softbuffer::Surface<Rc<Window>, Rc<Window>>,
	state: egui_winit::State,
}

struct Host<A> {
	ctx: egui::Context,
	app: A,
	attrs: WindowAttributes,
	win: Option<Win>,
	raster: Raster,
	repaint_at: Option<Instant>,
	clear: u32,
}

pub fn run<A: App>(attrs: WindowAttributes, clear: egui::Color32, make: impl FnOnce(&egui::Context) -> A) -> Result<(), winit::error::EventLoopError> {
	let el = EventLoop::<Instant>::with_user_event().build()?;
	let ctx = egui::Context::default();
	let proxy = el.create_proxy();
	ctx.set_request_repaint_callback(move |info| {
		let _ = proxy.send_event(Instant::now() + info.delay.min(Duration::from_secs(3600)));
	});
	let app = make(&ctx);
	let [r, g, b, _] = clear.to_array();
	let mut host = Host { ctx, app, attrs, win: None, raster: Raster::default(), repaint_at: None, clear: u32::from_be_bytes([0, r, g, b]) };
	el.run_app(&mut host)
}

impl<A: App> Host<A> {
	fn schedule(&mut self, at: Instant) {
		self.repaint_at = Some(self.repaint_at.map_or(at, |t| t.min(at)));
	}

	fn paint(&mut self, el: &ActiveEventLoop) {
		let Some(w) = &mut self.win else { return };
		let raw = w.state.take_egui_input(&w.window);
		let app = &mut self.app;
		let out = self.ctx.run_ui(raw, |ui| app.ui(ui));
		w.state.handle_platform_output(&w.window, out.platform_output);
		let mut close = false;
		let mut delay = None;
		if let Some(vo) = out.viewport_output.get(&ViewportId::ROOT) {
			close = vo.commands.iter().any(|c| matches!(c, ViewportCommand::Close));
			if vo.repaint_delay < Duration::from_secs(3600) {
				delay = Some(vo.repaint_delay);
			}
		}
		self.raster.set(&out.textures_delta);
		let size = w.window.inner_size();
		if let (Some(wd), Some(ht)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
			&& w.surface.resize(wd, ht).is_ok()
			&& let Ok(mut buf) = w.surface.buffer_mut()
		{
			let prims = self.ctx.tessellate(out.shapes, out.pixels_per_point);
			self.raster.paint(&mut buf, size.width as usize, size.height as usize, &prims, out.pixels_per_point, self.clear);
			let _ = buf.present();
		}
		self.raster.free(&out.textures_delta);
		if let Some(d) = delay {
			self.schedule(Instant::now() + d);
		}
		if close {
			self.app.exit(&self.ctx);
			el.exit();
		}
	}
}

impl<A: App> ApplicationHandler<Instant> for Host<A> {
	fn resumed(&mut self, el: &ActiveEventLoop) {
		if self.win.is_some() {
			return;
		}
		let window = Rc::new(el.create_window(self.attrs.clone()).expect("window"));
		let context = softbuffer::Context::new(window.clone()).expect("softbuffer");
		let surface = softbuffer::Surface::new(&context, window.clone()).expect("surface");
		let state = egui_winit::State::new(self.ctx.clone(), ViewportId::ROOT, el, Some(window.scale_factor() as f32), None, Some(4096));
		self.win = Some(Win { window, surface, state });
		self.schedule(Instant::now());
	}

	fn user_event(&mut self, _: &ActiveEventLoop, at: Instant) {
		self.schedule(at);
	}

	fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
		match event {
			WindowEvent::CloseRequested => {
				self.app.exit(&self.ctx);
				el.exit();
			}
			WindowEvent::RedrawRequested => self.paint(el),
			event => {
				let Some(w) = &mut self.win else { return };
				if w.state.on_window_event(&w.window, &event).repaint {
					w.window.request_redraw();
				}
			}
		}
	}

	fn about_to_wait(&mut self, el: &ActiveEventLoop) {
		match self.repaint_at {
			Some(t) if t <= Instant::now() => {
				self.repaint_at = None;
				if let Some(w) = &self.win {
					w.window.request_redraw();
				}
				el.set_control_flow(ControlFlow::Wait);
			}
			Some(t) => el.set_control_flow(ControlFlow::WaitUntil(t)),
			None => el.set_control_flow(ControlFlow::Wait),
		}
	}
}

// ---------------------------------------------------------------------------------------------

struct Tex {
	w: usize,
	h: usize,
	/// Premultiplied RGBA. Shared with egui's image cache, so images aren't held twice.
	img: std::sync::Arc<egui::ColorImage>,
	linear: bool,
}

impl Tex {
	#[inline]
	fn at(&self, i: usize) -> [u8; 4] {
		self.img.pixels[i].to_array()
	}
}

#[derive(Default)]
pub struct Raster {
	tex: HashMap<TextureId, Tex>,
}

impl Raster {
	fn set(&mut self, delta: &TexturesDelta) {
		for (id, d) in delta.set.iter().flat_map(|(id, ds)| ds.iter().map(move |d| (id, d))) {
			let ImageData::Color(img) = &d.image;
			let [w, h] = img.size;
			match d.pos {
				None => {
					// The font atlas maps 1:1 to screen pixels; nearest keeps glyphs crisp and cheap.
					let linear = *id != TextureId::default() && d.options.magnification == TextureFilter::Linear;
					self.tex.insert(*id, Tex { w, h, img: img.clone(), linear });
				}
				Some([x, y]) => {
					if let Some(t) = self.tex.get_mut(id) {
						// Partial updates (the font atlas growing) copy once, then edit in place.
						let px = &mut std::sync::Arc::make_mut(&mut t.img).pixels;
						for row in 0..h.min(t.h.saturating_sub(y)) {
							for col in 0..w.min(t.w.saturating_sub(x)) {
								px[(y + row) * t.w + x + col] = img.pixels[row * w + col];
							}
						}
					}
				}
			}
		}
	}

	fn free(&mut self, delta: &TexturesDelta) {
		for id in &delta.free {
			self.tex.remove(id);
		}
	}

	pub fn paint(&self, buf: &mut [u32], w: usize, h: usize, prims: &[ClippedPrimitive], ppp: f32, clear: u32) {
		buf.fill(clear);
		for p in prims {
			let Primitive::Mesh(m) = &p.primitive else { continue };
			let Some(t) = self.tex.get(&m.texture_id) else { continue };
			let c = p.clip_rect;
			let clip = [
				((c.min.x * ppp).round() as i32).max(0),
				((c.min.y * ppp).round() as i32).max(0),
				((c.max.x * ppp).round() as i32).min(w as i32),
				((c.max.y * ppp).round() as i32).min(h as i32),
			];
			if clip[0] >= clip[2] || clip[1] >= clip[3] {
				continue;
			}
			for i in m.indices.chunks_exact(3) {
				let v = [&m.vertices[i[0] as usize], &m.vertices[i[1] as usize], &m.vertices[i[2] as usize]];
				tri(buf, w, clip, v, ppp, t);
			}
		}
	}
}

/// Linear attribute over the triangle: value = dx*x + dy*y + c.
#[derive(Clone, Copy)]
struct Plane {
	dx: f32,
	dy: f32,
	c: f32,
}

fn tri(buf: &mut [u32], stride: usize, clip: [i32; 4], v: [&Vertex; 3], ppp: f32, t: &Tex) {
	let p = v.map(|v| (v.pos.x * ppp, v.pos.y * ppp));
	let area = (p[1].0 - p[0].0) * (p[2].1 - p[0].1) - (p[1].1 - p[0].1) * (p[2].0 - p[0].0);
	if area.abs() < 1e-4 {
		return;
	}
	let xs = p.iter().map(|q| q.0);
	let ys = p.iter().map(|q| q.1);
	let x0 = (xs.clone().fold(f32::MAX, f32::min).floor() as i32).max(clip[0]);
	let x1 = (xs.fold(f32::MIN, f32::max).ceil() as i32).min(clip[2]);
	let y0 = (ys.clone().fold(f32::MAX, f32::min).floor() as i32).max(clip[1]);
	let y1 = (ys.fold(f32::MIN, f32::max).ceil() as i32).min(clip[3]);
	if x0 >= x1 || y0 >= y1 {
		return;
	}
	// Barycentric weight of vertex i = edge function of the opposite edge, normalized.
	let inv = 1.0 / area;
	let mut e = [Plane { dx: 0.0, dy: 0.0, c: 0.0 }; 3];
	for (i, (j, k)) in [(1, 2), (2, 0), (0, 1)].into_iter().enumerate() {
		let ((ax, ay), (bx, by)) = (p[j], p[k]);
		e[i] = Plane { dx: -(by - ay) * inv, dy: (bx - ax) * inv, c: ((by - ay) * ax - (bx - ax) * ay) * inv };
	}
	let plane = |q: [f32; 3]| Plane {
		dx: e[0].dx * q[0] + e[1].dx * q[1] + e[2].dx * q[2],
		dy: e[0].dy * q[0] + e[1].dy * q[1] + e[2].dy * q[2],
		c: e[0].c * q[0] + e[1].c * q[1] + e[2].c * q[2],
	};
	let col = v.map(|v| v.color.to_array());
	let solid = col[0] == col[1] && col[1] == col[2];
	let flat_uv = v[0].uv == v[1].uv && v[1].uv == v[2].uv;
	let cp: [Plane; 4] = std::array::from_fn(|ch| plane([col[0][ch] as f32, col[1][ch] as f32, col[2][ch] as f32]));
	let (u, w) = (plane(v.map(|v| v.uv.x)), plane(v.map(|v| v.uv.y)));
	// The common cases: a flat-colored fill (solid + flat uv) is one constant source pixel.
	let constant = (solid && flat_uv).then(|| modulate(sample(t, v[0].uv.x, v[0].uv.y), col[0]));
	if constant.is_some_and(|c| c[3] == 0 && c[0] == 0 && c[1] == 0 && c[2] == 0) {
		return;
	}
	for y in y0..y1 {
		let py = y as f32 + 0.5;
		// Inside where all three weights are >= 0: solve each edge for the x-span on this row.
		let (mut lo, mut hi) = (x0 as f32 + 0.5, x1 as f32 + 0.5);
		let mut empty = false;
		for ed in &e {
			let k = ed.dy * py + ed.c;
			if ed.dx > 0.0 {
				lo = lo.max(-k / ed.dx);
			} else if ed.dx < 0.0 {
				hi = hi.min(-k / ed.dx);
			} else if k < 0.0 || (k == 0.0 && ed.dy < 0.0) {
				empty = true;
			}
		}
		if empty {
			continue;
		}
		// Half-open [lo, hi) so pixels on an edge shared by two triangles are drawn once.
		let xs = ((lo - 0.5).ceil() as i32).max(x0);
		let xe = ((hi - 0.5).ceil() as i32).min(x1);
		if xs >= xe {
			continue;
		}
		let row = &mut buf[y as usize * stride + xs as usize..y as usize * stride + xe as usize];
		if let Some(src) = constant {
			for d in row {
				*d = blend(*d, src);
			}
			continue;
		}
		let px = xs as f32 + 0.5;
		let at = |pl: &Plane| pl.dx * px + pl.dy * py + pl.c;
		let (mut uu, mut ww) = (at(&u), at(&w));
		let mut cc = [at(&cp[0]), at(&cp[1]), at(&cp[2]), at(&cp[3])];
		let flat = flat_uv.then(|| sample(t, v[0].uv.x, v[0].uv.y));
		for d in row {
			let c = if solid { col[0] } else { cc.map(|x| x.clamp(0.0, 255.0) as u8) };
			let texel = flat.unwrap_or_else(|| sample(t, uu, ww));
			*d = blend(*d, modulate(texel, c));
			uu += u.dx;
			ww += w.dx;
			for ch in 0..4 {
				cc[ch] += cp[ch].dx;
			}
		}
	}
}

fn sample(t: &Tex, u: f32, v: f32) -> [u8; 4] {
	if t.w == 0 || t.h == 0 {
		return [0; 4];
	}
	if !t.linear {
		let x = ((u * t.w as f32) as isize).clamp(0, t.w as isize - 1) as usize;
		let y = ((v * t.h as f32) as isize).clamp(0, t.h as isize - 1) as usize;
		return t.at(y * t.w + x);
	}
	let fx = (u * t.w as f32 - 0.5).clamp(0.0, (t.w - 1) as f32);
	let fy = (v * t.h as f32 - 0.5).clamp(0.0, (t.h - 1) as f32);
	let (x, y) = (fx as usize, fy as usize);
	let (x2, y2) = ((x + 1).min(t.w - 1), (y + 1).min(t.h - 1));
	let (ax, ay) = (fx - x as f32, fy - y as f32);
	let (a, b, c, d) = (t.at(y * t.w + x), t.at(y * t.w + x2), t.at(y2 * t.w + x), t.at(y2 * t.w + x2));
	std::array::from_fn(|i| {
		let top = a[i] as f32 + (b[i] as f32 - a[i] as f32) * ax;
		let bot = c[i] as f32 + (d[i] as f32 - c[i] as f32) * ax;
		(top + (bot - top) * ay + 0.5) as u8
	})
}

fn modulate(t: [u8; 4], c: [u8; 4]) -> [u8; 4] {
	std::array::from_fn(|i| ((t[i] as u32 * c[i] as u32 + 127) / 255) as u8)
}

/// Premultiplied "over" onto an opaque 0RGB pixel.
#[inline]
fn blend(d: u32, s: [u8; 4]) -> u32 {
	let a = s[3] as u32;
	if a == 255 {
		return (s[0] as u32) << 16 | (s[1] as u32) << 8 | s[2] as u32;
	}
	let inv = 255 - a;
	let ch = |shift: u32, sc: u8| {
		let dc = (d >> shift) & 0xff;
		((sc as u32 + (dc * inv + 127) / 255).min(255)) << shift
	};
	ch(16, s[0]) | ch(8, s[1]) | ch(0, s[2])
}

#[cfg(test)]
mod tests {
	use super::*;
	use egui::{Color32, Pos2, epaint::Mesh};

	/// `cargo test -p rustcord snapshot -- --ignored` renders a sample UI to target/snapshot.png.
	#[test]
	#[ignore]
	fn snapshot() {
		let ctx = egui::Context::default();
		crate::ui::style(&ctx);
		crate::ui::install_fonts(&ctx);
		ctx.set_zoom_factor(2.0);
		let (w, h) = (1100usize, 500usize);
		let input = || egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(w as f32 / 2.0, h as f32 / 2.0))), ..Default::default() };
		let mut r = Raster::default();
		let mut text = String::from("Message #general");
		let mut out = None;
		for _ in 0..6 {
			let o = ctx.run_ui(input(), |ui| {
				egui::Panel::left("side").resizable(true).show(ui, |ui| {
					ui.heading("Direct Messages");
					for n in ["alice", "😀 smiley Bob", "📞 in a call", "group ✨ chat", "plain row", "❤ heart"] {
						if let Some(rect) = crate::ui::slot(ui) {
							let _ = crate::ui::row(ui, rect, egui::RichText::new(n), n == "alice", u32::from(n == "plain row") * 3);
						}
					}
				});
				egui::CentralPanel::default().show(ui, |ui| {
					ui.horizontal(|ui| {
						let _ = ui.button("➕");
						let _ = ui.button("📞 Call");
						let _ = ui.button("😀");
						let _ = ui.button("GIF");
						let _ = ui.small_button("↩ Reply");
						let _ = ui.small_button("✖");
					});
					ui.label("text 😀 emoji ❤ inline ✨ Hg");
					ui.label(egui::RichText::new("alice").strong());
					ui.label("Hello there! The quick brown fox jumps over the lazy dog. 0123456789");
					ui.label(egui::RichText::new("small dim text").small().weak());
					ui.hyperlink_to("https://example.com", "https://example.com");
					ui.add(egui::TextEdit::multiline(&mut text));
					let _ = ui.button("Send");
					ui.painter().circle_filled(egui::pos2(500.0, 300.0), 30.0, Color32::from_rgb(110, 140, 255));
				});
			});
			r.set(&o.textures_delta);
			out = Some(o);
		}
		let o = out.unwrap();
		let prims = ctx.tessellate(o.shapes, o.pixels_per_point);
		let mut buf = vec![0u32; w * h];
		r.paint(&mut buf, w, h, &prims, o.pixels_per_point, 0x0026_272b);
		let rgb: Vec<u8> = buf.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
		image::RgbImage::from_raw(w as u32, h as u32, rgb).unwrap().save(concat!(env!("CARGO_MANIFEST_DIR"), "/../target/snapshot.png")).unwrap();
	}

	/// Long sidebar lists only build on-screen rows, and the list height never depends on scroll position.
	#[test]
	fn sidebar_builds_only_visible_rows() {
		let ctx = egui::Context::default();
		crate::ui::style(&ctx);
		let screen = egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(300.0, 200.0));
		let mut heights = vec![];
		for scroll in [0.0, 2000.0, 2000.0] {
			let built = std::cell::Cell::new(0);
			let mut content = 0.0;
			let _ = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
				let out = egui::ScrollArea::vertical().id_salt("list").vertical_scroll_offset(scroll).show(ui, |ui| {
					for i in 0..300 {
						if let Some(rect) = crate::ui::slot(ui) {
							built.set(built.get() + 1);
							let _ = crate::ui::row(ui, rect, egui::RichText::new(format!("dm {i} 😀")), false, 0);
						}
					}
				});
				content = out.content_size.y;
			});
			assert!(built.get() < 20, "built {} rows", built.get());
			heights.push(content);
		}
		assert!(heights.iter().all(|h| (h - heights[0]).abs() < 0.5), "{heights:?}");
	}

	/// The sidebar keeps the width it was dragged to (it used to snap back).
	#[test]
	fn sidebar_drag_sticks() {
		use egui::{Event, PointerButton};
		let ctx = egui::Context::default();
		let screen = egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 500.0));
		let width = std::cell::Cell::new(0.0);
		let frame = |events: Vec<Event>| {
			let _ = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
				let r = egui::Panel::left("side").resizable(true).default_size(240.0).size_range(160.0..=480.0).show(ui, |ui| {
					egui::ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
						let _ = ui.add(egui::Button::selectable(false, "a fairly long channel name here").truncate());
					});
				});
				width.set(r.response.rect.width());
			});
		};
		let at = |x: f32| Pos2::new(x, 200.0);
		let press = |x: f32, pressed: bool| Event::PointerButton { pos: at(x), button: PointerButton::Primary, pressed, modifiers: Default::default() };
		frame(vec![]);
		let start = width.get();
		frame(vec![Event::PointerMoved(at(start))]);
		frame(vec![press(start, true)]);
		for x in [start + 20.0, start + 60.0, start + 100.0] {
			frame(vec![Event::PointerMoved(at(x))]);
		}
		frame(vec![press(start + 100.0, false)]);
		for _ in 0..3 {
			frame(vec![Event::PointerMoved(at(600.0))]);
		}
		let end = width.get();
		assert!((end - (start + 100.0)).abs() < 3.0, "start {start}, after release {end}");
	}

	#[test]
	fn fills_a_rect_exactly_once() {
		let mut r = Raster::default();
		let white = Tex { w: 1, h: 1, img: std::sync::Arc::new(egui::ColorImage::new([1, 1], vec![Color32::WHITE])), linear: false };
		r.tex.insert(TextureId::default(), white);
		let mut m = Mesh::default();
		m.add_colored_rect(egui::Rect::from_min_max(Pos2::new(1.0, 1.0), Pos2::new(5.0, 3.0)), Color32::from_black_alpha(128));
		let prim = ClippedPrimitive { clip_rect: egui::Rect::EVERYTHING, primitive: Primitive::Mesh(m) };
		let mut buf = vec![0x00ff_ffff_u32; 8 * 4];
		r.paint(&mut buf, 8, 4, &[prim], 1.0, 0x00ff_ffff);
		let inside: Vec<u32> = (1..3).flat_map(|y| (1..5).map(move |x| y * 8 + x)).map(|i| buf[i]).collect();
		// Half-transparent black over white, blended once (a second blend would be ~0x3f).
		assert!(inside.iter().all(|&p| p == inside[0] && (p & 0xff) > 0x70 && (p & 0xff) < 0x90), "{inside:x?}");
		assert_eq!(buf[0], 0x00ff_ffff);
		assert_eq!(buf[8 * 3 + 7], 0x00ff_ffff);
	}
}
