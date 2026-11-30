# Fork patches

Carried on top of upstream cjpais/Handy v0.10.2 (see `base.json`).

- fix: close the settings window instead of hiding it — carried — a hidden settings window keeps its WebView2 renderer resident while Handy sits in the tray; not upstream at v0.10.2.
- feat: native Windows Direct2D/DirectWrite recording overlay (`src-tauri/src/native_overlay.rs`) — carried — replaces the persistent WebView2 `recording_overlay` window on Windows (supporting Minimal pill, Live streaming panel, Notices, cancel button, light/dark/system theme, multi-monitor DPI + text scale) so zero `msedgewebview2.exe` processes stay resident while Handy sits in the tray.
- fix: skip creating hidden `main` WebView2 window on hidden startup when onboarding is complete, tray is available, permissions are granted, and no retired ONNX model migration is needed — carried — initializes Enigo and shortcuts directly in Rust so hidden launches boot with zero `msedgewebview2.exe` processes.
- fork: identity (endpoint, key, no Authenticode) and config guard — carried — the app must trust only the fork's releases.
- fork: ActivityGate, single updater path, idle-gated background updater — carried — self-updates must never interrupt dictation, history retries, or file transcriptions (gated through `TranscriptionJobManager` and surfaced via `NoticeCode::UpdateInstalling`).
- fork: release scripts and fork-release.yml — carried — rebuilds and publishes on every upstream release (updated at v0.10.2 to drop ONNX Runtime and run `bun run check:catalog`).

First release `v0.9.8-jw.1` was installed over stock 0.9.8 on 2026-10-21 (backup in `D:\Backups\handy-2026-10-21`).
Rebased manually onto upstream v0.10.2 on 2026-11-30 after `src-tauri/src/lib.rs`, `src-tauri/src/actions.rs`, `src-tauri/src/commands/history.rs`, and the new notices framework changed upstream.

## Baseline at v0.9.8

Measured on `jw` with the patch above applied; it adds and removes no tests.

- `cargo test` (src-tauri): 274 passed; 0 failed; 0 ignored.
- `cargo fmt --check`: clean.
- `bun run lint`: clean.
- Release build warnings in upstream code: unused import `Emitter` (src/secure_input.rs:23); unused assignment `model_takes_initial_prompt` (src/managers/transcription.rs:1249).
