# Ferrune

Ferrune is a native desktop [Matrix](https://matrix.org) client modelled on
[Element Desktop](https://element.io), written in Rust. The interface is built with
[Rune](https://github.com/anomalyco/rune) and styled with
[Compound](https://compound.element.io) tokens and icons; the protocol, encryption, and local
storage come from [matrix-rust-sdk](https://github.com/matrix-org/matrix-rust-sdk).

The goal is full Element feature parity on Linux, macOS, and Windows, including native voice and
video calls with screen sharing on every platform (Element on macOS cannot share the screen).

## Installing

On Linux, these get you updates along with the rest of your system. For macOS, Windows and Flatpak,
download from the [latest release](https://github.com/adhi-thirumala/ferrune/releases/latest).

```sh
# Ubuntu 24.04, Debian 13, or newer (x86-64)
sudo curl -fsSLo /etc/apt/keyrings/ferrune.asc https://package.ferrune.adhithirumala.com/ferrune.asc
echo "deb [arch=amd64 signed-by=/etc/apt/keyrings/ferrune.asc] https://package.ferrune.adhithirumala.com/deb stable main" \
  | sudo tee /etc/apt/sources.list.d/ferrune.list
sudo apt update && sudo apt install ferrune

# Fedora (x86-64)
sudo curl -fsSLo /etc/yum.repos.d/ferrune.repo https://package.ferrune.adhithirumala.com/ferrune.repo
sudo dnf install ferrune

# Arch, with an AUR helper; ferrune and ferrune-git build from source
yay -S ferrune-bin
```

## Status

Implemented today:

**Account**

- Sign in with a password, through Matrix Authentication Service (OAuth 2.0 / OIDC), or with a
  server's single sign-on providers. Create an account, with registration tokens, terms, email and
  captcha steps, and reset a forgotten password by email.
- Session restore and logout. Session tokens and the store passphrase live in the OS keyring; the
  SDK's SQLite stores are encrypted with a random per-account passphrase.
- Settings for profile, password, devices and sessions, push rules and keywords, ignored users,
  and account deactivation, with links to OAuth account pages.

**Messages**

- Timelines with replies, reactions, edits, redactions, pinned messages, threads, link previews,
  read receipts and typing indicators. A divider marks the first unread message, and links,
  replies and pins jump to any message.
- Composer in Markdown or rich text, with a formatting toolbar, slash commands, mention and
  shortcode autocomplete, an emoji picker, spell check, and drafts that survive restarts. Uploads
  get a preview, a caption, progress, cancel and retry.
- Downloads show their progress in a popup, with cancel, retry and a way to the finished file.
- Polls, stickers from MSC2545 image packs, voice messages, and shared and live locations on a
  built-in map that loads only after you allow it.
- Audio and video playback in the app, encrypted files included.
- Message search in one room or all of them. Encrypted rooms are searched in an encrypted index on
  your device.
- Forward, copy a link, view source, report, and retry or cancel failed messages.

**Rooms and spaces**

- Room list with filters, live previews, unread and mention badges, favourites, low priority,
  notification modes, and a quick switcher. Drag the list's right edge left past its minimum
  width to collapse it. Click the arrow or drag the strip to the right to reopen the list.
- Create, join, preview and ask to join rooms; search public rooms on your server, other servers
  and third-party networks; search the user directory.
- Room and space settings: addresses, access, encryption, history, guests, roles and permissions,
  bans, notifications, upgrades and deletion. Leave with a reason, rejoin or forget rooms.
- Spaces with subspaces, room management, members, invites and suggested rooms.
- Browse the photos, videos and files of a room, and export a chat as a web page, plain text or
  JSON.

**Encryption**

- Matrix HTTPS and LiveKit signalling prefer hybrid post-quantum key exchange in TLS 1.3
  and can still connect to servers that only support classical key exchange. This protects
  the connection to the server, not the end-to-end keys for messages or call media.

- Verify devices and people by QR code or emoji, with a warning when a contact's identity changes.
- Recovery key setup and restore, key backup, key export and import, and identity reset.

**Calls**

- Voice and video calls over MatrixRTC with a LiveKit SFU, end-to-end encrypted media, microphone,
  camera and screen sharing on Linux, macOS and Windows, device pickers, and a ringtone for
  incoming calls.

**Desktop**

- Light and dark themes; Modern, IRC and bubble layouts; custom fonts; a 12 or 24-hour clock; and
  switches for avatars, receipts, typing indicators and membership changes, including whether you
  send receipts and typing notifications.
- Interface in English, German, French, Spanish, Brazilian Portuguese, Polish and Japanese,
  following the system or chosen in Settings. The translations haven't been reviewed by native
  speakers yet; corrections are welcome.
- Desktop notifications, tray icon, taskbar or dock badge, launch at login, single-instance launch,
  keyboard shortcuts, and `matrix:` links.
- Updates on Windows and macOS: Ferrune tells you when a new version is out, and downloads and
  installs it only when you choose to. Installing from the app needs a signing key (see
  [Packaging](#packaging)); without one, Ferrune links to the release page. On Linux, your package
  manager handles updates.

Known differences from Element:

- Stickers come from image packs, as in Cinny and FluffyChat, not from Element's sticker widget.
- Emoji and spell-check dictionaries keep their own languages, independent of the interface.

## Architecture

The workspace's crates have a strict boundary:

- **`crates/ferrune-core`** — the engine. It depends on matrix-rust-sdk, Tokio, and
  `ferrune-call`, never on Rune. It owns the `Client` on a private multi-thread Tokio runtime, so
  network, crypto, and disk work never touches the UI thread. Modules: `lib.rs` (public
  `Command`/`Event`, `Engine`, `Config`), `engine.rs` (actor loop, `Ctx`, abort-on-drop tasks),
  `auth.rs`, `rooms.rs`, `timeline.rs`, `crypto.rs`, `media.rs`, `convert.rs` (SDK → view
  models), `html.rs` (HTML → rich text), `vm.rs` (plain `Arc`-shared view models), `secrets.rs`,
  `call.rs` (MatrixRTC signalling and media keys), and one module per feature, such as `search.rs`,
  `polls.rs`, `room_settings.rs` or `history.rs`. A feature has its own request and update enums,
  carried by one variant each of `Command` and `Event`.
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
  `ui/` the shell, room list, room view, message rows, call view, panels, settings, dialogs, login,
  and widgets, with one file per feature named after its engine module; `update.rs` the updater,
  compiled only on Windows and macOS. The engine's sink forwards events through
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
- For audio, voice messages and video: GStreamer with its base and good plugins, and libav for
  H.264 and AAC. Without them, media can only be downloaded.

```sh
# Debian/Ubuntu
sudo apt install libxkbcommon0 libwayland-client0 libxkbcommon-x11-0 \
  mesa-vulkan-drivers gnome-keyring gstreamer1.0-plugins-base gstreamer1.0-plugins-good \
  gstreamer1.0-libav

# Fedora
sudo dnf install libxkbcommon wayland libxkbcommon-x11 mesa-vulkan-drivers gnome-keyring \
  gstreamer1-plugins-base gstreamer1-plugins-good gstreamer1-plugin-libav

# Arch
sudo pacman -S libxkbcommon wayland libxkbcommon-x11 mesa vulkan-icd-loader gnome-keyring \
  gst-plugins-base gst-plugins-good gst-libav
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
`crates/ferrune-core/tests/` exercise the engine against a real homeserver, one file per feature,
and are ignored by default. `call` also needs a LiveKit server:

```sh
cargo test --workspace
cargo test -p ferrune-core --test live -- --ignored
```

### Headless UI scenes

Every screen can be rendered without a window server. Scenes live in
`crates/ferrune/src/ui/scenes.rs`; an unknown scene name lists them all.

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

In Ferrune, choose "Create account", enter the homeserver `http://localhost:6167`, and use the
registration token above.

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
already have a GitHub Release, builds with the Nix dev shell on macOS and with MSVC on Windows,
caches the Cargo target directory, and publishes `.deb` and `.rpm` (both from
`packaging/linux/nfpm.yaml.in`), `.dmg` (arm64 and x86_64), Windows `-setup.exe`, Flatpak
(`packaging/flatpak/im.ferrune.Ferrune.yaml`), and Arch `.pkg.tar.zst` (from
`packaging/arch/PKGBUILD`) installers. The `.deb`, `.rpm`, and Arch packages include the FreeDesktop
desktop entry, AppStream metadata and hicolor icons. The `.dmg` is laid out by
[create-dmg](https://github.com/sindresorhus/create-dmg), so it opens to the app next to an
Applications shortcut. Run it manually with `force` to rebuild and re-upload an existing release; a
manual run also builds the Flatpak and Arch packages without publishing.

The `.deb` and `.rpm` share one binary, built on Ubuntu 24.04 with its own libraries and Clang from
apt.llvm.org. They need glibc 2.39 or newer: Ubuntu 24.04, Debian 13, or a supported Fedora. A
binary built in the Nix dev shell, including by `rune bundle`, starts only on machines with the same
`/nix/store` paths; the workflow fails if a package contains one.

Each release also carries a `PKGBUILD` (from `packaging/arch-bin/PKGBUILD`) that installs the
prebuilt Arch package as `ferrune-bin`:

```sh
curl -LO https://github.com/adhi-thirumala/ferrune/releases/latest/download/PKGBUILD
makepkg -si
```

`.github/workflows/aur.yml` publishes three packages to the [AUR](https://aur.archlinux.org) once the
`AUR_SSH_KEY` secret is set: `ferrune-bin` (the prebuilt package), `ferrune` (the release, built from
source) and `ferrune-git` (the latest commit on `main`, built from source). Every release updates
them, except pre-releases. The secret is an SSH private key without a passphrase, whose public half
is in the AUR account's profile.

`.github/workflows/packages.yml` publishes the apt and dnf repositories after every release, except
pre-releases. `packaging/repo/build.sh` makes their indexes, which hold only the latest version, and a
Cloudflare Worker with no code serves them and redirects package downloads to the GitHub release. It
needs two secrets: `PACKAGES_GPG_KEY`, the armored secret half of
`packaging/repo/public/ferrune.asc`, which also signs the `.rpm`, and `CLOUDFLARE_API_TOKEN`.

Signing is optional and off by default. Add repository secrets to sign releases:

- macOS: `APPLE_CERT_P12_BASE64` (base64 Developer ID Application `.p12`),
  `APPLE_CERT_P12_PASSWORD`, `APPLE_SIGN_IDENTITY`, and `APPLE_NOTARY_KEY_BASE64`
  (base64 App Store Connect `.p8`), `APPLE_NOTARY_KEY_ID`, `APPLE_NOTARY_ISSUER_ID`.
  `APPLE_NOTARY_PROFILE` can replace the API key on a runner with a stored notary profile.
- Windows: `WINDOWS_SIGN_PFX_BASE64` (base64 `.pfx`), `WINDOWS_SIGN_PFX_PASS`, and optional
  `WINDOWS_SIGN_SHA1`, `WINDOWS_SIGN_TOOL`, `WINDOWS_SIGN_CMD`, `WINDOWS_SIGN_DLIB`,
  `WINDOWS_SIGN_DMDF`, `WINDOWS_SIGN_TIMESTAMP_URL`.

Unset secrets leave macOS packages ad-hoc signed and Windows packages unsigned.

Installed copies on Windows and macOS update themselves from a signed manifest in the latest
release. `packaging/update/public-keys` explains how to create its key and the
`UPDATE_SIGNING_KEY` secret. Until both exist, Ferrune only links to new releases.

`rune bundle` takes a single icon and category for every target. The manifest points at the 1024 px
PNG and the FreeDesktop category. macOS release builds pass `--icon packaging/macos/Ferrune.icon`,
an Icon Composer icon with light and dark backgrounds, which needs Xcode 26 to compile; they should
also override the category with `--category public.app-category.social-networking`.

The application icon is `assets/app-icon/ferrune.svg`; `ferrune-16.png` through
`ferrune-1024.png` are its renders. Regenerate them after editing the SVG:

```sh
cd assets/app-icon
for s in 16 24 32 48 64 128 256 512 1024; do
  rsvg-convert -w "$s" -h "$s" -o "ferrune-$s.png" ferrune.svg
done
magick ferrune-{16,24,32,48,64,128,256}.png ferrune.ico   # embedded in ferrune.exe
```

The macOS icon has the same drawing in two layers, `crab.svg` and `sunglasses.svg` in
`packaging/macos/Ferrune.icon/Assets`. Change them along with `ferrune.svg`.

The crab is [Ferris](https://rustacean.net) by Karen Rustad Tölva, which is in the public domain
(CC0).

## Data locations

Ferrune uses Rune's `AppDirs` with the application ID `im.ferrune.Ferrune`, so everything follows
the platform conventions:

| | Linux (XDG) | macOS | Windows |
|---|---|---|---|
| Data (encrypted SDK stores) | `$XDG_DATA_HOME/im.ferrune.Ferrune` (`~/.local/share`) | `~/Library/Application Support/im.ferrune.Ferrune` | `%APPDATA%\im.ferrune.Ferrune` |
| Cache (media, map tiles) | `$XDG_CACHE_HOME/im.ferrune.Ferrune` (`~/.cache`) | `~/Library/Caches/im.ferrune.Ferrune` | `%LOCALAPPDATA%\im.ferrune.Ferrune\Cache` |
| State | `$XDG_STATE_HOME/im.ferrune.Ferrune` (`~/.local/state`) | `~/Library/Application Support/im.ferrune.Ferrune` | `%LOCALAPPDATA%\im.ferrune.Ferrune` |
| Logs | `$XDG_STATE_HOME/im.ferrune.Ferrune/logs` | `~/Library/Logs/im.ferrune.Ferrune` | `%LOCALAPPDATA%\im.ferrune.Ferrune\Logs` |

The data folder holds only the account index and encrypted SQLite stores. Session tokens and the
store passphrase are stored exclusively in the OS keyring: Keychain on macOS, Credential Manager
on Windows, and Secret Service on Linux. They are never written to disk in plaintext.

## License

Ferrune is licensed under the [GNU Affero General Public License v3.0 or later](LICENSE)
(`AGPL-3.0-or-later`).

The Compound design tokens and icons are also AGPL-3.0; see `assets/icons/LICENSE-compound`.
