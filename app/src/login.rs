//! "Sign in with Discord": Discord's own login page in a throwaway OS webview.
//! It runs in a child process (`rustcord --login`) so the whole browser engine exits,
//! and its memory is returned, the moment a token is handed back over stdout.
use std::io::Write;
use std::sync::mpsc;
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::window::{Window, WindowId};
use wry::{WebView, WebViewBuilder};

/// Login handoff script from the platform crate: it observes the page's own Authorization header.
const HANDOFF: &str = include_str!("../../crates/platform/src/login-handoff.js");

/// Parent side: run the child and wait for the token.
pub fn sign_in() -> Result<String, String> {
	let exe = std::env::current_exe().map_err(|e| e.to_string())?;
	let out = std::process::Command::new(exe)
		.arg("--login")
		.stdout(std::process::Stdio::piped())
		.output()
		.map_err(|e| e.to_string())?;
	let token = String::from_utf8(out.stdout).map_err(|_| "bad token")?.trim().to_owned();
	if token.is_empty() { Err("Sign-in cancelled".into()) } else { Ok(token) }
}

struct Login {
	proxy: EventLoopProxy<()>,
	window: Option<Window>,
	view: Option<WebView>,
	tokens: (mpsc::SyncSender<String>, mpsc::Receiver<String>),
	capability: String,
}

impl ApplicationHandler for Login {
	fn resumed(&mut self, el: &ActiveEventLoop) {
		if self.window.is_some() {
			return;
		}
		let attrs = Window::default_attributes()
			.with_title("Sign in to Discord — Rustcord")
			.with_inner_size(winit::dpi::LogicalSize::new(960.0, 760.0))
			.with_window_icon(crate::icon());
		let window = el.create_window(attrs).expect("login window");
		let (send, proxy, cap) = (self.tokens.0.clone(), self.proxy.clone(), self.capability.clone());
		let view = WebViewBuilder::new()
			.with_url("https://discord.com/login")
			.with_incognito(true)
			.with_devtools(false)
			.with_initialization_script_for_main_only(HANDOFF.replace("__RUSTCORD_LOGIN_CAPABILITY__", &self.capability), true)
			.with_navigation_handler(|url| allowed(&url))
			.with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
			.with_ipc_handler(move |req| {
				if !req.uri().to_string().starts_with("https://discord.com") || req.body().len() > 2113 {
					return;
				}
				if let Some(token) = req.body().strip_prefix(&cap) {
					let _ = send.try_send(token.to_owned());
					let _ = proxy.send_event(());
				}
			})
			.build(&window)
			.expect("webview");
		self.window = Some(window);
		self.view = Some(view);
	}
	fn user_event(&mut self, el: &ActiveEventLoop, _: ()) {
		if let Ok(token) = self.tokens.1.try_recv() {
			let mut out = std::io::stdout();
			let _ = writeln!(out, "{token}");
			let _ = out.flush();
			el.exit();
		}
	}
	fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
		match event {
			WindowEvent::CloseRequested => el.exit(),
			WindowEvent::Resized(size) => {
				if let Some(v) = &self.view {
					let _ = v.set_bounds(wry::Rect {
						position: wry::dpi::PhysicalPosition::new(0, 0).into(),
						size: wry::dpi::PhysicalSize::new(size.width, size.height).into(),
					});
				}
			}
			_ => {}
		}
	}
}

fn allowed(url: &str) -> bool {
	let host = url.strip_prefix("https://").and_then(|r| r.split(['/', '?', '#', ':']).next()).unwrap_or("");
	host == "discord.com" || host == "hcaptcha.com" || host.ends_with(".hcaptcha.com") || url == "about:blank"
}

/// Child side, entered via `--login`.
pub fn run_webview() {
	let el = EventLoop::with_user_event().build().expect("event loop");
	let mut random = [0u8; 16];
	getrandom::fill(&mut random).expect("OS randomness");
	let capability = random.iter().map(|b| format!("{b:02x}")).collect::<String>() + ":";
	let mut app = Login { proxy: el.create_proxy(), window: None, view: None, tokens: mpsc::sync_channel(1), capability };
	let _ = el.run_app(&mut app);
}

#[cfg(test)]
mod tests {
	#[test]
	fn only_discord_and_captcha_navigate() {
		assert!(super::allowed("https://discord.com/login"));
		assert!(super::allowed("https://newassets.hcaptcha.com/x"));
		assert!(!super::allowed("https://discord.com.evil.io/"));
		assert!(!super::allowed("http://discord.com/"));
	}
}
