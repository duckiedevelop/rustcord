//! The whole UI. egui only repaints on input or network events; nothing animates
//! unless the pointer is over it (or the user opted into always-animate).
use crate::discord::{self as d, Channel, Emit, Ev, Id, Message, Rest, User, VoiceState};
use crate::markup::{self, Part};
use crate::voice::{self, Call};
use egui::{self, Color32, CornerRadius, Frame, Key, Margin, Modifiers, RichText, Sense, Ui, Vec2, vec2};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;

const VIEW: u64 = 1 << 10;
const ADMIN: u64 = 1 << 3;

pub const BG: Color32 = Color32::from_rgb(38, 39, 43);
const SIDE: Color32 = Color32::from_rgb(30, 31, 34);
const TEXT: Color32 = Color32::from_rgb(214, 216, 220);
const DIM: Color32 = Color32::from_rgb(130, 134, 142);
const ACCENT: Color32 = Color32::from_rgb(110, 140, 255);
const LIVE: Color32 = Color32::from_rgb(230, 70, 70);
const SPEAK: Color32 = Color32::from_rgb(80, 200, 120);

const EMOJIS: &str = "😀 😃 😄 😁 😆 😅 😂 🤣 😊 😇 🙂 🙃 😉 😌 😍 🥰 😘 😋 😛 😜 🤪 😝 🤑 🤗 🤭 🤫 🤔 🤐 🤨 😐 😑 😶 😏 😒 🙄 😬 😮‍💨 🤥 😔 😪 🤤 😴 😷 🤒 🤕 🤢 🤮 🥵 🥶 🥴 😵 🤯 🤠 🥳 😎 🤓 🧐 😕 😟 🙁 😮 😯 😲 😳 🥺 😦 😧 😨 😰 😥 😢 😭 😱 😖 😣 😞 😓 😩 😫 🥱 😤 😡 😠 🤬 😈 👿 💀 ☠️ 💩 🤡 👹 👺 👻 👽 🤖 😺 😸 😹 😻 😼 😽 🙀 😿 😾 🙈 🙉 🙊 💋 💌 💘 💝 💖 💗 💓 💞 💕 💟 ❣️ 💔 ❤️ 🧡 💛 💚 💙 💜 🤎 🖤 🤍 💯 💢 💥 💫 💦 💨 🕳️ 💬 👁️‍🗨️ 🗨️ 🗯️ 💭 💤 👋 🤚 🖐️ ✋ 🖖 👌 🤌 🤏 ✌️ 🤞 🤟 🤘 🤙 👈 👉 👆 🖕 👇 ☝️ 👍 👎 ✊ 👊 🤛 🤜 👏 🙌 👐 🤲 🤝 🙏 ✍️ 💅 🤳 💪 🧠 👀 👁️ 👅 👄 🔥 ✨ ⭐ 🌟 🎉 🎊 🎁 🏆 ⚽ 🎮 🎧 🎵 🎶 📌 📎 ✅ ❌ ⚠️ ❓ ❗ 💤 🍕 🍔 🍟 🍿 🍩 🍪 🎂 🍺 🍻 🥂 ☕ 🐶 🐱 🐸 🐵 🦄 🐍 🌈 ☀️ 🌙 ⚡ ❄️ 🌊";

#[derive(PartialEq, Clone, Copy)]
enum Picker {
	None,
	Emoji(Option<Id>),
	Gif,
}

enum Act {
	Select(Id),
	Reply(Id),
	Edit(Id),
	Delete(Id),
	/// Ask before deleting; shift-click skips the prompt.
	AskDelete(Id),
	React(Id, String, bool),
	PickReaction(Id),
	Older,
	Join(Id),
	Watch(Id, Id),
	Open(String),
	View(Media),
	/// Play or stop a voice message: (message, file url).
	Clip(Id, String),
}

struct GuildInfo {
	id: Id,
	name: String,
	icon: Option<String>,
	owner: Id,
	roles: HashMap<Id, u64>,
	my_roles: Vec<Id>,
	emojis: Vec<d::Emoji>,
	channels: Vec<Id>,
	/// Visible channels in sidebar order, categories followed by their children.
	order: Vec<Id>,
}

/// Window size, sidebar width and the media toggles, kept across restarts as `key=value` lines.
pub struct Prefs {
	pub size: [f32; 2],
	pub side: f32,
	pub animate_always: bool,
	pub images: bool,
	pub gifs: bool,
}

