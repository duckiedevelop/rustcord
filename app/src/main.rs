#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod clip;
mod discord;
mod login;
mod markup;
mod soft;
mod ui;
mod voice;

/// The exe's embedded icon (resource 1, see build.rs).
pub fn icon() -> Option<winit::window::Icon> {
	#[cfg(windows)]
	{
		use winit::platform::windows::IconExtWindows;
		winit::window::Icon::from_resource(1, None).ok()
	}
	#[cfg(not(windows))]
	None
}

fn main() -> Result<(), winit::error::EventLoopError> {
	if std::env::args().any(|a| a == "--login") {
		login::run_webview();
		return Ok(());
	}
	// Both ring (image loader) and aws-lc-rs (REST) are linked; pick one for rustls.
	let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
	// Read the UTC offset before any thread exists (required on Unix).
	let offset = time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC);
	let token = platform::load_session().ok().flatten().map(|s| s.expose().to_owned());
	let prefs = ui::Prefs::load();
	let attrs = winit::window::Window::default_attributes()
		.with_title("Rustcord")
		.with_inner_size(winit::dpi::LogicalSize::new(prefs.size[0], prefs.size[1]))
		.with_min_inner_size(winit::dpi::LogicalSize::new(640.0, 400.0))
		.with_window_icon(icon());
	let result = soft::run(attrs, ui::BG, move |ctx| ui::App::new(ctx, token, offset, prefs));
	// Let audio/capture threads close their devices before the process exits.
	discord_voice::wait_for_media_threads(std::time::Duration::from_secs(3));
	result
}
