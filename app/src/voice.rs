//! Call, Go Live and stream-watching glue over Rustcord's `discord-voice` media engine.
//! The engine owns the voice socket, UDP/RTP, DAVE E2EE, Opus and H.264; this file only
//! pairs Gateway credentials with it and turns decoded video into egui textures.
use crate::discord::Id;
use client_core::screen::{Resolution, Settings, Source};
use client_core::voice::{Secret, VoiceConnection};
use discord_voice::audio::{Audio, Devices};
use discord_voice::{Controls, Identity, PlaybackFrame, Status, VideoSink};

use model::Id as MId;
use platform::video::{Layout, Matrix};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;

enum Notice {
	Status(&'static str, bool),
	Failed(&'static str),
}

struct Media {
	audio: Audio,
	task: JoinHandle<()>,
	controls: tokio::sync::watch::Sender<Controls>,
	notices: Receiver<Notice>,
}
impl Drop for Media {
	fn drop(&mut self) {
		self.task.abort();
	}
}

pub struct Call {
	pub channel: Id,
	pub guild: Option<Id>,
	pub peer: Option<Id>,
	me: Id,
	/// We started a DM call: ring the others once media is up.
	pub ring: bool,
	session: Option<String>,
	server: Option<(String, String)>,
	media: Option<Media>,
	pub status: String,
	pub muted: bool,
	pub deafened: bool,
	identity: Arc<Identity>,
	pub speaking: Arc<Mutex<[u64; 64]>>,
	stream_audio: Option<SyncSender<PlaybackFrame>>,
	pub share: Option<Share>,
	pub watch: Option<Watch>,
}

impl Call {
	pub fn new(channel: Id, guild: Option<Id>, peer: Option<Id>, me: Id, ring: bool) -> Self {
		Self {
			channel,
			guild,
			peer,
			me,
			ring,
			session: None,
			server: None,
			media: None,
			status: "Joining…".into(),
			muted: false,
			deafened: false,
			identity: Identity::generate(),
			speaking: Arc::new(Mutex::new([0; 64])),
			stream_audio: None,
			share: None,
			watch: None,
		}
	}

	pub fn set_session(&mut self, session: String) {
		if self.session.as_ref() != Some(&session) {
			self.session = Some(session);
			self.media = None; // credentials changed: reconnect media
		}
	}
	pub fn set_server(&mut self, token: String, endpoint: Option<String>) {
		match endpoint {
			Some(e) => {
				self.server = Some((token, e));
				self.media = None;
			}
			None => {
				self.server = None;
				self.media = None;
				self.status = "Waiting for voice server…".into();
			}
		}
	}

	pub fn session_set(&self) -> bool {
		self.session.is_some()
	}
	pub fn speaking(&self, user: Id) -> bool {
		self.speaking.lock().is_ok_and(|s| s.contains(&user))
	}

	pub fn set_controls(&mut self, muted: bool, deafened: bool) {
		self.muted = muted;
		self.deafened = deafened;
		if let Some(m) = &self.media {
			m.audio.set_controls(muted, deafened);
			m.controls.send_modify(|c| {
				c.muted = muted;
				c.deafened = deafened;
			});
		}
	}

	/// Drives media lifecycle; call every frame. Returns true when it just went live
	/// (the caller rings DM recipients then).
	pub fn poll(&mut self, rt: &Runtime, ctx: &egui::Context, devices: &Devices) -> bool {
		let mut started = false;
		if self.media.is_none()
			&& let (Some(session), Some((token, endpoint))) = (&self.session, &self.server)
		{
			match self.start(rt, ctx, devices, session.clone(), token.clone(), endpoint.clone()) {
				Ok(m) => {
					self.media = Some(m);
					started = true;
				}
				Err(e) => {
					self.status = e.into();
					self.server = None;
				}
			}
		}
		let mut failed = false;
		if let Some(m) = &self.media {
			while let Ok(n) = m.notices.try_recv() {
				match n {
					Notice::Status(s, ready) => {
						self.status = s.into();
						m.audio.set_ready(ready);
					}
					Notice::Failed(e) => {
						self.status = e.into();
						failed = true;
					}
				}
			}
		}
		if failed {
			self.media = None;
			self.server = None; // wait for fresh credentials instead of hammering
		}
		if let Some(s) = &mut self.share {
			s.poll(rt, ctx, self.me, self.peer, self.session.as_deref(), &self.identity);
		}
		if let Some(w) = &mut self.watch {
			w.poll(rt, ctx, self.me, self.session.as_deref(), &self.identity, self.stream_audio.clone());
		}
		started
	}

	fn start(
		&mut self,
		rt: &Runtime,
		ctx: &egui::Context,
		devices: &Devices,
		session: String,
		token: String,
		endpoint: String,
	) -> Result<Media, &'static str> {
		let (capture_tx, capture_rx) = sync_channel(8);
		let (play_tx, play_rx) = sync_channel(8);
		let (stream_tx, stream_rx) = sync_channel(8);
		let (ntx, notices) = sync_channel(32);
		let (n2, wake) = (ntx.clone(), ctx.clone());
		let audio = Audio::start(devices.clone(), capture_tx, play_rx, move |r| {
			if let Err(e) = r {
				let _ = n2.try_send(Notice::Failed(e));
			}
			wake.request_repaint();
		})?;
		audio.set_controls(self.muted, self.deafened);
		audio.set_input_enabled(true);
		let (controls, crx) = tokio::sync::watch::channel(Controls {
			muted: self.muted,
			deafened: self.deafened,
			..Default::default()
		});
		let creds = VoiceConnection {
			channel: MId(self.channel),
			guild: self.guild.map(MId),
			user: MId(self.me),
			peer: self.peer.map(MId),
			session: Secret::new(session).map_err(|_| "Invalid voice session")?,
			token: Secret::new(token).map_err(|_| "Invalid voice token")?,
			endpoint,
			request: 1,
		};
		self.stream_audio = Some(stream_tx);
		let (speaking, wake, n3) = (self.speaking.clone(), ctx.clone(), ntx.clone());
		let identity = self.identity.clone();
		let task = rt.spawn(async move {
			let emit_wake = wake.clone();
			let r = discord_voice::run_with_identity(
				creds,
				capture_rx,
				play_tx,
				crx,
				None,
				None,
				Some(stream_rx),
				move |status| {
					let n = match status {
						Status::Connecting => Notice::Status("Connecting…", false),
						Status::Discovering => Notice::Status("Checking network…", false),
						Status::TransportReady | Status::Securing => Notice::Status("Securing (E2EE)…", false),
						Status::WaitingForPeer => Notice::Status("Waiting for others", true),
						Status::Ready { .. } => Notice::Status("Voice connected", true),
						Status::Speaking(users) => {
							if let Ok(mut s) = speaking.lock() {
								*s = *users;
							}
							emit_wake.request_repaint();
							return Ok(());
						}
						Status::RemoteAudio | Status::CameraAvailable(_) => return Ok(()),
					};
					let _ = ntx.try_send(n);
					emit_wake.request_repaint();
					Ok(())
				},
				identity,
			)
			.await;
			let _ = n3.try_send(Notice::Failed(r.err().unwrap_or("Voice disconnected")));
			wake.request_repaint();
		});
		Ok(Media { audio, task, controls, notices })
	}
}

// ---------- Go Live: sharing ----------

pub struct Share {
	pub key: String,
	settings: Settings,
	rtc: Option<(Id, Id)>,
	server: Option<(String, String)>,
	live: Option<(discord_voice::screen::Worker, JoinHandle<()>)>,
	pub status: Arc<Mutex<&'static str>>,
}
impl Drop for Share {
	fn drop(&mut self) {
		if let Some((worker, task)) = self.live.take() {
			task.abort();
			drop(worker.shutdown());
		}
	}
}

/// 30 fps share at up to `height` lines, keeping the source's aspect ratio.
pub fn share_settings(source: &Source, height: u32, fps: u32, audio: bool) -> Option<Settings> {
	let width = height * 16 / 9;
	let (w, h) = client_core::screen::picture(Resolution::Preset { width, height }, source.width, source.height)
		.or_else(|| client_core::screen::picture(Resolution::Source, source.width, source.height))?;
	let s = Settings { source: source.id, width: w & !1, height: h & !1, fps, cursor: true, audio };
	s.valid().then_some(s)
}

impl Share {
	pub fn new(key: String, settings: Settings) -> Self {
		Self { key, settings, rtc: None, server: None, live: None, status: Arc::new(Mutex::new("Starting stream…")) }
	}
	pub fn created(&mut self, rtc_server: Id, rtc_channel: Id) {
		self.rtc = Some((rtc_server, rtc_channel));
	}
	pub fn server(&mut self, token: String, endpoint: Option<String>) {
		if let Some(e) = endpoint {
			self.server = Some((token, e));
		}
	}
	fn poll(&mut self, rt: &Runtime, ctx: &egui::Context, me: Id, peer: Option<Id>, session: Option<&str>, identity: &Arc<Identity>) {
		if self.live.is_some() {
			return;
		}
		let (Some((rtc_server, rtc_channel)), Some((token, endpoint)), Some(session)) = (self.rtc, self.server.take(), session) else {
			return;
		};
		let result = (|| {
			let creds = VoiceConnection {
				channel: MId(rtc_channel),
				guild: Some(MId(rtc_server)),
				user: MId(me),
				peer: peer.map(MId),
				session: Secret::new(session.to_owned()).map_err(|_| "Invalid session")?,
				token: Secret::new(token).map_err(|_| "Invalid stream token")?,
				endpoint,
				request: 2,
			};
			let wake = ctx.clone();
			let (worker, video) = discord_voice::screen::Worker::start(self.settings, move || wake.request_repaint())?;
			let (status, wake, identity) = (self.status.clone(), ctx.clone(), identity.clone());
			let task = rt.spawn(async move {
				let (s2, w2) = (status.clone(), wake.clone());
				let r = discord_voice::run_stream(creds, identity, video, move |e| {
					let text = match e {
						Status::Connecting | Status::Discovering => "Connecting stream…",
						Status::TransportReady | Status::Securing => "Securing stream…",
						Status::WaitingForPeer | Status::Ready { .. } => "Live",
						_ => return Ok(()),
					};
					*s2.lock().unwrap() = text;
					w2.request_repaint();
					Ok(())
				})
				.await;
				*status.lock().unwrap() = r.err().unwrap_or("Stream ended");
				wake.request_repaint();
			});
			Ok::<_, &'static str>((worker, task))
		})();
		match result {
			Ok(live) => self.live = Some(live),
			Err(e) => *self.status.lock().unwrap() = e,
		}
	}
}

// ---------- Go Live: watching ----------

pub struct Watch {
	pub key: String,
	pub user: Id,
	rtc: Option<(Id, Id)>,
	server: Option<(String, String)>,
	task: Option<JoinHandle<()>>,
	frame: Arc<Mutex<Option<egui::ColorImage>>>,
	pub texture: Option<egui::TextureHandle>,
	pub status: Arc<Mutex<&'static str>>,
}
impl Drop for Watch {
	fn drop(&mut self) {
		if let Some(t) = self.task.take() {
			t.abort();
		}
	}
}
impl Watch {
	pub fn new(key: String, user: Id) -> Self {
		Self {
			key,
			user,
			rtc: None,
			server: None,
			task: None,
			frame: Arc::default(),
			texture: None,
			status: Arc::new(Mutex::new("Joining stream…")),
		}
	}
	pub fn created(&mut self, rtc_server: Id, rtc_channel: Id) {
		self.rtc = Some((rtc_server, rtc_channel));
	}
	pub fn server(&mut self, token: String, endpoint: Option<String>) {
		if let Some(e) = endpoint {
			self.server = Some((token, e));
		}
	}
	fn poll(
		&mut self,
		rt: &Runtime,
		ctx: &egui::Context,
		me: Id,
		session: Option<&str>,
		identity: &Arc<Identity>,
		audio: Option<SyncSender<PlaybackFrame>>,
	) {
		// Upload the newest decoded picture into one reused texture.
		if let Some(img) = self.frame.lock().ok().and_then(|mut f| f.take()) {
			match &mut self.texture {
				Some(t) => t.set(img, egui::TextureOptions::LINEAR),
				None => self.texture = Some(ctx.load_texture("stream", img, egui::TextureOptions::LINEAR)),
			}
		}
		if self.task.is_some() {
			return;
		}
		let (Some((rtc_server, rtc_channel)), Some((token, endpoint)), Some(session)) = (self.rtc, self.server.take(), session) else {
			return;
		};
		let (Ok(session), Ok(token)) = (Secret::new(session.to_owned()), Secret::new(token)) else {
			return;
		};
		let creds = VoiceConnection {
			channel: MId(rtc_channel),
			guild: Some(MId(rtc_server)),
			user: MId(me),
			peer: Some(MId(self.user)),
			session,
			token,
			endpoint,
			request: 3,
		};
		let (slot, wake) = (self.frame.clone(), ctx.clone());
		let sink: VideoSink = Arc::new(move |f: discord_voice::RemoteFrame<'_>| {
			if let Some(img) = to_rgba(&f.picture, 1280)
				&& let Ok(mut s) = slot.lock()
			{
				*s = Some(img);
				wake.request_repaint();
			}
		});
		let (status, wake, identity) = (self.status.clone(), ctx.clone(), identity.clone());
		self.task = Some(rt.spawn(async move {
			let (s2, w2) = (status.clone(), wake.clone());
			let r = discord_voice::watch_stream(creds, identity, sink, audio, move |e| {
				let text = match e {
					Status::Connecting | Status::Discovering => "Connecting to stream…",
					Status::TransportReady | Status::Securing => "Securing stream…",
					Status::Ready { .. } | Status::WaitingForPeer => "Watching",
					_ => return Ok(()),
				};
				*s2.lock().unwrap() = text;
				w2.request_repaint();
				Ok(())
			})
			.await;
			*status.lock().unwrap() = r.err().unwrap_or("Stream ended");
			wake.request_repaint();
		}));
	}
}