impl Prefs {
	fn path() -> Option<PathBuf> {
		Some(dirs::config_dir()?.join("Rustcord").join("prefs.txt"))
	}
	pub fn load() -> Self {
		let mut p = Self { size: [1100.0, 720.0], side: 240.0, animate_always: false, images: true, gifs: true };
		let text = Self::path().and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default();
		for (k, v) in text.lines().filter_map(|l| l.split_once('=')) {
			let n = v.trim().parse::<f32>().ok().filter(|n| n.is_finite());
			match (k.trim(), n) {
				("width", Some(n)) => p.size[0] = n.clamp(640.0, 8000.0),
				("height", Some(n)) => p.size[1] = n.clamp(400.0, 8000.0),
				("side", Some(n)) => p.side = n.clamp(160.0, 480.0),
				("animate", _) => p.animate_always = v.trim() == "true",
				("images", _) => p.images = v.trim() != "false",
				("gifs", _) => p.gifs = v.trim() != "false",
				_ => {}
			}
		}
		p
	}
	fn save(&self) {
		let Some(f) = Self::path() else { return };
		let _ = std::fs::create_dir_all(f.parent().unwrap());
		let _ = std::fs::write(f, format!("width={}
height={}
side={}
animate={}
images={}
gifs={}
", self.size[0], self.size[1], self.side, self.animate_always, self.images, self.gifs));
	}
}

pub struct Settings {
	pub animate_always: bool,
	pub images: bool,
	pub gifs: bool,
	pub devices: discord_voice::audio::Devices,
}

pub struct Session {
	rest: Rest,
	rt: tokio::runtime::Handle,
	gw: UnboundedSender<String>,
	gw_task: tokio::task::JoinHandle<()>,
	token: Option<zeroize::Zeroizing<String>>,
	me: User,
	ready: bool,
	guilds: Vec<GuildInfo>,
	channels: HashMap<Id, Channel>,
	dms: Vec<Id>,
	users: HashMap<Id, User>,
	read: HashMap<Id, (Id, u32)>,
	voice: HashMap<Id, VoiceState>,
	selected: Option<Id>,
	messages: Vec<Message>,
	loading: bool,
	more: bool,
	composer: String,
	reply: Option<Id>,
	editing: Option<Id>,
	deleting: Option<Id>,
	files: Vec<PathBuf>,
	typing: Vec<(Id, String, Instant)>,
	typing_sent: Option<Instant>,
	call: Option<Call>,
	ringing: Option<Id>,
	picker: Picker,
	gifs: Vec<d::Gif>,
	gif_query: String,
	share_sources: Option<Vec<client_core::screen::Source>>,
	share_quality: usize,
	share_audio: bool,
	scroll_bottom: bool,
	msgs_h: f32,
	player: Option<crate::clip::Player>,
	clip_loading: Option<Id>,
	viewer: Option<Media>,
}

impl Drop for Session {
	fn drop(&mut self) {
		self.gw_task.abort();
	}
}

pub struct App {
	rt: tokio::runtime::Runtime,
	rx: Receiver<Ev>,
	emit: Emit,
	offset: time::UtcOffset,
	s: Option<Session>,
	settings: Settings,
	show_settings: bool,
	device_list: Option<discord_voice::audio::DeviceList>,
	status: String,
	login_busy: Option<Receiver<Result<String, String>>>,
	token_input: String,
	side: f32,
}

impl App {
	pub fn new(ctx: &egui::Context, token: Option<String>, offset: time::UtcOffset, prefs: Prefs) -> Self {
		egui_extras::install_image_loaders(ctx);
		install_fonts(ctx);
		style(ctx);
		let (tx, rx) = channel();
		let rt = tokio::runtime::Builder::new_multi_thread()
			.worker_threads(2)
			.enable_all()
			.build()
			.expect("tokio");
		let mut app = Self {
			rt,
			rx,
			emit: Emit { tx, ctx: ctx.clone() },
			offset,
			s: None,
			settings: Settings { animate_always: prefs.animate_always, images: prefs.images, gifs: prefs.gifs, devices: Default::default() },
			side: prefs.side,
			show_settings: false,
			device_list: None,
			status: String::new(),
			login_busy: None,
			token_input: String::new(),
		};
		if let Some(t) = token {
			app.start(t, false);
		}
		app
	}

	fn start(&mut self, token: String, save: bool) {
		let (gw, gw_task) = d::spawn_gateway(&self.rt, token.clone(), self.emit.clone());
		self.status = "Connecting…".into();
		self.s = Some(Session {
			rest: Rest::new(&token, self.emit.clone()),
			rt: self.rt.handle().clone(),
			gw,
			gw_task,
			token: save.then(|| zeroize::Zeroizing::new(token)),
			me: User::default(),
			ready: false,
			guilds: vec![],
			channels: HashMap::new(),
			dms: vec![],
			users: HashMap::new(),
			read: HashMap::new(),
			voice: HashMap::new(),
			selected: None,
			messages: vec![],
			loading: false,
			more: false,
			composer: String::new(),
			reply: None,
			editing: None,
			deleting: None,
			files: vec![],
			typing: vec![],
			typing_sent: None,
			call: None,
			ringing: None,
			picker: Picker::None,
			gifs: vec![],
			gif_query: String::new(),
			share_sources: None,
			share_quality: 0,
			share_audio: false,
			scroll_bottom: true,
			msgs_h: 0.0,
			player: None,
			clip_loading: None,
			viewer: None,
		});
	}

	fn logout(&mut self, ctx: &egui::Context, why: &str) {
		if let Some(s) = self.s.take() {
			if let Some(c) = &s.call {
				let _ = s.gw.send(d::voice_state(c.guild, None, false, false));
			}
		}
		let _ = platform::forget_session();
		ctx.forget_all_images();
		self.status = why.into();
	}

	fn login_ui(&mut self, ui: &mut Ui) {
		if let Some(rx) = &self.login_busy
			&& let Ok(r) = rx.try_recv()
		{
			self.login_busy = None;
			match r {
				Ok(t) => return self.start(t, true),
				Err(e) => self.status = e,
			}
		}
		egui::CentralPanel::default().frame(Frame::NONE.fill(BG)).show(ui, |ui| {
			ui.vertical_centered(|ui| {
				ui.add_space(ui.available_height() * 0.28);
				ui.label(RichText::new("Rustcord").size(30.0).strong().color(TEXT));
				ui.label(RichText::new("a lightweight Discord client").color(DIM));
				ui.add_space(24.0);
				let busy = self.login_busy.is_some();
				if ui.add_enabled(!busy, egui::Button::new(RichText::new("  Sign in with Discord  ").size(16.0))).clicked() {
					let (tx, rx) = channel();
					let ctx = ui.ctx().clone();
					std::thread::spawn(move || {
						let _ = tx.send(crate::login::sign_in());
						ctx.request_repaint();
					});
					self.login_busy = Some(rx);
				}
				if busy {
					ui.label(RichText::new("Finish signing in in the Discord window…").color(DIM));
				}
				ui.add_space(8.0);
				ui.label(RichText::new(&self.status).color(LIVE));
				ui.add_space(24.0);
				ui.collapsing(RichText::new("Use a token instead").color(DIM), |ui| {
					ui.add(egui::TextEdit::singleline(&mut self.token_input).password(true).hint_text("token").desired_width(280.0));
					if ui.button("Sign in").clicked() && !self.token_input.trim().is_empty() {
						let t = std::mem::take(&mut self.token_input).trim().trim_matches('"').to_owned();
						self.start(t, true);
					}
				});
			});
		});
	}
}

impl crate::soft::App for App {
	fn exit(&mut self, ctx: &egui::Context) {
		let size = ctx.input(|i| i.viewport().inner_rect).map_or([1100.0, 720.0], |r| [r.width(), r.height()]);
		let st = &self.settings;
		Prefs { size, side: self.side, animate_always: st.animate_always, images: st.images, gifs: st.gifs }.save();
	}

	fn ui(&mut self, ui: &mut Ui) {
		let ctx = ui.ctx().clone();
		if self.s.is_none() {
			while self.rx.try_recv().is_ok() {}
			return self.login_ui(ui);
		}
		// Network events first.
		while let Ok(ev) = self.rx.try_recv() {
			match ev {
				Ev::AuthFailed => return self.logout(&ctx, "Session expired or invalid — please sign in again."),
				Ev::Status(t) => self.status = t,
				Ev::Error(t) => self.status = t,
				Ev::Ready(_) | Ev::Resumed => {
					self.status = String::new();
					self.s.as_mut().unwrap().apply(ev, &ctx);
				}
				Ev::Clip { id, data } => {
					let s = self.s.as_mut().unwrap();
					s.clip_loading = None;
					match crate::clip::play(id, &data, self.settings.devices.output.as_deref()) {
						Ok(p) => s.player = Some(p),
						Err(e) => self.status = e.into(),
					}
				}
				ev => self.s.as_mut().unwrap().apply(ev, &ctx),
			}
		}
		let s = self.s.as_mut().unwrap();
		let ready = s.ready;
		if let Some(t) = s.token.take_if(|_| ready)
			&& let Ok(secret) = client_core::auth::SessionSecret::from_owner_input(t.to_string())
			&& platform::save_session(&secret).is_err()
		{
			self.status = "Signed in for this session only (credential store unavailable)".into();
		}
		if let Some(c) = &mut s.call
			&& c.poll(&self.rt, &ctx, &self.settings.devices)
			&& std::mem::take(&mut c.ring)
		{
			let (rest, ch) = (s.rest.clone(), c.channel);
			self.rt.spawn(async move { rest.ring(ch).await });
		}
		if s.player.as_ref().is_some_and(|p| p.done()) {
			s.player = None;
		}
		if s.player.is_some() {
			ctx.request_repaint_after(Duration::from_millis(200));
		}
		s.typing.retain(|t| t.2.elapsed() < Duration::from_secs(10));
		if let Some(t) = s.typing.iter().map(|t| t.2).min() {
			ctx.request_repaint_after(Duration::from_secs(10).saturating_sub(t.elapsed()));
		}

		let mut acts = vec![];
		let mut logout = false;
		egui::Panel::top("menu").frame(Frame::NONE.fill(SIDE).inner_margin(Margin::symmetric(6, 3))).show(ui, |ui| {
			ui.horizontal(|ui| {
				ui.menu_button("Rustcord", |ui| {
					if ui.button("Settings").clicked() {
						self.show_settings = true;
						ui.close();
					}
					if ui.button("Log out").clicked() {
						logout = true;
						ui.close();
					}
					if ui.button("Quit").clicked() {
						ctx.send_viewport_cmd(egui::ViewportCommand::Close);
					}
				});
				let s = self.s.as_ref().unwrap();
				let label = if !s.ready { "connecting…".to_owned() } else { self.status.clone() };
				ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
					ui.label(RichText::new(label).color(DIM).small());
				});
			});
		});
		if logout {
			return self.logout(&ctx, "");
		}
		let s = self.s.as_mut().unwrap();
		let animate = self.settings.animate_always;
		IMAGES.store(self.settings.images, Relaxed);
		GIFS.store(self.settings.gifs, Relaxed);
		let side = egui::Panel::left("side")
			.resizable(true)
			.default_size(self.side)
			.size_range(160.0..=480.0)
			.frame(Frame::NONE.fill(SIDE).inner_margin(Margin::same(4)))
			.show(ui, |ui| s.sidebar(ui, &mut acts, &self.rt));
		self.side = side.response.rect.width();
		egui::CentralPanel::default()
			.frame(Frame::NONE.fill(BG).inner_margin(Margin::symmetric(8, 4)))
			.show(ui, |ui| s.main(ui, &mut acts, animate, self.offset, &self.rt));
		s.pickers(&ctx, &mut acts, &self.rt);
		for a in acts {
			s.act(a, &ctx, &self.rt);
		}
		if self.show_settings {
			let mut open = true;
			egui::Window::new("Settings").open(&mut open).resizable(false).collapsible(false).show(&ctx, |ui| {
				let st = &mut self.settings;
				let freed = ui.checkbox(&mut st.images, "Load images, avatars and emoji").changed() && !st.images;
				let freed = freed | (ui.checkbox(&mut st.gifs, "Animate GIFs (off: first frame only, less memory)").changed() && !st.gifs);
				ui.add_enabled(st.gifs, egui::Checkbox::new(&mut st.animate_always, "Always animate, not just on hover (uses more CPU)"));
				if freed {
					ctx.forget_all_images(); // drop decoded textures now; what's still allowed reloads lazily
				}
				ui.separator();
				let list = self.device_list.get_or_insert_with(|| {
					discord_voice::audio::devices().unwrap_or(discord_voice::audio::DeviceList { inputs: vec![], outputs: vec![] })
				});
				let name = |l: &[(String, String)], id: &Option<String>| {
					id.as_ref().and_then(|i| l.iter().find(|d| &d.0 == i)).map_or("System default".into(), |d| d.1.clone())
				};
				for (label, l, sel) in [
					("Microphone", &list.inputs, &mut self.settings.devices.input),
					("Speaker", &list.outputs, &mut self.settings.devices.output),
				] {
					egui::ComboBox::from_label(label).selected_text(name(l, sel)).width(260.0).show_ui(ui, |ui| {
						ui.selectable_value(sel, None, "System default");
						for (id, n) in l {
							ui.selectable_value(sel, Some(id.clone()), n);
						}
					});
				}
				ui.label(RichText::new("Device changes apply to the next call.").small().color(DIM));
			});
			if !open {
				self.show_settings = false;
				self.device_list = None;
			}
		}
	}
}

// ---------- state ----------

