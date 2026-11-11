//! Lean Discord transport: one zlib-stream Gateway socket, a small REST client and only the
//! fields the UI draws. Everything else in Discord's payloads is skipped while parsing.
use client_core::fingerprint;
use flate2::{Decompress, FlushDecompress};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Deserializer, de};
use serde_json::{json, value::RawValue};
use std::sync::mpsc::Sender;
use std::time::Duration;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio_tungstenite::tungstenite::{Message as Ws, client::IntoClientRequest};

pub type Id = u64;
pub const API: &str = "https://discord.com/api/v9";

// ---------- snowflake helpers ----------

struct Snow;
impl de::Visitor<'_> for Snow {
	type Value = u64;
	fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
		f.write_str("snowflake")
	}
	fn visit_str<E: de::Error>(self, v: &str) -> Result<u64, E> {
		v.parse().map_err(E::custom)
	}
	fn visit_u64<E: de::Error>(self, v: u64) -> Result<u64, E> {
		Ok(v)
	}
	fn visit_i64<E: de::Error>(self, v: i64) -> Result<u64, E> {
		Ok(v as u64)
	}
}
fn sf<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
	d.deserialize_any(Snow)
}
fn sf_opt<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
	#[derive(Deserialize)]
	struct W(#[serde(deserialize_with = "sf")] u64);
	Ok(Option::<W>::deserialize(d)?.map(|w| w.0))
}
fn sf_vec<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u64>, D::Error> {
	#[derive(Deserialize)]
	struct W(#[serde(deserialize_with = "sf")] u64);
	Ok(Option::<Vec<W>>::deserialize(d)?
		.unwrap_or_default()
		.into_iter()
		.map(|w| w.0)
		.collect())
}
fn null_default<'de, D: Deserializer<'de>, T: Deserialize<'de> + Default>(d: D) -> Result<T, D::Error> {
	Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// Unix milliseconds encoded in a snowflake.
pub fn snowflake_ms(id: Id) -> i64 {
	((id >> 22) + 1_420_070_400_000) as i64
}

// ---------- data ----------

#[derive(Deserialize, Clone, Default)]
pub struct User {
	#[serde(deserialize_with = "sf")]
	pub id: Id,
	#[serde(default)]
	pub username: String,
	#[serde(default)]
	pub global_name: Option<String>,
	#[serde(default)]
	pub avatar: Option<String>,
	#[serde(default)]
	pub bot: bool,
	/// Nitro tier; external and animated emoji need it.
	#[serde(default)]
	pub premium_type: Option<u8>,
}
impl User {
	pub fn name(&self) -> &str {
		self.global_name.as_deref().filter(|n| !n.is_empty()).unwrap_or(&self.username)
	}
	pub fn avatar_url(&self) -> String {
		match &self.avatar {
			Some(h) => format!("https://cdn.discordapp.com/avatars/{}/{h}.png?size=64", self.id),
			None => format!("https://cdn.discordapp.com/embed/avatars/{}.png", (self.id >> 22) % 6),
		}
	}
}

#[derive(Deserialize, Clone)]
pub struct Overwrite {
	#[serde(deserialize_with = "sf")]
	pub id: Id,
	#[serde(rename = "type", default)]
	pub kind: serde_json::Value,
	#[serde(deserialize_with = "sf")]
	pub allow: u64,
	#[serde(deserialize_with = "sf")]
	pub deny: u64,
}
impl Overwrite {
	pub fn is_member(&self) -> bool {
		self.kind == 1 || self.kind == "member"
	}
}

#[derive(Deserialize, Clone)]
pub struct Channel {
	#[serde(deserialize_with = "sf")]
	pub id: Id,
	#[serde(rename = "type")]
	pub kind: u8,
	#[serde(default, deserialize_with = "sf_opt")]
	pub guild_id: Option<Id>,
	#[serde(default)]
	pub name: Option<String>,
	#[serde(default)]
	pub position: i32,
	#[serde(default, deserialize_with = "sf_opt")]
	pub parent_id: Option<Id>,
	#[serde(default)]
	pub topic: Option<String>,
	#[serde(default, deserialize_with = "sf_opt")]
	pub last_message_id: Option<Id>,
	#[serde(default, deserialize_with = "null_default")]
	pub permission_overwrites: Vec<Overwrite>,
	#[serde(default, deserialize_with = "null_default")]
	pub recipients: Vec<User>,
	#[serde(default, deserialize_with = "sf_vec")]
	pub recipient_ids: Vec<Id>,
}
pub const TEXT: u8 = 0;
pub const DM: u8 = 1;
pub const VOICE: u8 = 2;
pub const GROUP: u8 = 3;
pub const CATEGORY: u8 = 4;
pub const STAGE: u8 = 13;
impl Channel {
	pub fn is_voice(&self) -> bool {
		matches!(self.kind, VOICE | STAGE)
	}
	pub fn is_text(&self) -> bool {
		matches!(self.kind, TEXT | 5 | DM | GROUP) || self.is_voice()
	}
}

#[derive(Deserialize, Clone, Default)]
pub struct Role {
	#[serde(deserialize_with = "sf")]
	pub id: Id,
	#[serde(deserialize_with = "sf")]
	pub permissions: u64,
}

#[derive(Deserialize, Clone)]
pub struct Emoji {
	#[serde(default, deserialize_with = "sf_opt")]
	pub id: Option<Id>,
	#[serde(default)]
	pub name: Option<String>,
	#[serde(default)]
	pub animated: bool,
}
impl Emoji {
	pub fn url(id: Id, animated: bool) -> String {
		let ext = if animated { "gif" } else { "png" };
		format!("https://cdn.discordapp.com/emojis/{id}.{ext}?size=48")
	}
}

#[derive(Deserialize, Default)]
pub struct GuildProps {
	#[serde(default)]
	pub name: Option<String>,
	#[serde(default)]
	pub icon: Option<String>,
	#[serde(default, deserialize_with = "sf_opt")]
	pub owner_id: Option<Id>,
}

#[derive(Deserialize, Clone)]
pub struct Member {
	#[serde(default)]
	pub user: Option<User>,
	#[serde(default, deserialize_with = "sf_opt")]
	pub user_id: Option<Id>,
	#[serde(default, deserialize_with = "sf_vec")]
	pub roles: Vec<Id>,
	#[serde(default)]
	pub nick: Option<String>,
}

#[derive(Deserialize)]
pub struct Guild {
	#[serde(deserialize_with = "sf")]
	pub id: Id,
	#[serde(default)]
	pub name: Option<String>,
	#[serde(default)]
	pub icon: Option<String>,
	#[serde(default, deserialize_with = "sf_opt")]
	pub owner_id: Option<Id>,
	#[serde(default)]
	pub properties: Option<GuildProps>,
	#[serde(default, deserialize_with = "null_default")]
	pub channels: Vec<Channel>,
	#[serde(default, deserialize_with = "null_default")]
	pub roles: Vec<Role>,
	#[serde(default, deserialize_with = "null_default")]
	pub emojis: Vec<Emoji>,
	#[serde(default, deserialize_with = "null_default")]
	pub members: Vec<Member>,
	#[serde(default, deserialize_with = "null_default")]
	pub voice_states: Vec<VoiceState>,
	#[serde(default)]
	pub unavailable: bool,
}

#[derive(Deserialize, Clone)]
pub struct VoiceState {
	#[serde(deserialize_with = "sf")]
	pub user_id: Id,
	#[serde(default, deserialize_with = "sf_opt")]
	pub channel_id: Option<Id>,
	#[serde(default, deserialize_with = "sf_opt")]
	pub guild_id: Option<Id>,
	#[serde(default)]
	pub session_id: String,
	#[serde(default)]
	pub self_mute: bool,
	#[serde(default)]
	pub self_deaf: bool,
	#[serde(default)]
	pub mute: bool,
	#[serde(default)]
	pub deaf: bool,
	#[serde(default)]
	pub self_stream: bool,
	#[serde(default)]
	pub member: Option<Member>,
}

#[derive(Deserialize)]
pub struct ReadEntry {
	#[serde(deserialize_with = "sf")]
	pub id: Id,
	#[serde(default, deserialize_with = "sf_opt")]
	pub last_message_id: Option<Id>,
	#[serde(default)]
	pub mention_count: u32,
}
#[derive(Deserialize)]
#[serde(untagged)]
pub enum ReadState {
	List(Vec<ReadEntry>),
	Wrapped { entries: Vec<ReadEntry> },
}

#[derive(Deserialize)]
pub struct Ready {
	pub user: User,
	pub session_id: String,
	pub resume_gateway_url: String,
	#[serde(default, deserialize_with = "null_default")]
	pub guilds: Vec<Guild>,
	#[serde(default, deserialize_with = "null_default")]
	pub private_channels: Vec<Channel>,
	#[serde(default, deserialize_with = "null_default")]
	pub users: Vec<User>,
	#[serde(default)]
	pub merged_members: Option<Vec<Vec<Member>>>,
	#[serde(default)]
	pub read_state: Option<ReadState>,
}

#[derive(Deserialize, Clone, Default)]
pub struct Attachment {
	#[serde(default)]
	pub filename: String,
	#[serde(default)]
	pub url: String,
	#[serde(default)]
	pub proxy_url: String,
	#[serde(default)]
	pub width: Option<u32>,
	#[serde(default)]
	pub height: Option<u32>,
	#[serde(default)]
	pub content_type: Option<String>,
	#[serde(default)]
	pub size: u64,
	#[serde(default)]
	pub flags: u64,
	#[serde(default)]
	pub duration_secs: Option<f32>,
}
impl Attachment {
	/// Discord's IS_VOICE_MESSAGE attachment flag.
	pub fn is_voice(&self) -> bool {
		self.flags & (1 << 13) != 0
	}
}
#[derive(Deserialize, Clone, Default)]
pub struct EmbedMedia {
	#[serde(default)]
	pub url: String,
	#[serde(default)]
	pub proxy_url: Option<String>,
	#[serde(default)]
	pub width: Option<u32>,
	#[serde(default)]
	pub height: Option<u32>,
}
#[derive(Deserialize, Clone, Default)]
pub struct EmbedName {
	#[serde(default)]
	pub name: String,
}
#[derive(Deserialize, Clone, Default)]
pub struct Embed {
	#[serde(rename = "type", default)]
	pub kind: String,
	#[serde(default)]
	pub title: Option<String>,
	#[serde(default)]
	pub description: Option<String>,
	#[serde(default)]
	pub url: Option<String>,
	#[serde(default)]
	pub color: Option<u32>,
	#[serde(default)]
	pub author: Option<EmbedName>,
	#[serde(default)]
	pub provider: Option<EmbedName>,
	#[serde(default)]
	pub image: Option<EmbedMedia>,
	#[serde(default)]
	pub thumbnail: Option<EmbedMedia>,
	#[serde(default)]
	pub video: Option<EmbedMedia>,
}
#[derive(Deserialize, Clone)]
pub struct Reaction {
	#[serde(default)]
	pub count: u32,
	#[serde(default)]
	pub me: bool,
	pub emoji: Emoji,
}
#[derive(Deserialize, Clone)]
pub struct Sticker {
	#[serde(deserialize_with = "sf")]
	pub id: Id,
	#[serde(default)]
	pub name: String,
	#[serde(default)]
	pub format_type: u8,
}

#[derive(Deserialize, Clone)]
pub struct Message {
	#[serde(deserialize_with = "sf")]
	pub id: Id,
	#[serde(deserialize_with = "sf")]
	pub channel_id: Id,
	#[serde(default)]
	pub author: User,
	#[serde(default)]
	pub member: Option<MemberNick>,
	#[serde(default)]
	pub content: String,
	#[serde(default)]
	pub edited_timestamp: Option<String>,
	#[serde(rename = "type", default)]
	pub kind: u8,
	#[serde(default, deserialize_with = "null_default")]
	pub attachments: Vec<Attachment>,
	#[serde(default, deserialize_with = "null_default")]
	pub embeds: Vec<Embed>,
	#[serde(default, deserialize_with = "null_default")]
	pub reactions: Vec<Reaction>,
	#[serde(default, deserialize_with = "null_default")]
	pub sticker_items: Vec<Sticker>,
	#[serde(default, deserialize_with = "null_default")]
	pub mentions: Vec<User>,
	#[serde(default)]
	pub mention_everyone: bool,
	#[serde(default)]
	pub referenced_message: Option<Box<Message>>,
	/// Drawn once from `content`; never serialized.
	#[serde(skip)]
	pub parts: Vec<crate::markup::Part>,
}
#[derive(Deserialize, Clone, Default)]
pub struct MemberNick {
	#[serde(default)]
	pub nick: Option<String>,
}
impl Message {
	pub fn display_name(&self) -> &str {
		self.member
			.as_ref()
			.and_then(|m| m.nick.as_deref())
			.unwrap_or_else(|| self.author.name())
	}
}

#[derive(Deserialize)]
pub struct MessageUpdate {
	#[serde(deserialize_with = "sf")]
	pub id: Id,
	#[serde(default)]
	pub content: Option<String>,
	#[serde(default)]
	pub edited_timestamp: Option<String>,
	#[serde(default)]
	pub embeds: Option<Vec<Embed>>,
	#[serde(default)]
	pub attachments: Option<Vec<Attachment>>,
}

#[derive(Deserialize, Clone)]
pub struct Gif {
	pub url: String,
	#[serde(default)]
	pub preview: String,
	#[serde(default)]
	pub width: u32,
	#[serde(default)]
	pub height: u32,
}

// ---------- events to the UI ----------

pub enum Ev {
	Ready(Box<Ready>),
	Resumed,
	GuildCreate(Box<Guild>),
	GuildDelete(Id),
	ChannelUpsert(Box<Channel>),
	ChannelDelete(Id),
	MessageCreate(Box<Message>),
	MessageUpdate(Box<MessageUpdate>),
	MessageDelete(Id),
	Reaction { message: Id, emoji: Emoji, user: Id, add: bool },
	Typing { channel: Id, user: Id, name: Option<String> },
	Ack { channel: Id, message: Id },
	VoiceState(Box<VoiceState>),
	VoiceServer { token: String, endpoint: Option<String> },
	CallCreate { channel: Id, ringing: Vec<Id>, voice_states: Vec<VoiceState> },
	CallDelete { channel: Id },
	StreamCreate { key: String, rtc_server: Id, rtc_channel: Id },
	StreamServer { key: String, token: String, endpoint: Option<String> },
	StreamDelete { key: String },
	// REST results
	Messages { channel: Id, list: Vec<Message>, older: bool },
	Gifs(Vec<Gif>),
	/// A downloaded voice message, ready to play.
	Clip { id: Id, data: Vec<u8> },
	Status(String),
	Error(String),
	AuthFailed,
}

/// Handle to the UI's event queue. Every push wakes egui exactly once.
#[derive(Clone)]
pub struct Emit {
	pub tx: Sender<Ev>,
	pub ctx: egui::Context,
}
impl Emit {
	pub fn send(&self, ev: Ev) {
		let _ = self.tx.send(ev);
		self.ctx.request_repaint();
	}
}

// ---------- gateway ----------

#[derive(Deserialize)]
struct Packet<'a> {
	op: u8,
	#[serde(default)]
	s: Option<u64>,
	#[serde(default)]
	t: Option<String>,
	#[serde(borrow, default)]
	d: Option<&'a RawValue>,
}

