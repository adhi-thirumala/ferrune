# Agent notes

## GitHub Actions

Test workflow changes locally with [`act`](https://nektosact.com) before pushing:

```sh
# Schema validation only; no Docker daemon needed.
nix develop --command act --validate -W .github/workflows/release.yml

# Dry-run a specific event/job. This also needs Docker access.
nix develop --command act -n -W .github/workflows/release.yml \
  -P ubuntu-24.04=catthehacker/ubuntu:act-24.04 \
  workflow_dispatch

# Run one Linux job for real (requires Docker; see below).
nix develop --command act -W .github/workflows/release.yml \
  -P ubuntu-24.04=catthehacker/ubuntu:act-24.04 \
  -j version workflow_dispatch
```

`act` needs access to the Docker socket (`/var/run/docker.sock`). If `docker ps` fails with
permission denied, run `act` from a shell where the user is in the `docker` group or otherwise has
socket access. The `build` matrix includes macOS and Windows runners that `act` cannot emulate; test
the Linux jobs (`version`, `flatpak`, `arch`, `release`) or validate the full workflow schema.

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