impl Session {
	fn apply(&mut self, ev: Ev, ctx: &egui::Context) {
		match ev {
			Ev::Ready(r) => {
				let r = *r;
				self.me = r.user;
				self.guilds.clear();
				self.channels.clear();
				self.users.clear();
				for u in r.users {
					self.users.insert(u.id, u);
				}
				let mut merged = r.merged_members.unwrap_or_default().into_iter();
				for g in r.guilds {
					let members = merged.next().unwrap_or_default();
					self.add_guild(g, members);
				}
				for mut c in r.private_channels {
					for u in c.recipients.drain(..) {
						c.recipient_ids.push(u.id);
						self.users.insert(u.id, u);
					}
					self.channels.insert(c.id, c);
				}
				self.sort_dms();
				self.read.clear();
				if let Some(rs) = r.read_state {
					let list = match rs {
						d::ReadState::List(l) | d::ReadState::Wrapped { entries: l } => l,
					};
					for e in list {
						self.read.insert(e.id, (e.last_message_id.unwrap_or(0), e.mention_count));
					}
				}
				self.ready = true;
				if let Some(c) = self.selected {
					self.load(c, ctx);
				}
			}
			Ev::Resumed => self.ready = true,
			Ev::GuildCreate(g) => self.add_guild(*g, vec![]),
			Ev::GuildDelete(id) => {
				if let Some(i) = self.guilds.iter().position(|g| g.id == id) {
					for c in self.guilds.remove(i).channels {
						self.channels.remove(&c);
					}
				}
			}
			Ev::ChannelUpsert(c) => {
				let mut c = *c;
				for u in c.recipients.drain(..) {
					c.recipient_ids.push(u.id);
					self.users.insert(u.id, u);
				}
				let (id, guild) = (c.id, c.guild_id);
				self.channels.insert(id, c);
				match guild.and_then(|g| self.guilds.iter_mut().find(|x| x.id == g)) {
					Some(g) => {
						if !g.channels.contains(&id) {
							g.channels.push(id);
						}
						g.order = order(g, &self.channels, self.me.id);
					}
					None => self.sort_dms(),
				}
			}
			Ev::ChannelDelete(id) => {
				self.channels.remove(&id);
				self.dms.retain(|&c| c != id);
				for g in &mut self.guilds {
					g.channels.retain(|&c| c != id);
					g.order.retain(|&c| c != id);
				}
			}
			Ev::MessageCreate(m) => {
				let mut m = *m;
				let (ch, id) = (m.channel_id, m.id);
				let is_dm = if let Some(c) = self.channels.get_mut(&ch) {
					c.last_message_id = Some(id);
					c.guild_id.is_none()
				} else {
					false
				};
				if is_dm {
					self.sort_dms();
				}
				let me = self.me.id;
				let mentioned = m.mentions.iter().any(|u| u.id == me) || m.mention_everyone;
				self.typing.retain(|t| t.0 != m.author.id);
				if m.author.id == me {
					self.read.insert(ch, (id, 0));
				} else if Some(ch) == self.selected && ctx.input(|i| i.focused) {
					self.read.insert(ch, (id, 0));
					let rest = self.rest.clone();
					self.ack_later(ch, id, rest);
				} else if mentioned || is_dm {
					self.read.entry(ch).or_insert((0, 0)).1 += 1;
				}
				if Some(ch) == self.selected && !self.messages.iter().any(|x| x.id == id) {
					m.parts = markup::parse(&m.content);
					self.messages.push(m);
					if self.messages.len() > 300 {
						let gone: Vec<_> = self.messages.drain(..100).collect();
						forget(ctx, &gone);
						self.more = true;
					}
				}
			}
			Ev::MessageUpdate(u) => {
				if let Some(m) = self.messages.iter_mut().find(|m| m.id == u.id) {
					if let Some(c) = u.content {
						m.parts = markup::parse(&c);
						m.content = c;
					}
					if u.edited_timestamp.is_some() {
						m.edited_timestamp = u.edited_timestamp;
					}
					if let Some(e) = u.embeds {
						m.embeds = e;
					}
					if let Some(a) = u.attachments {
						m.attachments = a;
					}
				}
			}
			Ev::MessageDelete(id) => self.messages.retain(|m| m.id != id),
			Ev::Reaction { message, emoji, user, add, .. } => {
				let me = user == self.me.id;
				if let Some(m) = self.messages.iter_mut().find(|m| m.id == message) {
					let pos = m.reactions.iter().position(|r| r.emoji.id == emoji.id && r.emoji.name == emoji.name);
					match (pos, add) {
						(Some(i), true) => {
							m.reactions[i].count += 1;
							m.reactions[i].me |= me;
						}
						(None, true) => m.reactions.push(d::Reaction { count: 1, me, emoji }),
						(Some(i), false) => {
							let r = &mut m.reactions[i];
							r.count = r.count.saturating_sub(1);
							if me {
								r.me = false;
							}
							if r.count == 0 {
								m.reactions.remove(i);
							}
						}
						(None, false) => {}
					}
				}
			}
			Ev::Typing { channel, user, name } => {
				if Some(channel) == self.selected && user != self.me.id {
					let name = name.or_else(|| self.users.get(&user).map(|u| u.name().to_owned())).unwrap_or_else(|| "Someone".into());
					self.typing.retain(|t| t.0 != user);
					self.typing.push((user, name, Instant::now()));
				}
			}
			Ev::Ack { channel, message } => {
				self.read.insert(channel, (message, 0));
			}
			Ev::VoiceState(v) => self.voice_state(*v),
			Ev::VoiceServer { token, endpoint } => {
				if let Some(c) = &mut self.call {
					c.set_server(token, endpoint);
				}
			}
			Ev::CallCreate { channel, ringing, voice_states } => {
				for v in voice_states {
					self.voice_state(v);
				}
				let in_call = self.call.as_ref().is_some_and(|c| c.channel == channel);
				if ringing.contains(&self.me.id) && !in_call {
					self.ringing = Some(channel);
				} else if self.ringing == Some(channel) {
					self.ringing = None;
				}
			}
			Ev::CallDelete { channel } => {
				if self.ringing == Some(channel) {
					self.ringing = None;
				}
				self.voice.retain(|_, v| v.channel_id != Some(channel));
			}
			Ev::StreamCreate { key, rtc_server, rtc_channel } => {
				if let Some(c) = &mut self.call {
					if let Some(s) = c.share.as_mut().filter(|s| s.key == key) {
						s.created(rtc_server, rtc_channel);
					}
					if let Some(w) = c.watch.as_mut().filter(|w| w.key == key) {
						w.created(rtc_server, rtc_channel);
					}
				}
			}
			Ev::StreamServer { key, token, endpoint } => {
				if let Some(c) = &mut self.call {
					if let Some(s) = c.share.as_mut().filter(|s| s.key == key) {
						s.server(token, endpoint);
					} else if let Some(w) = c.watch.as_mut().filter(|w| w.key == key) {
						w.server(token, endpoint);
					}
				}
			}
			Ev::StreamDelete { key } => {
				if let Some(c) = &mut self.call {
					if c.share.as_ref().is_some_and(|s| s.key == key) {
						c.share = None;
					}
					if c.watch.as_ref().is_some_and(|w| w.key == key) {
						c.watch = None;
					}
				}
			}
			Ev::Messages { channel, mut list, older } => {
				if Some(channel) != self.selected {
					return;
				}
				self.loading = false;
				self.more = list.len() == 50;
				for m in &mut list {
					m.parts = markup::parse(&m.content);
				}
				if older {
					list.append(&mut self.messages);
					self.messages = list;
				} else {
					self.messages = list;
					self.scroll_bottom = true;
					if let Some(last) = self.messages.last().map(|m| m.id)
						&& self.read.get(&channel).is_none_or(|r| r.0 < last || r.1 > 0)
					{
						self.read.insert(channel, (last, 0));
						let rest = self.rest.clone();
						self.ack_later(channel, last, rest);
					}
				}
			}
			Ev::Gifs(g) => self.gifs = g,
			Ev::Clip { .. } => {} // handled by App, which knows the speaker
			Ev::Status(_) | Ev::Error(_) | Ev::AuthFailed => {}
		}
	}

	fn ack_later(&self, ch: Id, id: Id, rest: Rest) {
		self.rt.spawn(async move { rest.ack(ch, id).await });
	}

	fn voice_state(&mut self, v: VoiceState) {
		if let Some(m) = &v.member
			&& let Some(u) = &m.user
		{
			self.users.entry(u.id).or_insert_with(|| u.clone());
		}
		if v.user_id == self.me.id
			&& let Some(c) = &mut self.call
		{
			if v.channel_id == Some(c.channel) {
				c.set_session(v.session_id.clone());
			} else if c.session_set() {
				// Moved or disconnected by someone else (or another device took over).
				self.call = None;
			}
		}
		match v.channel_id {
			Some(_) => {
				self.voice.insert(v.user_id, v);
			}
			None => {
				self.voice.remove(&v.user_id);
			}
		}
	}

	fn add_guild(&mut self, g: d::Guild, merged: Vec<d::Member>) {
		if g.unavailable && g.channels.is_empty() {
			return;
		}
		let props = g.properties.unwrap_or_default();
		let me = self.me.id;
		let my_roles = merged
			.into_iter()
			.chain(g.members)
			.find(|m| m.user_id.or(m.user.as_ref().map(|u| u.id)) == Some(me))
			.map(|m| m.roles)
			.or_else(|| self.guilds.iter().find(|x| x.id == g.id).map(|x| x.my_roles.clone()))
			.unwrap_or_default();
		for v in g.voice_states {
			let mut v = v;
			v.guild_id = Some(g.id);
			self.voice_state(v);
		}
		let mut info = GuildInfo {
			id: g.id,
			name: props.name.or(g.name).unwrap_or_default(),
			icon: props.icon.or(g.icon),
			owner: props.owner_id.or(g.owner_id).unwrap_or(0),
			roles: g.roles.into_iter().map(|r| (r.id, r.permissions)).collect(),
			my_roles,
			emojis: g.emojis,
			channels: g.channels.iter().map(|c| c.id).collect(),
			order: vec![],
		};
		for mut c in g.channels {
			c.guild_id = Some(g.id);
			self.channels.insert(c.id, c);
		}
		info.order = order(&info, &self.channels, me);
		match self.guilds.iter().position(|x| x.id == info.id) {
			Some(i) => self.guilds[i] = info,
			None => self.guilds.push(info),
		}
	}

	fn sort_dms(&mut self) {
		self.dms = self.channels.values().filter(|c| c.guild_id.is_none() && matches!(c.kind, d::DM | d::GROUP)).map(|c| c.id).collect();
		let ch = &self.channels;
		self.dms.sort_by_key(|id| std::cmp::Reverse(ch[id].last_message_id.unwrap_or(*id)));
	}

	fn channel_name(&self, id: Id) -> String {
		let Some(c) = self.channels.get(&id) else { return "unknown".into() };
		if let Some(n) = c.name.as_ref().filter(|n| !n.is_empty()) {
			return n.clone();
		}
		let names: Vec<&str> = c.recipient_ids.iter().filter_map(|u| self.users.get(u)).map(User::name).collect();
		if names.is_empty() { "Unnamed".into() } else { names.join(", ") }
	}

	fn unread(&self, c: &Channel) -> (bool, u32) {
		let (read, mentions) = self.read.get(&c.id).copied().unwrap_or((u64::MAX, 0));
		(c.last_message_id.is_some_and(|l| l > read) && !c.is_voice(), mentions)
	}

	fn load(&mut self, ch: Id, ctx: &egui::Context) {
		forget(ctx, &self.messages);
		self.messages.clear();
		self.loading = true;
		self.more = false;
		let rest = self.rest.clone();
		self.rt.spawn(async move { rest.messages(ch, None).await });
	}

