fn main() {
	// Exe icon (Explorer/taskbar); the window icon is loaded from this same resource.
	println!("cargo:rerun-if-changed=../assets/icons/rustcord.ico");
	embed_resource::compile("rustcord.rc", embed_resource::NONE).manifest_optional().unwrap();
}
