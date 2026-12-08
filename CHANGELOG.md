# Changelog

All notable changes to RustyConnect. The project was renamed from Palisade
during development; pre-rename history lives in git.

## [0.1.0] - 2026-12-08

### Added

- CPUI native GUI (`cpui` crate): portal list editor, password and
  one-time-code dialogs, rolling log view, settings — no webview.
- Windows system tray (`Shell_NotifyIconW`): left-click toggles the window,
  middle-click toggles the tunnel, right-click menu (Show / Connect /
  Disconnect / Quit). Solar Bold icons, theme-aware via
  `WM_THEMECHANGED`/`WM_SETTINGCHANGE("ImmersiveColorSet")`.
- Close-to-tray on Windows (hidden window keeps the session alive).
- Reconnect on wake: `WM_POWERBROADCAST` resume triggers a clean
  stop→connect cycle when `reconnect_on_drop` is on.
- Second-instance activation: a new launch shows the running instance
  (`FindWindowW` + `WM_TRAY_SHOW`) instead of starting a second session.
- Per-portal secrets: password storage is Keyring (default) or ConfigFile
  (opt-in with warning) per portal.
- Per-portal HIP report (`PortalConfig.hip_report`): Auto / Off / Built-in /
  custom script — mapped to openconnect `--csd-wrapper` and gpclient `--hip`.
- Per-portal direct-gateway connect (`PortalConfig.gateway`): gpclient
  `--as-gateway`, openconnect pointed at the gateway host directly.
- Connection-info probes (`rustyconnect_core::netinfo::NetInfo`): tunnel IP,
  routes, DNS, traffic counters — data layer for the connection-details UI.
- Windows self-elevation via `ShellExecuteW(runas)`; `RUSTYCONNECT_NO_ELEVATE`
  for debugging.
- GPConnect service cleanup: graceful disconnect and stale-session cleanup
  restart the service so routes/DNS are restored; stale detection skips the
  restart when no tunnel/adapter/stray process exists.
- Config migration from Palisade: legacy config files are adopted/merged,
  keyring falls back to the `palisade` service, the `Palisade` autostart
  Run value migrates to `RustyConnect`.
- NixOS-first packaging: flake, `services.rustyconnect` module, dev shell,
  `rustyconnect-helper` privileged-helper workspace (Linux).
- NRPT split DNS on Windows (`rustyconnect_core::nrpt`): after connect,
  the tunnel adapter's DNS suffix + servers are pinned into registry-backed
  NRPT rules so corporate names resolve via the tunnel even when another
  VPN owns the routes. Foreign-covered namespaces (e.g. the GPConnect
  service's own rules) are skipped; our `rustyconnect-*` rules are swept on
  disconnect, on connect, and at startup.
- `ConnState::Disconnecting` so teardown progress (GPConnect IPC
  disconnect/service restart) is visible in the UI and tray instead of
  sitting on "Connected".

### Fixed

- Tray actions queued forever behind a Win32-hidden window (no `WM_PAINT`
  → no frames): tray actions now unhide the main window first.
- `ipconfig /all` tunnel-IP parsing never matched (blank line after each
  adapter header reset the section state).
- Portal auth rejection (`auth-failed`/`status=512`) treated as terminal —
  no reconnect loop.
- Password written through `input_slot` on Windows (gpclient blocks on
  `read_line()` otherwise).
- Tunnel IP never appeared for gpclient: `ipconfig` prints
  `172.16.24.247(Preferred)` and the parser kept the parenthetical
  suffix, failing IPv4 validation; the first token is now used, and the
  address is polled for ~15 s after "Connected" since the adapter lags.
- Disconnect appeared instant with no progress: added the
  `Disconnecting` state around backend teardown.
- Stale-session cleanup only ran lazily on the first Connect — a killed
  GUI left the GPConnect tunnel up while the app reported Disconnected.
  Windows now cleans up once at session-worker startup.
- Switching a portal's `password_storage` in the editor left the secret
  in the old store (plaintext in `config.json` while set to Keyring);
  the editor now migrates the password between config and keyring.