	fn act(&mut self, a: Act, ctx: &egui::Context, rt: &tokio::runtime::Runtime) {
		let ch = self.selected.unwrap_or(0);
		let rest = self.rest.clone();
		match a {
			Act::Select(id) => {
				if self.selected != Some(id) {
					self.selected = Some(id);
					self.typing.clear();
					self.reply = None;
					self.editing = None;
					self.load(id, ctx);
				}
			}
			Act::Reply(id) => {
				self.reply = Some(id);
				self.editing = None;
				ctx.memory_mut(|m| m.request_focus(egui::Id::unique("composer")));
			}
			Act::Edit(id) => {
				if let Some(m) = self.messages.iter().find(|m| m.id == id) {
					self.composer = m.content.clone();
					self.editing = Some(id);
					self.reply = None;
					ctx.memory_mut(|m| m.request_focus(egui::Id::unique("composer")));
				}
			}
			Act::Delete(id) => {
				rt.spawn(async move { rest.delete(ch, id).await });
			}
			Act::AskDelete(id) => self.deleting = Some(id),
			Act::React(id, e, add) => {
				rt.spawn(async move { rest.react(ch, id, e, add).await });
			}
			Act::PickReaction(id) => self.picker = Picker::Emoji(Some(id)),
			Act::Older => {
				if let Some(first) = self.messages.first().map(|m| m.id) {
					self.loading = true;
					rt.spawn(async move { rest.messages(ch, Some(first)).await });
				}
			}
			Act::Join(id) => self.join(id, rt),
			Act::Watch(user, channel) => {
				let guild = self.channels.get(&channel).and_then(|c| c.guild_id);
				if self.call.as_ref().is_none_or(|c| c.channel != channel) {
					self.join(channel, rt);
				}
				if let Some(c) = &mut self.call {
					if let Some(w) = c.watch.take() {
						let _ = self.gw.send(d::stream_delete(&w.key));
					}
					let key = d::stream_key(guild, channel, user);
					let _ = self.gw.send(d::stream_watch(&key));
					c.watch = Some(voice::Watch::new(key, user));
				}
			}
			Act::Open(url) => ctx.open_url(egui::OpenUrl::new_tab(url)),
			Act::View(md) => self.viewer = Some(md),
			Act::Clip(id, url) => {
				let stop = self.player.as_ref().is_some_and(|p| p.id == id);
				self.player = None;
				if !stop {
					self.clip_loading = Some(id);
					rt.spawn(async move { rest.clip(id, url).await });
				}
			}
		}
	}

	fn join(&mut self, channel: Id, rt: &tokio::runtime::Runtime) {
		self.leave();
		let Some(c) = self.channels.get(&channel) else { return };
		let guild = c.guild_id;
		let peer = (c.kind == d::DM).then(|| c.recipient_ids.first().copied()).flatten();
		let empty = !self.voice.values().any(|v| v.channel_id == Some(channel));
		let ring = guild.is_none() && empty;
		self.call = Some(Call::new(channel, guild, peer, self.me.id, ring));
		if self.ringing == Some(channel) {
			self.ringing = None;
		}
		let _ = self.gw.send(d::voice_state(guild, Some(channel), false, false));
		let _ = rt;
	}

	fn leave(&mut self) {
		if let Some(c) = self.call.take() {
			if let Some(s) = &c.share {
				let _ = self.gw.send(d::stream_delete(&s.key));
			}
			let _ = self.gw.send(d::voice_state(c.guild, None, false, false));
		}
	}

	fn send(&mut self, rt: &tokio::runtime::Runtime) {
		let Some(ch) = self.selected else { return };
		let text = self.composer.trim().to_owned();
		if text.is_empty() && self.files.is_empty() {
			return;
		}
		self.composer.clear();
		let rest = self.rest.clone();
		if let Some(id) = self.editing.take() {
			rt.spawn(async move { rest.edit(ch, id, text).await });
			return;
		}
		let text = self.custom_emoji(&text);
		let (reply, files) = (self.reply.take(), std::mem::take(&mut self.files));
		self.typing_sent = None;
		self.scroll_bottom = true;
		let pastes: Vec<PathBuf> = files.iter().filter(|f| is_paste(f)).cloned().collect();
		rt.spawn(async move {
			rest.send(ch, text, reply, files).await;
			for p in pastes {
				let _ = std::fs::remove_file(p);
			}
		});
	}

	/// `:name:` becomes a custom emoji from this server, then any server.
	fn custom_emoji(&self, text: &str) -> String {
		let guild = self.selected.and_then(|c| self.channels.get(&c)).and_then(|c| c.guild_id);
		let mut out = String::with_capacity(text.len());
		let mut rest = text;
		while let Some(start) = rest.find(':') {
			out.push_str(&rest[..start]);
			let after = &rest[start + 1..];
			let found = after.find(':').map(|end| &after[..end]).filter(|n| !n.is_empty() && n.chars().all(|c| c.is_alphanumeric() || c == '_'));
			let nitro = self.me.premium_type.unwrap_or(0) > 0;
			let emoji = found.and_then(|name| {
				let mut gs: Vec<&GuildInfo> = self.guilds.iter().filter(|g| nitro || Some(g.id) == guild).collect();
				gs.sort_by_key(|g| Some(g.id) != guild);
				gs.iter().flat_map(|g| &g.emojis).find(|e| e.name.as_deref() == Some(name) && (nitro || !e.animated)).cloned()
			});
			match (found, emoji) {
				(Some(name), Some(e)) => {
					let a = if e.animated { "a" } else { "" };
					out.push_str(&format!("<{a}:{name}:{}>", e.id.unwrap_or(0)));
					rest = &after[name.len() + 1..];
				}
				_ => {
					out.push(':');
					rest = after;
				}
			}
		}
		out.push_str(rest);
		out
	}
}

/// Drop decoded media of messages leaving view; avatars and emoji stay cached.
/// Clipboard image → temp PNG, so it rides the normal attachment upload.
fn save_paste(img: &egui::ColorImage) -> Option<PathBuf> {
	let [w, h] = img.size;
	let px = img.pixels.iter().flat_map(|c| c.to_srgba_unmultiplied()).collect();
	let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_millis();
	let path = std::env::temp_dir().join(format!("rustcord-paste-{ms}.png"));
	image::RgbaImage::from_raw(w as u32, h as u32, px)?.save(&path).ok()?;
	Some(path)
}

fn is_paste(p: &std::path::Path) -> bool {
	p.starts_with(std::env::temp_dir()) && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("rustcord-paste-"))
}

fn forget(ctx: &egui::Context, msgs: &[Message]) {
	for m in msgs {
		for md in media_of(m) {
			ctx.forget_image(&still(&md.url));
			ctx.forget_image(&anim(&md.url));
		}
	}
}

fn perms(g: &GuildInfo, c: &Channel, me: Id) -> u64 {
	if g.owner == me {
		return u64::MAX;
	}
	let mut p = g.roles.get(&g.id).copied().unwrap_or(0);
	for r in &g.my_roles {
		p |= g.roles.get(r).copied().unwrap_or(0);
	}
	if p & ADMIN != 0 {
		return u64::MAX;
	}
	let ow = &c.permission_overwrites;
	if let Some(o) = ow.iter().find(|o| o.id == g.id) {
		p = (p & !o.deny) | o.allow;
	}
	let (mut allow, mut deny) = (0, 0);
	for o in ow.iter().filter(|o| !o.is_member() && g.my_roles.contains(&o.id)) {
		allow |= o.allow;
		deny |= o.deny;
	}
	p = (p & !deny) | allow;
	if let Some(o) = ow.iter().find(|o| o.is_member() && o.id == me) {
		p = (p & !o.deny) | o.allow;
	}
	p
}

fn order(g: &GuildInfo, channels: &HashMap<Id, Channel>, me: Id) -> Vec<Id> {
	let key = |c: &&Channel| (c.is_voice(), c.position, c.id);
	let all: Vec<&Channel> = g.channels.iter().filter_map(|id| channels.get(id)).collect();
	let visible = |c: &&Channel| c.kind != d::CATEGORY && c.is_text() && perms(g, c, me) & VIEW != 0;
	let mut top: Vec<&Channel> = all.iter().copied().filter(|c| c.parent_id.is_none()).filter(visible).collect();
	top.sort_by_key(key);
	let mut out: Vec<Id> = top.iter().map(|c| c.id).collect();
	let mut cats: Vec<&Channel> = all.iter().copied().filter(|c| c.kind == d::CATEGORY).collect();
	cats.sort_by_key(|c| (c.position, c.id));
	for cat in cats {
		let mut kids: Vec<&Channel> = all.iter().copied().filter(|c| c.parent_id == Some(cat.id)).filter(visible).collect();
		if kids.is_empty() {
			continue;
		}
		kids.sort_by_key(key);
		out.push(cat.id);
		out.extend(kids.iter().map(|c| c.id));
	}
	out
}

// ---------- drawing ----------

/// System fonts fill in glyphs egui's own fonts lack (emoji, CJK, symbols).
/// Windows' Segoe UI Emoji/Symbol sit higher on the line than egui's UI font, so they are nudged down.
pub fn install_fonts(ctx: &egui::Context) {
	struct Fonts(egui_system_fonts::SystemFontProvider);
	impl egui::FontProvider for Fonts {
		fn font_for(&self, r: &egui::FallbackRequest<'_>) -> Option<egui::FontInsert> {
			let mut f = self.0.font_for(r)?;
			if f.name.contains("Emoji") || f.name.contains("Symbol") {
				f.data.tweak.y_offset_factor = EMOJI_Y;
			}
			Some(f)
		}
	}
	ctx.add_font_provider(std::sync::Arc::new(Fonts(egui_system_fonts::SystemFontProvider::new())));
}
/// Measured on Windows: Segoe UI Emoji centred on egui's text line at 0.2 of the font size.
const EMOJI_Y: f32 = 0.2;

pub fn style(ctx: &egui::Context) {
	ctx.set_theme(egui::ThemePreference::Dark);
	ctx.all_styles_mut(|s| {
		s.spacing.item_spacing = vec2(4.0, 1.0);
		s.spacing.button_padding = vec2(4.0, 1.0);
		s.spacing.interact_size.y = 15.0;
		s.spacing.indent = 10.0;
		s.visuals.override_text_color = Some(TEXT);
		s.visuals.panel_fill = BG;
		s.visuals.window_fill = SIDE;
		s.visuals.extreme_bg_color = Color32::from_rgb(24, 25, 28);
		use egui::TextStyle::*;
		for (style, f) in s.text_styles.iter_mut() {
			f.size = match style {
				Small => 9.5,
				Heading => 14.0,
				Monospace => 11.0,
				_ => 11.5,
			};
		}
	});
}

fn anim(url: &str) -> String {
	// egui animates only URIs whose path ends in .gif; a dummy parameter does that.
	if url.contains('?') { format!("{url}&_=.gif") } else { format!("{url}?_=.gif") }
}
fn still(url: &str) -> String {
	if url.contains('?') { url.to_owned() } else { format!("{url}?s") }
}