enum End {
	Reconnect,
	Fatal,
}

pub fn spawn_gateway(rt: &tokio::runtime::Runtime, token: String, emit: Emit) -> (UnboundedSender<String>, tokio::task::JoinHandle<()>) {
	let (tx, rx) = unbounded_channel();
	(tx, rt.spawn(gateway(token, rx, emit)))
}

async fn gateway(token: String, mut cmds: UnboundedReceiver<String>, emit: Emit) {
	let mut session: Option<(String, String)> = None;
	let mut seq = None;
	let mut delay = 1;
	loop {
		let url = session.as_ref().map_or("wss://gateway.discord.gg", |s| s.1.as_str()).to_owned();
		match connection(&url, &token, &mut session, &mut seq, &mut cmds, &emit).await {
			Ok(End::Fatal) => return emit.send(Ev::AuthFailed),
			Ok(End::Reconnect) => delay = 1,
			Err(e) => {
				#[cfg(debug_assertions)]
				eprintln!("gw error: {e}");
				emit.send(Ev::Status(format!("Disconnected ({e}), retrying in {delay}s")));
				delay = (delay * 2).min(30);
			}
		}
		tokio::time::sleep(Duration::from_secs(delay)).await;
	}
}

async fn connection(
	url: &str,
	token: &str,
	session: &mut Option<(String, String)>,
	seq: &mut Option<u64>,
	cmds: &mut UnboundedReceiver<String>,
	emit: &Emit,
) -> Result<End, String> {
	let mut req = format!("{}/?v=10&encoding=json&compress=zlib-stream", url.trim_end_matches('/'))
		.into_client_request()
		.map_err(|e| e.to_string())?;
	let h = req.headers_mut();
	h.insert("User-Agent", fingerprint::user_agent().parse().unwrap());
	h.insert("Origin", "https://discord.com".parse().unwrap());
	let (mut ws, _) = tokio_tungstenite::connect_async(req).await.map_err(|e| e.to_string())?;

	let mut z = Decompress::new(true);
	let (mut inbuf, mut out) = (Vec::new(), Vec::new());
	let mut beat = tokio::time::interval(Duration::from_secs(3600));
	let mut acked = true;
	loop {
		tokio::select! {
			_ = beat.tick() => {
				if !acked { return Ok(End::Reconnect); } // zombie connection
				acked = false;
				ws.send(Ws::text(json!({"op":1,"d":seq}).to_string())).await.map_err(|e| e.to_string())?;
			}
			Some(cmd) = cmds.recv() => {
				ws.send(Ws::text(cmd)).await.map_err(|e| e.to_string())?;
			}
			msg = ws.next() => {
				let msg = msg.ok_or("socket closed")?.map_err(|e| e.to_string())?;
				let text: &[u8] = match &msg {
					Ws::Binary(b) => {
						inbuf.extend_from_slice(b);
						if !inbuf.ends_with(&[0, 0, 0xff, 0xff]) { continue; }
						inflate(&mut z, &inbuf, &mut out)?;
						inbuf.clear();
						&out
					}
					Ws::Text(t) => t.as_bytes(),
					Ws::Close(frame) => {
						let code = frame.as_ref().map_or(1000, |f| u16::from(f.code));
						return match code {
							4004 | 4010..=4014 => Ok(End::Fatal),
							4007 | 4009 => { *session = None; *seq = None; Ok(End::Reconnect) }
							_ => Err(format!("closed {code}")),
						};
					}
					_ => continue,
				};
				let p: Packet = serde_json::from_slice(text).map_err(|e| e.to_string())?;
				match p.op {
					0 => {
						if p.s.is_some() { *seq = p.s; }
						if let (Some(t), Some(d)) = (p.t.as_deref(), p.d) {
							dispatch(t, d.get(), session, emit);
						}
					}
					1 => ws.send(Ws::text(json!({"op":1,"d":seq}).to_string())).await.map_err(|e| e.to_string())?,
					7 => return Ok(End::Reconnect),
					9 => {
						if p.d.is_none_or(|d| d.get() != "true") { *session = None; *seq = None; }
						tokio::time::sleep(Duration::from_secs(2)).await;
						return Ok(End::Reconnect);
					}
					10 => {
						#[derive(Deserialize)]
						struct Hello { heartbeat_interval: u64 }
						let hello: Hello = serde_json::from_str(p.d.ok_or("hello")?.get()).map_err(|e| e.to_string())?;
						beat = tokio::time::interval(Duration::from_millis(hello.heartbeat_interval));
						beat.tick().await;
						let hi = match session {
							Some((id, _)) => json!({"op":6,"d":{"token":token,"session_id":id,"seq":seq}}),
							None => {
								let props: serde_json::Value = serde_json::from_str(&fingerprint::properties()).unwrap_or_default();
								json!({"op":2,"d":{"token":token,"capabilities":0,"compress":false,"properties":props,
									"presence":{"status":"online","since":0,"activities":[],"afk":false}}})
							}
						};
						ws.send(Ws::text(hi.to_string())).await.map_err(|e| e.to_string())?;
					}
					11 => acked = true,
					_ => {}
				}
				// A large READY leaves big buffers behind; give the memory back.
				if out.capacity() > 1 << 20 { out = Vec::new(); }
				if inbuf.capacity() > 1 << 20 { inbuf = Vec::new(); }
			}
		}
	}
}

