# Fork patches

Carried on top of upstream cjpais/Handy v0.10.3 (see `base.json`).

- fix: close the settings window instead of hiding it — carried — a hidden settings window keeps its WebView2 renderer resident while Handy sits in the tray; not upstream at v0.10.3.
- feat: native Windows Direct2D/DirectWrite recording overlay (`src-tauri/src/native_overlay.rs`) — carried — replaces the persistent WebView2 `recording_overlay` window on Windows (supporting Minimal pill, Live streaming panel, Notices, cancel button, light/dark/system theme, multi-monitor DPI + text scale) so zero `msedgewebview2.exe` processes stay resident while Handy sits in the tray.
- feat: localhost UDP voice telemetry emitter (`src-tauri/src/carthing_telemetry.rs`) — carried — emits non-blocking JSON dictation state, 30fps 16-band FFT mic levels, live streaming text, and notices to `127.0.0.1:19876` (`HANDY_CARTHING_ADDR`) for `carthing-display`, independent of desktop `overlay_style` so `OverlayStyle::None` lets the Car Thing replace the on-screen overlay.
- fix: skip creating hidden `main` WebView2 window on hidden startup when onboarding is complete, tray is available, permissions are granted, and no retired ONNX model migration is needed — carried — initializes Enigo and shortcuts directly in Rust so hidden launches boot with zero `msedgewebview2.exe` processes.
- fix(windows): pull in `tao`'s `TaskbarCreated` deadlock fixes (cherry-picked from upstream #2744 ahead of v0.10.4) — drop once upstream tags a release containing #2744.
- fix(windows): omit unused tray popup menu accelerators on Windows (`src-tauri/src/tray.rs`) — carried — avoids leaking 1 `HACCEL` USER handle per tray menu rebuild in `muda 0.19.3` (`tauri 2.11.5`).
- fork: identity (endpoint, key, no Authenticode) and config guard — carried — the app must trust only the fork's releases.
- fork: ActivityGate, single updater path, idle-gated background updater — carried — self-updates must never interrupt dictation, history retries, or file transcriptions (gated through `TranscriptionJobManager` and surfaced via `NoticeCode::UpdateInstalling`).
- fork: release scripts and fork-release.yml — carried — rebuilds and publishes on every upstream release (updated at v0.10.3 to run `bun run check:color-fallbacks`).

First release `v0.9.8-jw.1` was installed over stock 0.9.8 on 2026-10-21 (backup in `D:\Backups\handy-2026-10-21`).
Rebased manually onto upstream v0.10.2 on 2026-11-30 after `src-tauri/src/lib.rs`, `src-tauri/src/actions.rs`, `src-tauri/src/commands/history.rs`, and the new notices framework changed upstream.
Rebased manually onto upstream v0.10.3 on 2026-12-29 after `src-tauri/src/lib.rs` startup and close handling changed in upstream #2557 and #2614.

## Baseline at v0.9.8

Measured on `jw` with the patch above applied; it adds and removes no tests.

- `cargo test` (src-tauri): 274 passed; 0 failed; 0 ignored.
- `cargo fmt --check`: clean.
- `bun run lint`: clean.
- Release build warnings in upstream code: unused import `Emitter` (src/secure_input.rs:23); unused assignment `model_takes_initial_prompt` (src/managers/transcription.rs:1249).