/// YUV/RGBA picture to an sRGB image, nearest-neighbour downscaled to `max_w` so the
/// conversion cost tracks what is shown, not the sender's resolution.
pub fn to_rgba(p: &platform::video::Picture<&[u8]>, max_w: u32) -> Option<egui::ColorImage> {
	let (w, h) = (p.width as usize, p.height as usize);
	if w == 0 || h == 0 || p.layout.len(p.width, p.height)? > p.data.len() {
		return None;
	}
	let step = (p.width.div_ceil(max_w.max(1))).max(1) as usize;
	let (ow, oh) = (w / step, h / step);
	let mut px = Vec::with_capacity(ow * oh);
	let (kr, kg1, kg2, kb) = match p.color.matrix {
		Matrix::Bt601 => (1.402, 0.344_136, 0.714_136, 1.772),
		_ => (1.5748, 0.1873, 0.4681, 1.8556),
	};
	let full = p.color.full_range;
	let cw = w.div_ceil(2);
	let luma = w * h;
	let d = p.data;
	for oy in 0..oh {
		let y = oy * step;
		for ox in 0..ow {
			let x = ox * step;
			let c = match p.layout {
				Layout::Rgba => {
					let i = (y * w + x) * 4;
					egui::Color32::from_rgb(d[i], d[i + 1], d[i + 2])
				}
				Layout::Nv12 | Layout::I420 => {
					let ci = (y / 2) * cw + x / 2;
					let (u, v) = if p.layout == Layout::Nv12 {
						(d[luma + ci * 2], d[luma + ci * 2 + 1])
					} else {
						let plane = cw * h.div_ceil(2);
						(d[luma + ci], d[luma + plane + ci])
					};
					let (mut yy, mut uu, mut vv) = (d[y * w + x] as f32, u as f32 - 128.0, v as f32 - 128.0);
					if !full {
						yy = (yy - 16.0) * (255.0 / 219.0);
						uu *= 255.0 / 224.0;
						vv *= 255.0 / 224.0;
					}
					let r = yy + kr * vv;
					let g = yy - kg1 * uu - kg2 * vv;
					let b = yy + kb * uu;
					egui::Color32::from_rgb(r.clamp(0.0, 255.0) as u8, g.clamp(0.0, 255.0) as u8, b.clamp(0.0, 255.0) as u8)
				}
			};
			px.push(c);
		}
	}
	Some(egui::ColorImage::new([ow, oh], px))
}

#[cfg(test)]
mod tests {
	#[test]
	fn converts_grey_i420() {
		let data = vec![128u8; 4 * 4 + 2 * 2 * 2];
		let p = platform::video::Picture {
			width: 4,
			height: 4,
			layout: platform::video::Layout::I420,
			color: platform::video::Color { matrix: platform::video::Matrix::Bt709, full_range: true },
			rotation: 0,
			data: data.as_slice(),
		};
		let img = super::to_rgba(&p, 2).unwrap();
		assert_eq!(img.size, [2, 2]);
		assert_eq!(img.pixels[0], egui::Color32::from_rgb(128, 128, 128));
	}
}