fn inflate(z: &mut Decompress, input: &[u8], out: &mut Vec<u8>) -> Result<(), String> {
	out.clear();
	let mut pos = 0;
	loop {
		if out.capacity() - out.len() < 16 * 1024 {
			out.reserve(out.capacity().max(64 * 1024));
		}
		let before = z.total_in();
		z.decompress_vec(&input[pos..], out, FlushDecompress::Sync).map_err(|e| e.to_string())?;
		pos += (z.total_in() - before) as usize;
		if pos >= input.len() && out.len() < out.capacity() {
			return Ok(());
		}
	}
}

fn dispatch(t: &str, d: &str, session: &mut Option<(String, String)>, emit: &Emit) {
	fn p<'a, T: Deserialize<'a>>(d: &'a str) -> Option<T> {
		serde_json::from_str(d).ok()
	}
	#[derive(Deserialize)]
	struct Del {
		#[serde(deserialize_with = "sf")]
		id: Id,
	}
	#[derive(Deserialize)]
	struct React {
		#[serde(deserialize_with = "sf")]
		user_id: Id,
		#[serde(deserialize_with = "sf")]
		message_id: Id,
		emoji: Emoji,
	}
	#[derive(Deserialize)]
	struct Typing {
		#[serde(deserialize_with = "sf")]
		user_id: Id,
		#[serde(deserialize_with = "sf")]
		channel_id: Id,
		#[serde(default)]
		member: Option<Member>,
	}
	#[derive(Deserialize)]
	struct Ack {
		#[serde(deserialize_with = "sf")]
		channel_id: Id,
		#[serde(deserialize_with = "sf")]
		message_id: Id,
	}
	#[derive(Deserialize)]
	struct Server {
		token: String,
		#[serde(default)]
		endpoint: Option<String>,
	}
	#[derive(Deserialize)]
	struct Call {
		#[serde(deserialize_with = "sf")]
		channel_id: Id,
		#[serde(default, deserialize_with = "sf_vec")]
		ringing: Vec<Id>,
		#[serde(default, deserialize_with = "null_default")]
		voice_states: Vec<VoiceState>,
	}
	#[derive(Deserialize)]
	struct Stream {
		stream_key: String,
		#[serde(default, deserialize_with = "sf_opt")]
		rtc_server_id: Option<Id>,
		#[serde(default, deserialize_with = "sf_opt")]
		rtc_channel_id: Option<Id>,
		#[serde(default)]
		token: Option<String>,
		#[serde(default)]
		endpoint: Option<String>,
	}
	let ev = match t {
		"READY" => match serde_json::from_str::<Ready>(d) {
			Ok(r) => {
				*session = Some((r.session_id.clone(), r.resume_gateway_url.clone()));
				Ev::Ready(Box::new(r))
			}
			Err(e) => {
				#[cfg(debug_assertions)]
				eprintln!("READY parse: {e}");
				Ev::Error(format!("Could not read READY: {e}"))
			}
		},
		"RESUMED" => Ev::Resumed,
		"GUILD_CREATE" => match p::<Guild>(d) {
			Some(g) => Ev::GuildCreate(Box::new(g)),
			None => return,
		},
		"GUILD_DELETE" => match p::<Del>(d) {
			Some(g) => Ev::GuildDelete(g.id),
			None => return,
		},
		"CHANNEL_CREATE" | "CHANNEL_UPDATE" => match p::<Channel>(d) {
			Some(c) => Ev::ChannelUpsert(Box::new(c)),
			None => return,
		},
		"CHANNEL_DELETE" => match p::<Del>(d) {
			Some(c) => Ev::ChannelDelete(c.id),
			None => return,
		},
		"MESSAGE_CREATE" => match p::<Message>(d) {
			Some(m) => Ev::MessageCreate(Box::new(m)),
			None => return,
		},
		"MESSAGE_UPDATE" => match p::<MessageUpdate>(d) {
			Some(m) => Ev::MessageUpdate(Box::new(m)),
			None => return,
		},
		"MESSAGE_DELETE" => match p::<Del>(d) {
			Some(m) => Ev::MessageDelete(m.id),
			None => return,
		},
		"MESSAGE_REACTION_ADD" | "MESSAGE_REACTION_REMOVE" => match p::<React>(d) {
			Some(r) => Ev::Reaction {
				message: r.message_id,
				emoji: r.emoji,
				user: r.user_id,
				add: t.ends_with("ADD"),
			},
			None => return,
		},
		"TYPING_START" => match p::<Typing>(d) {
			Some(x) => Ev::Typing {
				channel: x.channel_id,
				user: x.user_id,
				name: x.member.and_then(|m| m.nick.or_else(|| m.user.map(|u| u.name().to_owned()))),
			},
			None => return,
		},
		"MESSAGE_ACK" => match p::<Ack>(d) {
			Some(a) => Ev::Ack { channel: a.channel_id, message: a.message_id },
			None => return,
		},
		"VOICE_STATE_UPDATE" => match p::<VoiceState>(d) {
			Some(v) => Ev::VoiceState(Box::new(v)),
			None => return,
		},
		"VOICE_SERVER_UPDATE" => match p::<Server>(d) {
			Some(s) => Ev::VoiceServer { token: s.token, endpoint: s.endpoint },
			None => return,
		},
		"CALL_CREATE" | "CALL_UPDATE" => match p::<Call>(d) {
			Some(c) => Ev::CallCreate { channel: c.channel_id, ringing: c.ringing, voice_states: c.voice_states },
			None => return,
		},
		"CALL_DELETE" => match p::<Call>(d) {
			Some(c) => Ev::CallDelete { channel: c.channel_id },
			None => return,
		},
		"STREAM_CREATE" | "STREAM_SERVER_UPDATE" | "STREAM_DELETE" => {
			let Some(s) = p::<Stream>(d) else { return };
			match t {
				"STREAM_CREATE" => match (s.rtc_server_id, s.rtc_channel_id) {
					(Some(rtc_server), Some(rtc_channel)) => Ev::StreamCreate { key: s.stream_key, rtc_server, rtc_channel },
					_ => return,
				},
				"STREAM_SERVER_UPDATE" => Ev::StreamServer {
					key: s.stream_key,
					token: s.token.unwrap_or_default(),
					endpoint: s.endpoint,
				},
				_ => Ev::StreamDelete { key: s.stream_key },
			}
		}
		_ => return,
	};
	emit.send(ev);
}