// ponytail: process-wide media switches mirrored from Settings each frame, so the free `media` fn needn't thread them.
static IMAGES: AtomicBool = AtomicBool::new(true);
static GIFS: AtomicBool = AtomicBool::new(true);

/// Image that loads only when on screen and animates only when hovered (or always).
/// With images off it paints a faint placeholder and loads nothing; with GIFs off only the first frame is decoded.
fn media(ui: &mut Ui, url: &str, size: Vec2, animated: bool, always: bool, round: f32) -> egui::Response {
	let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
	if !IMAGES.load(Relaxed) {
		ui.painter().rect_filled(rect, CornerRadius::same(round as u8), Color32::from_white_alpha(8));
	} else if ui.is_rect_visible(rect) {
		let uri = if animated && GIFS.load(Relaxed) && (always || resp.hovered()) { anim(url) } else { still(url) };
		egui::Image::new(uri).corner_radius(CornerRadius::same(round as u8)).show_loading_spinner(false).paint_at(ui, rect);
	}
	resp
}

fn fit(w: Option<u32>, h: Option<u32>, max: Vec2) -> Vec2 {
	let (w, h) = (w.unwrap_or(300).max(1) as f32, h.unwrap_or(200).max(1) as f32);
	let s = (max.x / w).min(max.y / h).min(1.0);
	vec2((w * s).round(), (h * s).round())
}

/// Ask Discord's media proxy for a pre-shrunk copy; other hosts get the URL as is.
fn sized(url: &str, size: Vec2) -> String {
	if !url.contains(".discordapp.") {
		return url.to_owned();
	}
	let sep = if url.contains('?') { '&' } else { '?' };
	format!("{url}{sep}width={}&height={}", size.x as u32, size.y as u32)
}

fn gifv(e: &d::Embed) -> Option<String> {
	d::small_gif(&e.video.as_ref()?.url)
}

/// One image a message shows: `url` at `size` inline; `base`/`natural` feed the full-size viewer.
#[derive(Clone)]
struct Media {
	url: String,
	size: Vec2,
	animated: bool,
	base: String,
	natural: (Option<u32>, Option<u32>),
	original: String,
}

fn media_of(m: &Message) -> Vec<Media> {
	let mut out = vec![];
	for a in &m.attachments {
		let is_img = a.content_type.as_deref().is_some_and(|t| t.starts_with("image/")) || a.width.is_some();
		if is_img && !a.content_type.as_deref().is_some_and(|t| t.starts_with("video/")) {
			let size = fit(a.width, a.height, vec2(420.0, 300.0));
			let animated = a.content_type.as_deref() == Some("image/gif") || a.filename.ends_with(".gif");
			let src = if a.proxy_url.is_empty() { &a.url } else { &a.proxy_url };
			out.push(Media { url: sized(src, size), size, animated, base: src.clone(), natural: (a.width, a.height), original: a.url.clone() });
		}
	}
	for e in &m.embeds {
		if e.kind == "gifv"
			&& let Some(g) = gifv(e)
		{
			let v = e.video.as_ref().unwrap();
			let original = e.url.clone().unwrap_or_else(|| g.clone());
			out.push(Media { url: g.clone(), size: fit(v.width, v.height, vec2(300.0, 220.0)), animated: true, base: g, natural: (v.width, v.height), original });
		} else if let Some(i) = e.image.as_ref().or(if e.kind == "image" { e.thumbnail.as_ref() } else { None }) {
			let size = fit(i.width, i.height, vec2(400.0, 300.0));
			let src = i.proxy_url.as_deref().unwrap_or(&i.url);
			out.push(Media { url: sized(src, size), size, animated: src.contains(".gif"), base: src.to_owned(), natural: (i.width, i.height), original: i.url.clone() });
		}
	}
	for st in &m.sticker_items {
		if st.format_type != 3 {
			let url = format!("https://media.discordapp.net/stickers/{}.png?size=160", st.id);
			out.push(Media { url: url.clone(), size: vec2(140.0, 140.0), animated: false, base: url.clone(), natural: (Some(160), Some(160)), original: url });
		}
	}
	out
}

fn badge(ui: &mut Ui, n: u32) {
	if n > 0 {
		Frame::NONE.fill(LIVE).corner_radius(CornerRadius::same(8)).inner_margin(Margin::symmetric(5, 0)).show(ui, |ui| {
			ui.label(RichText::new(n.min(99).to_string()).small().color(Color32::WHITE));
		});
	}
}

/// Every sidebar row is exactly this tall, visible or not, so the list never shifts while scrolling.
const ROW_H: f32 = 17.0;

/// Reserves the next sidebar row. Returns its rect only when it is on screen; off-screen rows
/// cost no text building or layout, which keeps long DM/server lists cheap.
pub fn slot(ui: &mut Ui) -> Option<egui::Rect> {
	let rect = egui::Rect::from_min_size(ui.cursor().min, vec2(ui.available_width().max(0.0), ROW_H));
	if ui.is_rect_visible(rect) {
		Some(rect)
	} else {
		ui.advance_cursor_after_rect(rect);
		None
	}
}

pub fn row(ui: &mut Ui, rect: egui::Rect, text: RichText, selected: bool, mentions: u32) -> egui::Response {
	let b = egui::Button::selectable(selected, text).truncate().min_size(vec2(0.0, ROW_H));
	let r = ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| ui.add(b)).inner;
	ui.advance_cursor_after_rect(rect);
	if mentions > 0 {
		// Painted, not laid out, so badges never widen the sidebar.
		let n = mentions.min(99).to_string();
		let font = egui::FontId::proportional(9.5);
		let w = 8.0 + 5.5 * n.len() as f32;
		let c = egui::pos2(rect.right() - w / 2.0 - 2.0, rect.center().y);
		let rect = egui::Rect::from_center_size(c, vec2(w, 13.0));
		ui.painter().rect_filled(rect, CornerRadius::same(7), LIVE);
		ui.painter().text(c, egui::Align2::CENTER_CENTER, n, font, Color32::WHITE);
	}
	r
}

