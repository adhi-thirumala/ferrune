# Ferrune

Ferrune is a native desktop [Matrix](https://matrix.org) client modelled on
[Element Desktop](https://element.io), written in Rust. The interface is built with
[Rune](https://github.com/anomalyco/rune) and styled with
[Compound](https://compound.element.io) tokens and icons; the protocol, encryption, and local
storage come from [matrix-rust-sdk](https://github.com/matrix-org/matrix-rust-sdk).

The goal is full Element feature parity on Linux, macOS, and Windows, including native voice and
video calls with screen sharing on every platform (Element on macOS cannot share the screen).

## Status

Implemented today:

- Password login with server discovery, and OAuth 2.0 / OIDC login through Matrix Authentication
  Service in the system browser.
- Session restore and logout. Session tokens and the store passphrase live in the OS keyring; the
  SDK's SQLite stores are encrypted with a random per-account passphrase.
- Room list with filters (all, unread, favourites, invites), search, live previews, unread and
  mention badges, favourites, mark-as-unread, notification modes, low priority, and a quick
  switcher across all rooms.
- Room view with paginated timelines, encrypted rooms, rich text and pills, replies, reactions,
  edits, redactions, pinned messages, threads, retry/cancel for local echoes, file uploads
  (including pasted images), media lightbox, typing indicators, read receipts, join and leave.
- Composer with mention and shortcode autocomplete and an emoji picker.
- Spaces: space bar, space home, subspaces, and filtering the room list by space.
- Room management: create rooms and direct messages, invites, room info and member list, user
  profiles, kick/ban/unban, room details edits, user directory and public room search, and
  joining by room ID, alias, or `matrix:` / matrix.to link.
- End-to-end encryption: emoji device verification, recovery-key setup and restore, key backup
  status, key export and import, and verification of other sessions.
- Interface in English, German, French, Spanish, Brazilian Portuguese, Polish and Japanese,
  following the system or chosen in Settings (translation in progress).
- Settings: profile, password, devices and sessions, push rules and keywords, ignored users,
  account deactivation, and OAuth account pages.
- Calls: voice and video calls over MatrixRTC with a LiveKit SFU, end-to-end encrypted media,
  microphone, camera, and screen sharing on Linux, macOS, and Windows, incoming call ringing,
  and device pickers.
- Native desktop integration: Compound light/dark themes, native file dialogs, in-window menus
  and toasts, keyboard shortcuts, desktop notifications, tray icon, taskbar/dock badge, launch at
  login, single-instance launch, and `matrix:` URL scheme registration in the bundle metadata.

Full Element parity remains the goal.

## Architecture

The workspace's crates have a strict boundary:

- **`crates/ferrune-core`** — the engine. It depends on matrix-rust-sdk, Tokio, and
  `ferrune-call`, never on Rune. It owns the `Client` on a private multi-thread Tokio runtime, so
  network, crypto, and disk work never touches the UI thread. Modules: `lib.rs` (public
  `Command`/`Event`, `Engine`, `Config`), `engine.rs` (actor loop, `Ctx`, abort-on-drop tasks),
  `auth.rs`, `rooms.rs`, `timeline.rs`, `crypto.rs`, `media.rs`, `convert.rs` (SDK → view
  models), `html.rs` (HTML → rich text), `vm.rs` (plain `Arc`-shared view models), `secrets.rs`,
  `call.rs` (MatrixRTC signalling and media keys), `threads.rs`, `spaces.rs`, `members.rs`,
  `room_admin.rs`, `directory.rs`, `settings.rs`, `devices.rs`, and `notifications.rs`.
- **`crates/ferrune-call`** — call media: a LiveKit room with per-participant end-to-end
  encryption, platform audio devices, camera capture, and screen capture on Linux, macOS, and
  Windows. It depends on neither Rune nor matrix-rust-sdk; `ferrune-core` owns who is in a call
  and the media keys.
- **`crates/ferrune-l10n`** — localization, used by the engine and the application: message
  lookup, plural rules, dates, and the translations as PO files. Its documentation says how to
  write and translate messages. **`crates/ferrune-l10n-tool`** extracts the messages from the
  sources and checks the translations.
- **`crates/ferrune`** — the Rune application. `app.rs` holds the UI state and applies engine
  events; `theme.rs` carries the Compound tokens and type scale; `icons.rs` the Compound icons;
  `ui/` the shell, room list, room view, message rows, call view, thread and room-info panels,
  settings, dialogs, login, and widgets. The engine's sink forwards events through
  `AppHandle::update`, keeping state mutation on the UI thread.

The UI talks to the engine only through `ferrune_core::Command` and receives only
`ferrune_core::Event` carrying plain view models from `ferrune_core::vm`. `ferrune-core` must not
gain a Rune dependency.

## Building

Requirements common to all platforms:

- Rust 1.96 or newer (edition 2024) with Cargo.
- Network access on the first build: Rune is pinned by git revision in `Cargo.toml`, and Cargo
  fetches it together with the crates.io dependencies.
- For hardware acceleration, a working GPU driver (Vulkan, Metal, or Direct3D 12). Rune can
  paint simple windows on the CPU. Building and taking headless `--snap` snapshots require
  neither a GPU nor a desktop keyring.

### Linux

On x86-64 and ARM64 Linux, the Nix flake provides Clang and the native build and runtime
libraries. It uses the Rust toolchain already on your `PATH`, such as the one managed by
[rustup](https://rustup.rs/). With flakes enabled and [direnv hooked into your shell](https://direnv.net/docs/hook.html),
run this once from the repository root:

```sh
direnv allow
```

Direnv loads the flake into your current shell when you enter the repository and restores your
environment when you leave. Without direnv, use `nix develop`. The first Cargo build downloads
LiveKit's WebRTC archive.

The flake provides the Vulkan loader. Your system supplies the driver for your GPU. To sign in,
Ferrune needs an unlocked Secret Service keyring such as GNOME Keyring or KWallet in your
desktop session. It stores the session tokens and the passphrase for the encrypted database.

Without Nix, install Clang 21 or newer, libclang, Linux kernel headers, pkg-config, CMake,
GLib development headers, X11 development headers, and NASM on x86-64. Rune loads its
windowing libraries at runtime:

- `libxkbcommon` and `libwayland-client` (Wayland).
- For X11: `libxkbcommon-x11` and a Vulkan driver such as `mesa-vulkan-drivers`.

```sh
# Debian/Ubuntu
sudo apt install libxkbcommon0 libwayland-client0 libxkbcommon-x11-0 \
  mesa-vulkan-drivers gnome-keyring

# Fedora
sudo dnf install libxkbcommon wayland libxkbcommon-x11 mesa-vulkan-drivers gnome-keyring

# Arch
sudo pacman -S libxkbcommon wayland libxkbcommon-x11 mesa vulkan-icd-loader gnome-keyring
```

### macOS

- macOS 13 or newer.
- Xcode Command Line Tools (`xcode-select --install`).
- The system Keychain needs no extra setup. Camera, microphone, and screen-recording permission
  prompts will be requested on first use; the bundle metadata declares the usage strings.

### Windows

- Windows 10 or 11 on x64.
- The MSVC toolchain (`rustup default stable-msvc`) and Visual Studio Build Tools with the
  Desktop development with C++ workload.
- Credential Manager is used for secrets and needs no extra setup.
- Building MSIX packages additionally needs the Windows SDK (`makeappx`, `signtool`).

## Running

```sh
cargo run -p ferrune
```

For an optimized binary:

```sh
cargo build --release -p ferrune
```

Logging goes to the platform's log directory (see below); set `RUST_LOG` to filter, for example
`RUST_LOG=ferrune_core=debug,ferrune=debug cargo run -p ferrune`.

## Testing

Unit tests cover pure conversion and helper code. Integration tests under
`crates/ferrune-core/tests/` exercise the engine against a real homeserver and are ignored by
default:

```sh
cargo test --workspace
cargo test -p ferrune-core --test live -- --ignored
```

### Headless UI scenes

Every screen can be rendered without a window server. Scenes live in
`crates/ferrune/src/ui/scenes.rs`: `login`, `credentials`, `home`, `verify`, `emoji`, and `reply`.

```sh
cargo run -p ferrune -- --snap target/snaps/home.png --scene home --size 1280x820
cargo run -p ferrune -- --snap target/snaps/login.png --scene login --size 1280x820
```

Scenes are in English unless `FERRUNE_LANG` names another language, such as `FERRUNE_LANG=de`.
Pass `--tree target/snaps/home.json` alongside `--snap` to dump the element tree for inspection.

### Translations

`cargo test --workspace` fails when a message in the sources isn't in the translation template or a
translation is broken. After changing messages, bring the files in `crates/ferrune-l10n/po/` up to
date; `check` runs the same checks on their own:

```sh
cargo run -p ferrune-l10n-tool -- update
cargo run -p ferrune-l10n-tool -- check
```

### Local homeserver

Engine work is tested against a local [Tuwunel](https://github.com/matrix-construct/tuwunel)
homeserver with simplified sliding sync. It listens on port 6167, uses server name `localhost`,
and accepts the registration token `ferrune-dev`:

```sh
docker run -d --name ferrune-hs \
  -p 6167:6167 \
  -v ferrune-hs-db:/var/lib/tuwunel \
  -e TUWUNEL_SERVER_NAME=localhost \
  -e TUWUNEL_DATABASE_PATH=/var/lib/tuwunel \
  -e TUWUNEL_ADDRESS=0.0.0.0 \
  -e TUWUNEL_PORT=6167 \
  -e TUWUNEL_ALLOW_REGISTRATION=true \
  -e TUWUNEL_REGISTRATION_TOKEN=ferrune-dev \
  -e TUWUNEL_ALLOW_FEDERATION=false \
  -e TUWUNEL_LOG=info \
  ghcr.io/matrix-construct/tuwunel:latest
```

In Ferrune, sign in with homeserver `http://localhost:6167` and server name `localhost`. Register
test accounts through the `m.login.registration_token` UIA flow with the token above.

## Packaging

`rune bundle` reads its defaults from `[package.metadata.rune.bundle]` in
`crates/ferrune/Cargo.toml`: application ID `im.ferrune.Ferrune`, display name `Ferrune`, the
`matrix:` URL scheme, the Linux/FreeDesktop category, the app icon, the Windows MSIX publisher
identity, and the macOS camera, microphone, and screen-capture usage descriptions.

```sh
cargo install --git https://github.com/anomalyco/rune \
  --rev ac4883a328c5cf6fc94780f5b00ceec85fc08a91 rune-cli

rune bundle -p ferrune --dry-run   # resolve and validate the plan
rune bundle -p ferrune             # build the packages for the host OS
```

Signing and notarization credentials come from the environment (`APPLE_SIGN_IDENTITY`,
`APPLE_NOTARY_PROFILE`, `WINDOWS_SIGN_*`); they are never read from TOML. Linux desktop-entry and
AppStream metadata templates live in `packaging/linux/`.

Releases are automated by `.github/workflows/release.yml`. Bump `[workspace.package] version` in
`Cargo.toml` on `main`, or push a matching `v<version>` tag. The workflow skips versions that
already have a GitHub Release, builds with the Nix dev shell on Linux and macOS and with MSVC on
Windows, caches the Cargo target directory, and publishes `.deb`, `.rpm` (from
`packaging/linux/nfpm.yaml.in`), `.dmg` (arm64 and x86_64), and Windows `-setup.exe` installers.
Run it manually with `force` to rebuild and re-upload an existing release.

Signing is optional and off by default. Add repository secrets to sign releases:

- macOS: `APPLE_CERT_P12_BASE64` (base64 Developer ID Application `.p12`),
  `APPLE_CERT_P12_PASSWORD`, `APPLE_SIGN_IDENTITY`, and `APPLE_NOTARY_KEY_BASE64`
  (base64 App Store Connect `.p8`), `APPLE_NOTARY_KEY_ID`, `APPLE_NOTARY_ISSUER_ID`.
  `APPLE_NOTARY_PROFILE` can replace the API key on a runner with a stored notary profile.
- Windows: `WINDOWS_SIGN_PFX_BASE64` (base64 `.pfx`), `WINDOWS_SIGN_PFX_PASS`, and optional
  `WINDOWS_SIGN_SHA1`, `WINDOWS_SIGN_TOOL`, `WINDOWS_SIGN_CMD`, `WINDOWS_SIGN_DLIB`,
  `WINDOWS_SIGN_DMDF`, `WINDOWS_SIGN_TIMESTAMP_URL`.

Unset secrets leave macOS packages ad-hoc signed and Windows packages unsigned.

`rune bundle` takes a single icon and category for every target. The manifest points at the 1024 px
PNG (used by Linux and MSIX) and the FreeDesktop category; macOS release builds should override
these with an `.icns` or Icon Composer icon and `--category public.app-category.social-networking`.

The application icon is `assets/app-icon/ferrune.svg`; `ferrune-16.png` through
`ferrune-1024.png` are its renders. Regenerate them after editing the SVG:

```sh
cd assets/app-icon
for s in 16 24 32 48 64 128 256 512 1024; do
  rsvg-convert -w "$s" -h "$s" -o "ferrune-$s.png" ferrune.svg
done
```

## Data locations

Ferrune uses Rune's `AppDirs` with the application ID `im.ferrune.Ferrune`, so everything follows
the platform conventions:

| | Linux (XDG) | macOS | Windows |
|---|---|---|---|
| Data (encrypted SDK stores) | `$XDG_DATA_HOME/im.ferrune.Ferrune` (`~/.local/share`) | `~/Library/Application Support/im.ferrune.Ferrune` | `%APPDATA%\im.ferrune.Ferrune` |
| Cache | `$XDG_CACHE_HOME/im.ferrune.Ferrune` (`~/.cache`) | `~/Library/Caches/im.ferrune.Ferrune` | `%LOCALAPPDATA%\im.ferrune.Ferrune\Cache` |
| State | `$XDG_STATE_HOME/im.ferrune.Ferrune` (`~/.local/state`) | `~/Library/Application Support/im.ferrune.Ferrune` | `%LOCALAPPDATA%\im.ferrune.Ferrune` |
| Logs | `$XDG_STATE_HOME/im.ferrune.Ferrune/logs` | `~/Library/Logs/im.ferrune.Ferrune` | `%LOCALAPPDATA%\im.ferrune.Ferrune\Logs` |

The data folder holds only the account index and encrypted SQLite stores. Session tokens and the
store passphrase are stored exclusively in the OS keyring: Keychain on macOS, Credential Manager
on Windows, and Secret Service on Linux. They are never written to disk in plaintext.

## License

Ferrune is licensed under the [GNU Affero General Public License v3.0 or later](LICENSE)
(`AGPL-3.0-or-later`).

The Compound design tokens and icons are also AGPL-3.0; see `assets/icons/LICENSE-compound`.