// ---------- REST ----------

#[derive(Clone)]
pub struct Rest {
	http: reqwest::Client,
	pub emit: Emit,
}

impl Rest {
	pub fn new(token: &str, emit: Emit) -> Self {
		use reqwest::header::{HeaderMap, HeaderValue};
		let mut h = HeaderMap::new();
		let mut auth = HeaderValue::from_str(token).expect("token is ASCII");
		auth.set_sensitive(true);
		h.insert("Authorization", auth);
		h.insert("X-Super-Properties", HeaderValue::from_str(&fingerprint::super_properties()).unwrap());
		h.insert("X-Discord-Locale", HeaderValue::from_static(fingerprint::LOCALE));
		h.insert("Origin", HeaderValue::from_static("https://discord.com"));
		if let Some(hints) = fingerprint::client_hints() {
			for (k, v) in hints {
				h.insert(k, HeaderValue::from_str(&v).unwrap());
			}
		}
		let http = reqwest::Client::builder()
			.user_agent(fingerprint::user_agent())
			.default_headers(h)
			.redirect(reqwest::redirect::Policy::none())
			.timeout(Duration::from_secs(30))
			.build()
			.expect("http client");
		Self { http, emit }
	}

	/// Sends a request, retrying once after a 429. Errors reach the status bar.
	async fn call(&self, method: reqwest::Method, path: &str, body: Option<serde_json::Value>) -> Option<reqwest::Response> {
		for _ in 0..2 {
			let mut req = self.http.request(method.clone(), format!("{API}{path}"));
			if let Some(b) = &body {
				req = req.json(b);
			}
			match req.send().await {
				Ok(r) if r.status() == 429 => {
					let wait = r.json::<serde_json::Value>().await.ok().and_then(|v| v["retry_after"].as_f64()).unwrap_or(1.0);
					tokio::time::sleep(Duration::from_secs_f64(wait.min(10.0))).await;
				}
				Ok(r) if r.status().is_success() => return Some(r),
				Ok(r) => {
					let status = r.status();
					let msg = r.json::<serde_json::Value>().await.ok().and_then(|v| v["message"].as_str().map(str::to_owned));
					self.emit.send(Ev::Error(format!("{status}: {}", msg.unwrap_or_default())));
					return None;
				}
				Err(e) => {
					self.emit.send(Ev::Error(e.to_string()));
					return None;
				}
			}
		}
		None
	}