impl Session {
	fn sidebar(&mut self, ui: &mut Ui, acts: &mut Vec<Act>, rt: &tokio::runtime::Runtime) {
		let voice_h = if self.call.is_some() { 64.0 } else { 0.0 };
		egui::ScrollArea::vertical()
			.auto_shrink([false; 2])
			.max_height(ui.available_height() - voice_h)
			.show(ui, |ui| {
				let id = ui.make_persistent_id("dms");
				egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, true)
					.show_header(ui, |ui| {
						let n: u32 = self.dms.iter().filter_map(|c| self.read.get(c)).map(|r| r.1).sum();
						ui.label(RichText::new("Direct Messages").strong());
						badge(ui, n);
					})
					.body(|ui| {
						for &c in &self.dms {
							let Some(rect) = slot(ui) else { continue };
							let Some(ch) = self.channels.get(&c) else { continue };
							let (unread, m) = self.unread(ch);
							let in_call = self.voice.values().any(|v| v.channel_id == Some(c));
							let mut t = RichText::new(format!("{}{}", if in_call { "📞 " } else { "" }, self.channel_name(c)));
							t = if unread { t.strong().color(Color32::WHITE) } else { t.color(DIM) };
							if row(ui, rect, t, self.selected == Some(c), m).clicked() {
								acts.push(Act::Select(c));
							}
						}
					});
				let me = self.me.id;
				for g in &self.guilds {
					let id = ui.make_persistent_id(("g", g.id));
					let mentions: u32 = g.order.iter().filter_map(|c| self.read.get(c)).map(|r| r.1).sum();
					let unread = g.order.iter().any(|c| self.channels.get(c).is_some_and(|c| self.unread(c).0));
					egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false)
						.show_header(ui, |ui| {
							match &g.icon {
								Some(h) => {
									media(ui, &format!("https://cdn.discordapp.com/icons/{}/{h}.png?size=32", g.id), vec2(14.0, 14.0), false, false, 3.0);
								}
								None => {
									ui.add_space(14.0);
								}
							}
							let t = RichText::new(&g.name);
							ui.add(egui::Label::new(if unread { t.strong().color(Color32::WHITE) } else { t }).truncate());
							badge(ui, mentions);
						})
						.body(|ui| {
							for &cid in &g.order {
								let Some(c) = self.channels.get(&cid) else { continue };
								if c.kind == d::CATEGORY {
									ui.add_space(2.0);
									ui.label(RichText::new(c.name.as_deref().unwrap_or("").to_uppercase()).small().color(DIM));
									continue;
								}
								let Some(rect) = slot(ui) else {
									if c.is_voice() {
										self.voice_members(ui, cid, me, acts);
									}
									continue;
								};
								let name = c.name.as_deref().unwrap_or("");
								let (unread, m) = self.unread(c);
								let prefix = if c.is_voice() { "🔊 " } else { "# " };
								let mut t = RichText::new(format!("{prefix}{name}"));
								t = if unread { t.strong().color(Color32::WHITE) } else { t.color(DIM) };
								let r = row(ui, rect, t, self.selected == Some(cid), m);
								if r.clicked() {
									acts.push(Act::Select(cid));
								}
								if c.is_voice() {
									if r.double_clicked() {
										acts.push(Act::Join(cid));
									}
									r.on_hover_text("Double-click to join");
									self.voice_members(ui, cid, me, acts);
								}
							}
						});
				}
			});
		let mut leave = false;
		if let Some(c) = &mut self.call {
			ui.separator();
			let name = if let Some(ch) = self.channels.get(&c.channel) {
				ch.name.clone().unwrap_or_else(|| "Call".into())
			} else {
				"Call".into()
			};
			ui.label(RichText::new(format!("🔊 {name}")).strong().color(SPEAK));
			let share_status = c.share.as_ref().map(|s| *s.status.lock().unwrap());
			ui.label(RichText::new(share_status.map_or(c.status.clone(), |s| format!("{} · {s}", c.status))).small().color(DIM));
			ui.horizontal(|ui| {
				let (mut m, mut dd) = (c.muted, c.deafened);
				let mic = if m { "🔇" } else { "🎤" };
				ui.toggle_value(&mut m, mic).on_hover_text("Mute");
				ui.toggle_value(&mut dd, "🎧").on_hover_text("Deafen");
				if (m, dd) != (c.muted, c.deafened) {
					c.set_controls(m, dd);
					let _ = self.gw.send(d::voice_state(c.guild, Some(c.channel), m, dd));
				}
				if c.share.is_some() {
					if ui.button(RichText::new("■ Stop").color(LIVE)).clicked()
						&& let Some(s) = c.share.take()
					{
						let _ = self.gw.send(d::stream_delete(&s.key));
					}
				} else if discord_voice::screen::supported() && ui.button("🖥 Share").clicked() {
					self.share_sources = Some(discord_voice::screen::sources().unwrap_or_default());
				}
				if ui.button(RichText::new("✖").color(LIVE)).on_hover_text("Disconnect").clicked() {
					leave = true;
				}
			});
		}
		if leave {
			self.leave();
		}
		let _ = rt;
	}

	fn voice_members(&self, ui: &mut Ui, channel: Id, me: Id, acts: &mut Vec<Act>) {
		for v in self.voice.values().filter(|v| v.channel_id == Some(channel)) {
			let name = self.users.get(&v.user_id).map_or("…", User::name);
			let speaking = self.call.as_ref().is_some_and(|c| c.channel == channel && c.speaking(v.user_id));
			ui.horizontal(|ui| {
				ui.add_space(18.0);
				let mut t = RichText::new(name).small();
				if speaking {
					t = t.color(SPEAK);
				}
				ui.label(t);
				if v.self_mute || v.mute {
					ui.label(RichText::new("🔇").small().color(DIM));
				}
				if v.self_deaf || v.deaf {
					ui.label(RichText::new("🎧").small().color(DIM));
				}
				if v.self_stream && v.user_id != me {
					let b = egui::Button::new(RichText::new("LIVE").small().strong().color(Color32::WHITE)).fill(LIVE).small();
					if ui.add(b).on_hover_text("Watch stream").clicked() {
						acts.push(Act::Watch(v.user_id, channel));
					}
				} else if v.self_stream {
					ui.label(RichText::new("LIVE").small().color(LIVE));
				}
			});
		}
	}

	fn main(&mut self, ui: &mut Ui, acts: &mut Vec<Act>, animate: bool, offset: time::UtcOffset, rt: &tokio::runtime::Runtime) {
		if let Some(ch) = self.ringing {
			Frame::NONE.fill(Color32::from_rgb(40, 70, 50)).inner_margin(Margin::same(6)).corner_radius(CornerRadius::same(4)).show(ui, |ui| {
				ui.horizontal(|ui| {
					ui.label(RichText::new(format!("📞 Incoming call · {}", self.channel_name(ch))).strong());
					if ui.button("Join").clicked() {
						acts.push(Act::Join(ch));
						acts.push(Act::Select(ch));
					}
					if ui.button("Ignore").clicked() {
						self.ringing = None;
					}
				});
			});
		}
		let Some(ch) = self.selected else {
			ui.centered_and_justified(|ui| ui.label(RichText::new(if self.ready { "Pick a conversation" } else { "Connecting…" }).color(DIM)));
			return;
		};
		let Some(c) = self.channels.get(&ch).cloned() else { return };
		// Header
		ui.horizontal(|ui| {
			let name = self.channel_name(ch);
			let prefix = match c.kind {
				d::DM => "@",
				d::GROUP => "👥 ",
				_ if c.is_voice() => "🔊 ",
				_ => "#",
			};
			ui.label(RichText::new(format!("{prefix}{name}")).strong().size(13.0));
			if let Some(t) = &c.topic {
				ui.add(egui::Label::new(RichText::new(t.replace('\n', " ")).color(DIM)).truncate());
			}
			ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
				let in_this = self.call.as_ref().is_some_and(|x| x.channel == ch);
				if (c.is_voice() || c.guild_id.is_none()) && !in_this {
					let label = if c.is_voice() { "Join voice" } else { "📞 Call" };
					if ui.button(label).clicked() {
						acts.push(Act::Join(ch));
					}
				}
				if c.guild_id.is_none() {
					let me = self.me.id;
					let others: Vec<&VoiceState> = self.voice.values().filter(|v| v.channel_id == Some(ch) && v.user_id != me).collect();
					for v in others {
						let n = self.users.get(&v.user_id).map_or("…", User::name);
						if v.self_stream {
							if ui.add(egui::Button::new(RichText::new(format!("LIVE {n}")).small().color(Color32::WHITE)).fill(LIVE)).clicked() {
								acts.push(Act::Watch(v.user_id, ch));
							}
						} else {
							let sp = self.call.as_ref().is_some_and(|x| x.speaking(v.user_id));
							ui.label(RichText::new(format!("🔊 {n}")).small().color(if sp { SPEAK } else { DIM }));
						}
					}
				}
			});
		});
		ui.separator();

		// Stream viewer
		let mut stop_watch = None;
		if let Some(w) = self.call.as_ref().and_then(|c| c.watch.as_ref()) {
			let status = *w.status.lock().unwrap();
			ui.horizontal(|ui| {
				let n = self.users.get(&w.user).map_or("…", User::name);
				ui.label(RichText::new(format!("🖥 {n} · {status}")).small().color(DIM));
				if ui.small_button("Stop watching").clicked() {
					stop_watch = Some(w.key.clone());
				}
			});
			if let Some(t) = &w.texture {
				let max = vec2(ui.available_width(), ui.available_height() * 0.55);
				let size = t.size_vec2();
				let s = (max.x / size.x).min(max.y / size.y);
				ui.vertical_centered(|ui| ui.add(egui::Image::new(egui::load::SizedTexture::new(t.id(), size * s))));
			}
			ui.separator();
		}
		if let Some(key) = stop_watch {
			let _ = self.gw.send(d::stream_delete(&key));
			if let Some(c) = &mut self.call {
				c.watch = None;
			}
		}

		// Composer
		let mut send = false;
				egui::Panel::bottom("composer").frame(Frame::NONE.inner_margin(Margin::symmetric(0, 4))).show(ui, |ui| {
			if !self.typing.is_empty() {
				let names: Vec<&str> = self.typing.iter().map(|t| t.1.as_str()).collect();
				ui.label(RichText::new(format!("{} typing…", names.join(", "))).small().color(DIM));
			}
			if let Some(r) = self.reply.and_then(|r| self.messages.iter().find(|m| m.id == r)) {
				let mut cancel = false;
				ui.horizontal(|ui| {
					ui.label(RichText::new(format!("↪ Replying to {}", r.display_name())).small().color(DIM));
					cancel = ui.small_button("✖").clicked() || ui.input(|i| i.key_pressed(Key::Escape));
				});
				if cancel {
					self.reply = None;
				}
			}
			if self.editing.is_some() {
				let mut cancel = false;
				ui.horizontal(|ui| {
					ui.label(RichText::new("✏ Editing message · Esc to cancel").small().color(DIM));
					cancel = ui.small_button("✖").clicked() || ui.input(|i| i.key_pressed(Key::Escape));
				});
				if cancel {
					self.editing = None;
					self.composer.clear();
				}
			}
			let (pasted, dropped) = ui.input(|i| {
				let p: Vec<_> = i.events.iter().filter_map(|e| if let egui::Event::PasteImage(img) = e { Some(img.clone()) } else { None }).collect();
				(p, i.raw.dropped_files.iter().map(|f| f.path().to_owned()).collect::<Vec<_>>())
			});
			for img in pasted {
				if let Some(p) = save_paste(&img) {
					self.files.push(p);
				}
			}
			self.files.extend(dropped);
			self.files.truncate(10);
			if !self.files.is_empty() {
				let mut remove = None;
				ui.horizontal_wrapped(|ui| {
					for (i, f) in self.files.iter().enumerate() {
						let n = f.file_name().map_or("file".into(), |n| n.to_string_lossy().into_owned());
						if ui.small_button(format!("📎 {n} ✖")).clicked() {
							remove = Some(i);
						}
					}
				});
				if let Some(i) = remove {
					self.files.remove(i);
				}
			}
			ui.horizontal(|ui| {
				if ui.button("➕").on_hover_text("Attach files").clicked()
					&& let Some(f) = rfd::FileDialog::new().pick_files()
				{
					self.files.extend(f.into_iter().take(10));
				}
				let id = egui::Id::unique("composer");
				let enter = ui.memory(|m| m.has_focus(id)) && ui.input_mut(|i| !i.modifiers.shift && i.consume_key(Modifiers::NONE, Key::Enter));
				let w = ui.available_width() - 70.0;
				let hint = format!("Message {}", self.channel_name(ch));
				let r = ui.add(egui::TextEdit::multiline(&mut self.composer).id(id).desired_rows(1).desired_width(w).hint_text(hint));
				if r.changed() && !self.composer.is_empty() && self.typing_sent.is_none_or(|t| t.elapsed() > Duration::from_secs(8)) {
					self.typing_sent = Some(Instant::now());
					let rest = self.rest.clone();
					rt.spawn(async move { rest.typing(ch).await });
				}
				if ui.button("😀").on_hover_text("Emoji").clicked() {
					self.picker = if self.picker == Picker::Emoji(None) { Picker::None } else { Picker::Emoji(None) };
				}
				if ui.button("GIF").clicked() {
					self.picker = if self.picker == Picker::Gif { Picker::None } else { Picker::Gif };
					if self.picker == Picker::Gif && self.gifs.is_empty() {
						let rest = self.rest.clone();
						rt.spawn(async move { rest.favorite_gifs().await });
					}
				}
				send = enter;
				if self.composer.is_empty() && self.editing.is_none() && ui.input(|i| i.key_pressed(Key::ArrowUp)) && ui.memory(|m| m.has_focus(id)) {
					if let Some(m) = self.messages.iter().rev().find(|m| m.author.id == self.me.id) {
						acts.push(Act::Edit(m.id));
					}
				}
			});
		});
		if send {
			self.send(rt);
		}

		// Messages
		let scroll_bottom = std::mem::take(&mut self.scroll_bottom) && !self.messages.is_empty();
		let area = egui::ScrollArea::vertical().auto_shrink([false; 2]).stick_to_bottom(true).id_salt(("msgs", ch));
		let guild = c.guild_id.and_then(|g| self.guilds.iter().find(|x| x.id == g));
		let last_h = self.msgs_h;
		let ctx = View { s: self, guild, animate, offset };
		let h = area
			.show(ui, |ui| {
				// Short conversations sit at the bottom, next to the composer, like a chat.
				ui.add_space((ui.available_height() - last_h).max(0.0));
				let top = ui.cursor().top();
				if ctx.s.more && ui.button(if ctx.s.loading { "Loading…" } else { "Load older messages" }).clicked() {
					acts.push(Act::Older);
				}
				if ctx.s.loading && ctx.s.messages.is_empty() {
					ui.label(RichText::new("Loading…").color(DIM));
				}
				let mut prev: Option<&Message> = None;
				for m in &ctx.s.messages {
					ctx.message(ui, m, prev, acts);
					prev = Some(m);
				}
				if scroll_bottom {
					ui.scroll_to_cursor(Some(egui::Align::BOTTOM));
				}
				ui.cursor().top() - top
			})
			.inner;
		if (h - self.msgs_h).abs() > 0.5 {
			self.msgs_h = h;
			ui.ctx().request_repaint(); // settle the spacer on the next frame
		}
	}

	fn pickers(&mut self, ctx: &egui::Context, acts: &mut Vec<Act>, rt: &tokio::runtime::Runtime) {
		let guild = self.selected.and_then(|c| self.channels.get(&c)).and_then(|c| c.guild_id);
		if let Some(v) = &self.viewer {
			let avail = ctx.content_rect().size() * 0.88 - vec2(0.0, 30.0);
			let size = fit(v.natural.0, v.natural.1, avail);
			let full = sized(&v.base, size);
			let uri = if v.animated && GIFS.load(Relaxed) { anim(&full) } else { still(&full) };
			let mut close = false;
			let modal = egui::Modal::new(egui::Id::unique("viewer")).show(ctx, |ui| {
				let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
				egui::Image::new(uri.clone()).corner_radius(CornerRadius::same(3)).paint_at(ui, rect);
				close |= resp.clicked();
				ui.horizontal(|ui| {
					if ui.button("Open in browser").clicked() {
						ctx.open_url(egui::OpenUrl::new_tab(&v.original));
					}
					if ui.button("Copy link").clicked() {
						ctx.copy_text(v.original.clone());
					}
					close |= ui.button("Close").clicked();
				});
			});
			if close || modal.should_close() {
				ctx.forget_image(&uri);
				self.viewer = None;
			}
		}
		if let Some(id) = self.deleting {
			let mut done = None;
			let modal = egui::Modal::new(egui::Id::unique("delete")).show(ctx, |ui| {
				ui.label("Delete this message? This can't be undone.");
				ui.horizontal(|ui| {
					if ui.button(RichText::new("Delete").color(LIVE)).clicked() {
						done = Some(true);
					}
					if ui.button("Cancel").clicked() {
						done = Some(false);
					}
				});
			});
			if modal.should_close() {
				done = done.or(Some(false));
			}
			if let Some(yes) = done {
				self.deleting = None;
				if yes {
					acts.push(Act::Delete(id));
				}
			}
		}
		if let Picker::Emoji(target) = self.picker {
			let nitro = self.me.premium_type.unwrap_or(0) > 0;
			let mut open = true;
			let mut chosen: Option<(String, String)> = None; // (text for composer, reaction key)
			egui::Window::new(if target.is_some() { "Add reaction" } else { "Emoji" })
				.open(&mut open)
				.default_size(vec2(340.0, 360.0))
				.collapsible(false)
				.show(ctx, |ui| {
					egui::ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
						// Without Nitro Discord only allows this server's still emoji.
						let mut gs: Vec<&GuildInfo> = self.guilds.iter().filter(|g| !g.emojis.is_empty() && (nitro || Some(g.id) == guild)).collect();
						gs.sort_by_key(|g| Some(g.id) != guild);
						for g in gs.into_iter().take(50) {
							ui.label(RichText::new(&g.name).small().color(DIM));
							ui.horizontal_wrapped(|ui| {
								for e in &g.emojis {
									let (Some(id), Some(name)) = (e.id, &e.name) else { continue };
									if e.animated && !nitro {
										continue;
									}
									if media(ui, &d::Emoji::url(id, e.animated), vec2(26.0, 26.0), e.animated, false, 0.0).on_hover_text(format!(":{name}:")).clicked() {
										// The composer shows the readable shortcode; send() turns it into the tag.
										chosen = Some((format!(":{name}:"), format!("{name}:{id}")));
									}
								}
							});
						}
						ui.label(RichText::new("Emoji").small().color(DIM));
						ui.horizontal_wrapped(|ui| {
							for e in EMOJIS.split(' ') {
								if ui.add(egui::Button::new(RichText::new(e).size(18.0)).frame(false)).clicked() {
									chosen = Some((e.to_owned(), e.to_owned()));
								}
							}
						});
					});
				});
			if let Some((text, key)) = chosen {
				match target {
					Some(m) => {
						acts.push(Act::React(m, key, true));
						open = false;
					}
					None => self.composer.push_str(&text),
				}
			}
			if !open {
				self.picker = Picker::None;
			}
		}
		if self.picker == Picker::Gif {
			let mut open = true;
			let mut send = None;
			egui::Window::new("GIFs").open(&mut open).default_size(vec2(420.0, 440.0)).collapsible(false).show(ctx, |ui| {
				ui.horizontal(|ui| {
					let mut fetch = None;
					if ui.button("★ Favorites").clicked() {
						fetch = Some(None);
					}
					if ui.button("Trending").clicked() {
						fetch = Some(Some(String::new()));
					}
					let r = ui.add(egui::TextEdit::singleline(&mut self.gif_query).hint_text("Search Tenor").desired_width(ui.available_width() - 60.0));
					if (r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))) || ui.button("Search").clicked() {
						fetch = Some(Some(self.gif_query.clone()));
					}
					if let Some(q) = fetch {
						for g in std::mem::take(&mut self.gifs) {
							ctx.forget_image(&still(&g.preview));
						}
						let rest = self.rest.clone();
						match q {
							None => rt.spawn(async move { rest.favorite_gifs().await }),
							Some(q) => rt.spawn(async move { rest.gifs(q).await }),
						};
					}
				});
				egui::ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
					ui.horizontal_wrapped(|ui| {
						for g in &self.gifs {
							let size = fit(Some(g.width), Some(g.height), vec2(126.0, 100.0));
							if media(ui, &g.preview, size, false, false, 3.0).clicked() {
								send = Some(g.url.clone());
							}
						}
					});
				});
			});
			if let (Some(url), Some(ch)) = (send, self.selected) {
				let rest = self.rest.clone();
				rt.spawn(async move { rest.send(ch, url, None, vec![]).await });
				open = false;
			}
			if !open {
				self.picker = Picker::None;
				for g in std::mem::take(&mut self.gifs) {
					ctx.forget_image(&still(&g.preview));
				}
			}
		}
		if let Some(sources) = &self.share_sources {
			let mut open = true;
			let mut start = None;
			egui::Window::new("Share your screen").open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
				const Q: [(&str, u32, u32); 3] = [("720p 30fps", 720, 30), ("1080p 30fps", 1080, 30), ("1080p 60fps", 1080, 60)];
				egui::ComboBox::from_label("Quality").selected_text(Q[self.share_quality].0).show_ui(ui, |ui| {
					for (i, q) in Q.iter().enumerate() {
						ui.selectable_value(&mut self.share_quality, i, q.0);
					}
				});
				if discord_voice::screen::audio_supported() {
					ui.checkbox(&mut self.share_audio, "Include system audio");
				}
				ui.separator();
				if sources.is_empty() {
					ui.label("No screens or windows found.");
				}
				egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
					for src in sources {
						if ui.button(&src.name).clicked() {
							let (_, h, fps) = Q[self.share_quality];
							start = voice::share_settings(src, h, fps, self.share_audio);
						}
					}
				});
			});
			if let Some(settings) = start
				&& let Some(c) = &mut self.call
			{
				let key = d::stream_key(c.guild, c.channel, self.me.id);
				let _ = self.gw.send(d::stream_create(c.guild, c.channel));
				let _ = self.gw.send(d::stream_paused(&key, false));
				c.share = Some(voice::Share::new(key, settings));
				open = false;
			}
			if !open {
				self.share_sources = None;
			}
		}
	}
}

