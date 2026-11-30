# Rustcord

NOTE: NOT MAINTAINED, JUST A TEST TO LEARN DISCORD FUNCTIONALITY

A small, fast native Discord client for Windows, written in Rust.

> Unofficial. Using a third-party client is against Discord's Terms of Service. Use at your own risk.

## Download

Grab `rustcord.exe` from the [Releases](../../releases) page and run it. Requires WebView2 (included with Windows 10/11).

## Build

```
cargo build --release
```

Needs Rust (version pinned in `rust-toolchain.toml`) and CMake.

## Sign in

Press **Sign in with Discord**. Discord's own login page opens; the token is stored in Windows Credential Manager under `rustcord`.

## License

MIT OR Apache-2.0. See `NOTICE.md` for third-party code.