	pub async fn messages(&self, channel: Id, before: Option<Id>) {
		let path = match before {
			Some(b) => format!("/channels/{channel}/messages?limit=50&before={b}"),
			None => format!("/channels/{channel}/messages?limit=50"),
		};
		if let Some(r) = self.call(reqwest::Method::GET, &path, None).await
			&& let Ok(raw) = r.json::<Vec<Box<RawValue>>>().await
		{
			// One odd message must not blank the whole page.
			let mut list: Vec<Message> = raw.iter().filter_map(|m| serde_json::from_str(m.get()).ok()).collect();
			if list.len() < raw.len() {
				self.emit.send(Ev::Status(format!("{} message(s) could not be shown", raw.len() - list.len())));
			}
			list.reverse();
			self.emit.send(Ev::Messages { channel, list, older: before.is_some() });
		}
	}

	pub async fn send(&self, channel: Id, content: String, reply: Option<Id>, files: Vec<std::path::PathBuf>) {
		let nonce = fingerprint::nonce(
			std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis(),
			0,
		);
		let mut payload = json!({"content": content, "nonce": nonce, "tts": false, "flags": 0});
		if let Some(r) = reply {
			payload["message_reference"] = json!({"channel_id": channel.to_string(), "message_id": r.to_string()});
		}
		if files.is_empty() {
			self.call(reqwest::Method::POST, &format!("/channels/{channel}/messages"), Some(payload)).await;
			return;
		}
		let mut form = reqwest::multipart::Form::new();
		let mut list = vec![];
		for (i, path) in files.iter().enumerate() {
			let Ok(bytes) = tokio::fs::read(path).await else {
				return self.emit.send(Ev::Error(format!("Cannot read {}", path.display())));
			};
			let name = path.file_name().map_or("file".into(), |n| n.to_string_lossy().into_owned());
			list.push(json!({"id": i, "filename": name}));
			form = form.part(format!("files[{i}]"), reqwest::multipart::Part::bytes(bytes).file_name(name));
		}
		payload["attachments"] = json!(list);
		form = form.text("payload_json", payload.to_string());
		self.emit.send(Ev::Status("Uploading…".into()));
		match self.http.post(format!("{API}/channels/{channel}/messages")).multipart(form).send().await {
			Ok(r) if r.status().is_success() => self.emit.send(Ev::Status(String::new())),
			Ok(r) => self.emit.send(Ev::Error(format!("Upload failed: {}", r.status()))),
			Err(e) => self.emit.send(Ev::Error(format!("Upload failed: {e}"))),
		}
	}