/// Read-only view used while drawing messages, so actions are collected, not applied.
struct View<'a> {
	s: &'a Session,
	guild: Option<&'a GuildInfo>,
	animate: bool,
	offset: time::UtcOffset,
}

impl View<'_> {
	fn time(&self, id: Id) -> String {
		let ms = d::snowflake_ms(id);
		let Ok(t) = time::OffsetDateTime::from_unix_timestamp(ms / 1000) else { return String::new() };
		let t = t.to_offset(self.offset);
		let now = time::OffsetDateTime::now_utc().to_offset(self.offset);
		if t.date() == now.date() {
			format!("{:02}:{:02}", t.hour(), t.minute())
		} else {
			format!("{}-{:02}-{:02} {:02}:{:02}", t.year(), t.month() as u8, t.day(), t.hour(), t.minute())
		}
	}

	fn message(&self, ui: &mut Ui, m: &Message, prev: Option<&Message>, acts: &mut Vec<Act>) {
		let me = self.s.me.id;
		let grouped = prev.is_some_and(|p| {
			p.author.id == m.author.id && m.referenced_message.is_none() && d::snowflake_ms(m.id) - d::snowflake_ms(p.id) < 7 * 60_000
		});
		if !grouped {
			ui.add_space(4.0);
		}
		let resp = ui.scope_builder(egui::UiBuilder::new().sense(Sense::click()), |ui| {
			if let Some(r) = &m.referenced_message {
				ui.horizontal(|ui| {
					ui.add_space(28.0);
					let snippet: String = markup::plain(&r.content).chars().take(80).collect();
					ui.add(egui::Label::new(RichText::new(format!("↪ {}: {snippet}", r.display_name())).small().color(DIM)).truncate());
				});
			}
			ui.horizontal_top(|ui| {
				if grouped {
					ui.add_space(22.0);
				} else {
					media(ui, &m.author.avatar_url(), vec2(22.0, 22.0), false, false, 11.0);
				}
				ui.vertical(|ui| {
					if !grouped {
						ui.horizontal(|ui| {
							let color = if m.author.id == me { ACCENT } else { Color32::WHITE };
							ui.label(RichText::new(m.display_name()).strong().color(color));
							if m.author.bot {
								ui.label(RichText::new("BOT").small().color(ACCENT));
							}
							ui.label(RichText::new(self.time(m.id)).small().color(DIM));
						});
					}
					if m.kind != 0 && m.kind != 19 && m.content.is_empty() {
						ui.label(RichText::new(system_text(m.kind)).italics().color(DIM));
					}
					self.content(ui, m, acts);
					if m.edited_timestamp.is_some() {
						ui.label(RichText::new("(edited)").small().color(DIM));
					}
					self.extras(ui, m, acts);
				});
			});
		});
		let r = resp.response;
		if ui.rect_contains_pointer(r.rect) {
			ui.painter().rect_filled(r.rect, CornerRadius::same(2), Color32::from_white_alpha(4));
			// Hover actions, top-right like most chat clients.
			let at = egui::Rect::from_min_size(egui::pos2(r.rect.right() - 104.0, r.rect.top()), vec2(102.0, 15.0));
			// Detached child: scope_builder would allocate in the parent layout and shift the list on hover.
			let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(at).layout(egui::Layout::right_to_left(egui::Align::Min)));
			if m.author.id == me && ui.small_button("🗑").on_hover_text("Delete (shift-click to skip confirm)").clicked() {
				acts.push(if ui.input(|i| i.modifiers.shift) { Act::Delete(m.id) } else { Act::AskDelete(m.id) });
			}
			if ui.small_button("😀").on_hover_text("Add reaction").clicked() {
				acts.push(Act::PickReaction(m.id));
			}
			if ui.small_button("↩ Reply").clicked() {
				acts.push(Act::Reply(m.id));
			}
			if m.author.id == me && ui.input(|i| i.pointer.button_double_clicked(egui::PointerButton::Primary)) {
				acts.push(Act::Edit(m.id));
			}
		}
		r.context_menu(|ui| {
			if ui.button("Reply").clicked() {
				acts.push(Act::Reply(m.id));
				ui.close();
			}
			if ui.button("Add reaction").clicked() {
				acts.push(Act::PickReaction(m.id));
				ui.close();
			}
			if ui.button("Copy text").clicked() {
				ui.ctx().copy_text(m.content.clone());
				ui.close();
			}
			if m.author.id == me {
				if ui.button("Edit").clicked() {
					acts.push(Act::Edit(m.id));
					ui.close();
				}
				if ui.button(RichText::new("Delete").color(LIVE)).clicked() {
					acts.push(Act::AskDelete(m.id));
					ui.close();
				}
			}
			if ui.button("Copy ID").clicked() {
				ui.ctx().copy_text(m.id.to_string());
				ui.close();
			}
		});
	}

	fn content(&self, ui: &mut Ui, m: &Message, acts: &mut Vec<Act>) {
		if m.parts.is_empty() {
			return;
		}
		let only_emoji = m.parts.iter().all(|p| matches!(p, Part::Emoji { .. }) || matches!(p, Part::Text(t) if t.trim().is_empty()));
		let esize = if only_emoji { 32.0 } else { 16.0 };
		ui.horizontal_wrapped(|ui| {
			ui.spacing_mut().item_spacing.x = 0.0;
			for p in &m.parts {
				match p {
					Part::Text(t) => {
						ui.label(t);
					}
					Part::Emoji { name, .. } if !IMAGES.load(Relaxed) => {
						ui.label(format!(":{name}:"));
					}
					Part::Emoji { id, animated, name } => {
						media(ui, &d::Emoji::url(*id, *animated), vec2(esize, esize), *animated, self.animate, 0.0).on_hover_text(format!(":{name}:"));
					}
					Part::User(id) => {
						let n = m.mentions.iter().find(|u| u.id == *id).map(|u| u.name().to_owned()).or_else(|| self.s.users.get(id).map(|u| u.name().to_owned()));
						let n = n.unwrap_or_else(|| "user".into());
						ui.label(RichText::new(format!("@{n}")).color(ACCENT).background_color(Color32::from_rgba_unmultiplied(110, 140, 255, 30)));
					}
					Part::Channel(id) => {
						let n = self.s.channels.get(id).and_then(|c| c.name.clone()).unwrap_or_else(|| "channel".into());
						if ui.add(egui::Label::new(RichText::new(format!("#{n}")).color(ACCENT)).sense(Sense::click())).clicked() {
							acts.push(Act::Select(*id));
						}
					}
					Part::Role => {
						ui.label(RichText::new("@role").color(ACCENT));
					}
					Part::Link(u) => {
						ui.hyperlink_to(u, u);
					}
					Part::Code(c) => {
						ui.end_row();
						Frame::NONE.fill(Color32::from_rgb(28, 29, 32)).inner_margin(Margin::same(4)).corner_radius(CornerRadius::same(3)).show(ui, |ui| {
							ui.label(RichText::new(c).monospace());
						});
						ui.end_row();
					}
				}
			}
		});
	}

	fn extras(&self, ui: &mut Ui, m: &Message, acts: &mut Vec<Act>) {
		for a in &m.attachments {
			let is_img = a.content_type.as_deref().is_some_and(|t| t.starts_with("image/")) || (a.width.is_some() && !a.content_type.as_deref().is_some_and(|t| t.starts_with("video/")));
			if a.is_voice() {
				let playing = self.s.player.as_ref().filter(|p| p.id == m.id);
				let total = a.duration_secs.unwrap_or(0.0);
				let pos = playing.map_or(0.0, |p| p.position()).min(total.max(0.0));
				ui.horizontal(|ui| {
					let icon = if playing.is_some() { "⏹" } else if self.s.clip_loading == Some(m.id) { "…" } else { "▶" };
					if ui.button(icon).on_hover_text("Voice message").clicked() {
						acts.push(Act::Clip(m.id, a.url.clone()));
					}
					let frac = if total > 0.0 { pos / total } else { 0.0 };
					ui.add(egui::ProgressBar::new(frac).desired_width(160.0).desired_height(5.0));
					let mmss = |s: f32| format!("{}:{:02}", s as u32 / 60, s as u32 % 60);
					ui.label(RichText::new(format!("{} / {}", mmss(pos), mmss(total))).small().color(DIM));
				});
			} else if !is_img {
				let kb = a.size / 1024;
				if ui.link(format!("📎 {} ({kb} KB)", a.filename)).clicked() {
					acts.push(Act::Open(a.url.clone()));
				}
			}
		}
		for e in &m.embeds {
			if matches!(e.kind.as_str(), "gifv" | "image") {
				continue;
			}
			if e.title.is_none() && e.description.is_none() && e.author.is_none() {
				continue;
			}
			let bar = e.color.map_or(DIM, |c| Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8));
			Frame::NONE
				.fill(Color32::from_rgb(32, 33, 36))
				.stroke(egui::Stroke::new(1.0, bar))
				.inner_margin(Margin::same(6))
				.corner_radius(CornerRadius::same(3))
				.show(ui, |ui| {
					ui.set_max_width(440.0);
					if let Some(p) = e.provider.as_ref().filter(|p| !p.name.is_empty()) {
						ui.label(RichText::new(&p.name).small().color(DIM));
					}
					if let Some(a) = e.author.as_ref().filter(|a| !a.name.is_empty()) {
						ui.label(RichText::new(&a.name).small().strong());
					}
					if let Some(t) = &e.title {
						match &e.url {
							Some(u) => {
								ui.hyperlink_to(RichText::new(t).strong(), u);
							}
							None => {
								ui.label(RichText::new(t).strong());
							}
						}
					}
					if let Some(dsc) = &e.description {
						let short: String = dsc.chars().take(600).collect();
						ui.label(short);
					}
					if e.image.is_none()
						&& let Some(t) = &e.thumbnail
					{
						let size = fit(t.width, t.height, vec2(80.0, 80.0));
						media(ui, &sized(t.proxy_url.as_deref().unwrap_or(&t.url), size), size, false, false, 3.0);
					}
				});
		}
		for md in media_of(m) {
			if media(ui, &md.url, md.size, md.animated, self.animate, 4.0).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
				acts.push(Act::View(md));
			}
		}
		if !m.reactions.is_empty() {
			ui.horizontal_wrapped(|ui| {
				for r in &m.reactions {
					let key = match (r.emoji.id, &r.emoji.name) {
						(Some(id), Some(n)) => format!("{n}:{id}"),
						(None, Some(n)) => n.clone(),
						_ => continue,
					};
					let fill = if r.me { Color32::from_rgba_unmultiplied(110, 140, 255, 50) } else { Color32::from_rgb(45, 46, 50) };
					let resp = Frame::NONE
						.fill(fill)
						.corner_radius(CornerRadius::same(8))
						.inner_margin(Margin::symmetric(5, 1))
						.show(ui, |ui| {
							ui.horizontal(|ui| {
								match r.emoji.id {
									Some(id) => {
										media(ui, &d::Emoji::url(id, r.emoji.animated), vec2(16.0, 16.0), r.emoji.animated, self.animate, 0.0);
									}
									None => {
										ui.label(r.emoji.name.as_deref().unwrap_or(""));
									}
								}
								ui.label(RichText::new(r.count.to_string()).small());
							});
						})
						.response
						.interact(Sense::click());
					if resp.clicked() {
						acts.push(Act::React(m.id, key, !r.me));
					}
				}
				if ui.small_button("+").on_hover_text("Add reaction").clicked() {
					acts.push(Act::PickReaction(m.id));
				}
			});
		}
		for st in m.sticker_items.iter().filter(|s| s.format_type == 3) {
			ui.label(RichText::new(format!("[sticker: {}]", st.name)).color(DIM));
		}
		let _ = self.guild;
	}
}

fn system_text(kind: u8) -> &'static str {
	match kind {
		1 => "added someone to the group",
		2 => "removed someone from the group",
		3 => "started a call",
		4 => "changed the channel name",
		5 => "changed the channel icon",
		6 => "pinned a message",
		7 => "joined the server",
		8 => "boosted the server",
		_ => "system message",
	}
}