	pub async fn edit(&self, channel: Id, id: Id, content: String) {
		self.call(reqwest::Method::PATCH, &format!("/channels/{channel}/messages/{id}"), Some(json!({"content": content}))).await;
	}
	pub async fn delete(&self, channel: Id, id: Id) {
		self.call(reqwest::Method::DELETE, &format!("/channels/{channel}/messages/{id}"), None).await;
	}
	/// `emoji` is a unicode emoji or `name:id`.
	pub async fn react(&self, channel: Id, id: Id, emoji: String, add: bool) {
		let method = if add { reqwest::Method::PUT } else { reqwest::Method::DELETE };
		let e = url_escape(&emoji);
		self.call(method, &format!("/channels/{channel}/messages/{id}/reactions/{e}/@me"), None).await;
	}
	pub async fn ack(&self, channel: Id, id: Id) {
		self.call(reqwest::Method::POST, &format!("/channels/{channel}/messages/{id}/ack"), Some(json!({"token": null}))).await;
	}
	pub async fn typing(&self, channel: Id) {
		self.call(reqwest::Method::POST, &format!("/channels/{channel}/typing"), None).await;
	}
	pub async fn ring(&self, channel: Id) {
		self.call(reqwest::Method::POST, &format!("/channels/{channel}/call/ring"), Some(json!({"recipients": null}))).await;
	}
	pub async fn clip(&self, id: Id, url: String) {
		const MAX: usize = 25 << 20;
		let data = match self.http.get(url).send().await {
			Ok(r) if r.status().is_success() && r.content_length().is_none_or(|n| n as usize <= MAX) => r.bytes().await.ok(),
			_ => None,
		};
		match data.filter(|d| d.len() <= MAX) {
			Some(d) => self.emit.send(Ev::Clip { id, data: d.to_vec() }),
			None => self.emit.send(Ev::Status("Couldn't download the voice message".into())),
		}
	}
	pub async fn gifs(&self, query: String) {
		let q = url_escape(&query);
		let path = if query.is_empty() {
			"/gifs/trending-gifs?media_format=gif&provider=tenor&locale=en-US".to_owned()
		} else {
			format!("/gifs/search?q={q}&media_format=gif&provider=tenor&locale=en-US")
		};
		if let Some(r) = self.call(reqwest::Method::GET, &path, None).await
			&& let Ok(list) = r.json::<Vec<Gif>>().await
		{
			self.emit.send(Ev::Gifs(list));
		}
	}

	/// The account's starred GIFs, from the protobuf "frecency" settings blob.
	pub async fn favorite_gifs(&self) {
		#[derive(Deserialize)]
		struct Blob {
			settings: String,
		}
		use base64::Engine;
		let Some(r) = self.call(reqwest::Method::GET, "/users/@me/settings-proto/2", None).await else { return };
		let Ok(blob) = r.json::<Blob>().await else { return };
		match base64::engine::general_purpose::STANDARD.decode(blob.settings.trim()) {
			Ok(bytes) => self.emit.send(Ev::Gifs(favorite_gifs(&bytes))),
			Err(_) => self.emit.send(Ev::Status("Couldn't read favorite GIFs".into())),
		}
	}
}

/// Protobuf field values; only what favorites need.
enum Pb<'a> {
	Int(u64),
	Bytes(&'a [u8]),
}

fn pb_fields(mut b: &[u8]) -> Vec<(u64, Pb<'_>)> {
	fn varint(b: &mut &[u8]) -> Option<u64> {
		let mut v = 0u64;
		for shift in (0..64).step_by(7) {
			let (&byte, rest) = b.split_first()?;
			*b = rest;
			v |= u64::from(byte & 0x7f) << shift;
			if byte < 0x80 {
				return Some(v);
			}
		}
		None
	}
	let mut out = vec![];
	while let Some(key) = varint(&mut b) {
		let val = match key & 7 {
			0 => match varint(&mut b) {
				Some(v) => Pb::Int(v),
				None => break,
			},
			2 => match varint(&mut b).and_then(|n| usize::try_from(n).ok()).filter(|&n| n <= b.len()) {
				Some(n) => {
					let (x, rest) = b.split_at(n);
					b = rest;
					Pb::Bytes(x)
				}
				None => break,
			},
			1 if b.len() >= 8 => {
				b = &b[8..];
				continue;
			}
			5 if b.len() >= 4 => {
				b = &b[4..];
				continue;
			}
			_ => break,
		};
		out.push((key >> 3, val));
	}
	out
}

/// FrecencyUserSettings.favorite_gifs (2) → map entries (1) of {url (1), FavoriteGIF (2)};
/// FavoriteGIF = {format 1, src 2, width 3, height 4, order 5}. Newest first.
pub fn favorite_gifs(settings: &[u8]) -> Vec<Gif> {
	let mut out: Vec<(u64, Gif)> = vec![];
	for (_, favs) in pb_fields(settings).into_iter().filter(|f| f.0 == 2) {
		let Pb::Bytes(favs) = favs else { continue };
		for (_, entry) in pb_fields(favs).into_iter().filter(|f| f.0 == 1) {
			let Pb::Bytes(entry) = entry else { continue };
			let (mut url, mut gif) = (String::new(), Gif { url: String::new(), preview: String::new(), width: 0, height: 0 });
			let mut order = 0;
			for (n, v) in pb_fields(entry) {
				match (n, v) {
					(1, Pb::Bytes(s)) => url = String::from_utf8_lossy(s).into_owned(),
					(2, Pb::Bytes(value)) => {
						for (n, v) in pb_fields(value) {
							match (n, v) {
								(2, Pb::Bytes(s)) => gif.preview = String::from_utf8_lossy(s).into_owned(),
								(3, Pb::Int(w)) => gif.width = w as u32,
								(4, Pb::Int(h)) => gif.height = h as u32,
								(5, Pb::Int(o)) => order = o,
								_ => {}
							}
						}
					}
					_ => {}
				}
			}
			if url.is_empty() {
				continue;
			}
			// Favorites point at mp4s; show a small still/gif instead of decoding video.
			gif.preview = small_gif(&gif.preview).unwrap_or(gif.preview);
			if gif.preview.ends_with(".mp4") && gif.preview.contains(".discordapp.") {
				gif.preview.push_str("?format=webp");
			}
			gif.url = url;
			out.push((order, gif));
		}
	}
	out.sort_by_key(|g| std::cmp::Reverse(g.0));
	out.into_iter().map(|g| g.1).collect()
}

/// Tenor/Giphy mp4 → their small gif rendition.
pub fn small_gif(v: &str) -> Option<String> {
	if let Some(rest) = v.strip_prefix("https://media.tenor.com/") {
		let (id, name) = rest.split_once('/')?;
		// Tenor names formats by the id suffix: AAA1 is the small "tinygif".
		return (id.len() > 4).then(|| format!("https://media.tenor.com/{}AAA1/{}", &id[..id.len() - 4], name.replace(".mp4", ".gif")));
	}
	v.contains("giphy.com/media/").then(|| v.replace(".mp4", ".gif"))
}

pub fn url_escape(s: &str) -> String {
	let mut out = String::with_capacity(s.len() * 3);
	for b in s.bytes() {
		if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
			out.push(b as char);
		} else {
			out.push_str(&format!("%{b:02X}"));
		}
	}
	out
}

// ---------- gateway commands ----------

pub fn voice_state(guild: Option<Id>, channel: Option<Id>, mute: bool, deaf: bool) -> String {
	json!({"op":4,"d":{"guild_id":guild.map(|g| g.to_string()),"channel_id":channel.map(|c| c.to_string()),
		"self_mute":mute,"self_deaf":deaf,"self_video":false}})
	.to_string()
}
pub fn stream_create(guild: Option<Id>, channel: Id) -> String {
	let kind = if guild.is_some() { "guild" } else { "call" };
	json!({"op":18,"d":{"type":kind,"guild_id":guild.map(|g| g.to_string()),"channel_id":channel.to_string(),"preferred_region":null}})
		.to_string()
}
pub fn stream_key(guild: Option<Id>, channel: Id, user: Id) -> String {
	match guild {
		Some(g) => format!("guild:{g}:{channel}:{user}"),
		None => format!("call:{channel}:{user}"),
	}
}
pub fn stream_paused(key: &str, paused: bool) -> String {
	json!({"op":22,"d":{"stream_key":key,"paused":paused}}).to_string()
}
pub fn stream_watch(key: &str) -> String {
	json!({"op":20,"d":{"stream_key":key}}).to_string()
}
pub fn stream_delete(key: &str) -> String {
	json!({"op":19,"d":{"stream_key":key}}).to_string()
}

#[cfg(test)]
mod tests {
	use super::*;
	#[test]
	fn parses_lean_payloads() {
		let m: Message = serde_json::from_str(
			r#"{"id":"175928847299117063","channel_id":"1","author":{"id":"2","username":"a","avatar":null},
			"content":"hi","reactions":[{"count":2,"me":true,"emoji":{"id":null,"name":"👍"}}],"attachments":null,"extra":{"x":1}}"#,
		)
		.unwrap();
		assert_eq!(m.id, 175928847299117063);
		assert_eq!(m.reactions[0].count, 2);
		assert_eq!(snowflake_ms(175928847299117063), 1462015105796);
		let o: Overwrite = serde_json::from_str(r#"{"id":"5","type":1,"allow":"1024","deny":"0"}"#).unwrap();
		assert!(o.is_member() && o.allow == 1024);
		let r: ReadState = serde_json::from_str(r#"{"entries":[{"id":"3","last_message_id":0,"mention_count":1}],"partial":false}"#).unwrap();
		assert!(matches!(r, ReadState::Wrapped { .. }));
		assert_eq!(url_escape("name:123"), "name%3A123");
	}
	#[test]
	fn decodes_favorite_gifs() {
		// FavoriteGIFs{ gifs: { "https://tenor.com/view/a": {format 2, src mp4, 220x120, order 7} } } plus an unknown field.
		let src = b"https://media.tenor.com/abcdAAPo/a.mp4";
		let mut fav = vec![0x08, 0x02, 0x12, src.len() as u8];
		fav.extend_from_slice(src);
		fav.extend_from_slice(&[0x18, 0xdc, 0x01, 0x20, 0x78, 0x28, 0x07]);
		let key = b"https://tenor.com/view/a";
		let mut entry = vec![0x0a, key.len() as u8];
		entry.extend_from_slice(key);
		entry.extend_from_slice(&[0x12, fav.len() as u8]);
		entry.extend_from_slice(&fav);
		let mut favs = vec![0x0a, entry.len() as u8];
		favs.extend_from_slice(&entry);
		let mut settings = vec![0x08, 0x05, 0x12, favs.len() as u8];
		settings.extend_from_slice(&favs);
		let g = favorite_gifs(&settings);
		assert_eq!(g.len(), 1);
		assert_eq!(g[0].url, "https://tenor.com/view/a");
		assert_eq!(g[0].preview, "https://media.tenor.com/abcdAAA1/a.gif");
		assert_eq!((g[0].width, g[0].height), (220, 120));
	}

	#[test]
	fn inflates_zlib_stream() {
		use flate2::{Compress, Compression, FlushCompress};
		let mut c = Compress::new(Compression::default(), true);
		let mut z = Decompress::new(true);
		let mut out = vec![];
		for text in ["{\"op\":10}", "{\"op\":11}"] {
			let mut buf = Vec::with_capacity(256);
			c.compress_vec(text.as_bytes(), &mut buf, FlushCompress::Sync).unwrap();
			assert!(buf.ends_with(&[0, 0, 0xff, 0xff]));
			inflate(&mut z, &buf, &mut out).unwrap();
			assert_eq!(out, text.as_bytes());
		}
	}
}
