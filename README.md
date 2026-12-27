# Clipit

Clipboard history for the COSMIC panel. It watches what you copy, keeps a searchable list, and puts any entry back on the clipboard when you pick it.

This is a COSMIC applet, not a standalone window. It only makes sense on COSMIC (Wayland). Clicking an entry copies it. You paste with Ctrl+V like anything else.

Licensed under [MIT](LICENSE).

## Requirements

- COSMIC desktop on Wayland
- [Rust](https://rustup.rs/) stable with edition 2024 and File::try_lock support (tested with 1.101.0)
- `git` (libcosmic and cosmic-settings-config are pulled from GitHub)
- A C toolchain and the system libraries below

`just` is optional. The [justfile](justfile) is the same recipe set other COSMIC projects use.

## Dependencies

Rust crates come in through Cargo. You still need headers on the machine, because libcosmic and the Wayland stack link against them.

| What | Why |
| --- | --- |
| `pkg-config` / `pkgconf` | Find the libraries below at build time |
| `cmake` | Some native crates invoke it |
| `libxkbcommon` | Keyboard handling (the build dies without this) |
| `fontconfig`, `freetype`, `expat` | Text rendering in iced/libcosmic |
| `libwayland` | Wayland client protocol |

Debian, Ubuntu, Pop!_OS:

```sh
sudo apt install git pkgconf cmake \
  libexpat1-dev libfontconfig-dev libfreetype-dev \
  libxkbcommon-dev libwayland-dev
```

Fedora:

```sh
sudo dnf install git pkgconf cmake \
  expat-devel fontconfig-devel freetype-devel \
  libxkbcommon-devel wayland-devel
```

Arch:

```sh
sudo pacman -S --needed git pkgconf cmake \
  expat fontconfig freetype2 libxkbcommon wayland
```

Rust itself:

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

Optional, for `just build-release` / `just install-user`:

```sh
cargo install just
```

Runtime: COSMIC already has the compositor and session bus. No extra packages after the binary is installed, as long as `clipit` is on `PATH`.

## Install

Fastest path, user-local, no root for the applet itself (sudo only if the packages above are missing):

```sh
./setup.sh
```

That installs build packages if needed, builds `--release`, and copies:

- `~/.local/bin/clipit`
- `~/.local/share/applications/dev.clipit.Clipit.desktop`

`~/.local/bin` must be on `PATH`. Log out and back in once if `which clipit` fails.

Manual:

```sh
cargo build --release
just install-user
```

System-wide (needs root):

```sh
cargo build --release
sudo just install
```

That puts the binary in `/usr/bin` and the desktop file in `/usr/share/applications`.

Uninstall:

```sh
just uninstall-user    # ~/.local
sudo just uninstall    # /usr
```

## Add it to the panel

COSMIC Settings → Panel → Applets → **+** → Clipit.

If the panel already had Clipit configured, kill and restart it so it picks up a new binary:

```sh
pkill cosmic-panel
```

COSMIC restarts the panel on its own.

## Keyboard shortcut

On launch, if the binding is free and Clipit has no custom shortcut, the applet writes **Super+V → `clipit --toggle`** into COSMIC's custom shortcuts (`com.system76.CosmicSettings.Shortcuts`). Change or delete it in Settings → Keyboard like any other custom binding.

`clipit --toggle` talks to the running applet over D-Bus (`dev.clipit.Clipit`, method `Toggle`). Bind that command from any launcher if Super+V is already taken.

## Usage

Click the paste icon in the panel, or Super+V.

- Type to search
- ↑ / ↓ then Enter copies the highlighted row
- Click a row to copy and close
- ★ pins (survives Clear and size trim)
- Expand shows full text or a larger image
- Delete, then undo in the footer if you miss
- Gear opens settings

Copy, then paste in the other app with Ctrl+V. Clipit does not inject keystrokes into the focused window.

## Keyboard and tools

Typing highlights the first result. ↑ and ↓ move through pages of results. Enter copies, Shift+Enter omits HTML, Ctrl+P toggles a pin and Ctrl+Z restores a deletion. Escape backs out of editing or settings, clears a query and finally closes. The warning with a circular arrow retries a failed copy. Selection follows the item as new clips arrive.

Search uses case-insensitive substrings and ordered character matching. Combine words with `today` (local date), `is:pinned`, `is:snippet` or `type:` followed by `text`, `url`, `email`, `code`, `json`, `color`, `command`, `path` or `image`. Types are local heuristics. The circle button covers previews until toggled again. Opening a draft reveals its contents.

- Ctrl+E or ✎ opens an editable plain-text copy of a row. Transformation buttons operate on the draft. JSON formatting preserves exact numbers and key order. Removing tracking parameters keeps the original encoding of other parameters. Check the preview before copying. Escape discards it. Open accepts a single HTTP(S) URL. Internal spaces, line breaks and control characters disable it. Only pressing the browser button invokes xdg-open. Clipboard commands and QR results are never executed.
- Ctrl+N or + creates a named snippet. Give it a unique name and optional tags. Save updates the selected snippet or creates a separate pinned item from ordinary text. If a save fails, the draft stays open for retry and the previous version stays intact. Snippets survive ordinary clears and limits. Deleting one or purging all history removes it. If another snippet now has the deleted name, rename the replacement before retrying Undo.
- Ctrl+M or ☑ marks the highlighted item in order. Merge buttons appear for text-only selections. Each button counts its own separators toward the 100,000-byte UTF-8 limit. ▶1 puts only the next item on the clipboard. Paste manually, reopen and repeat. Re-mark to deselect.
- Expand a stored image. HEX shows dimensions, file bytes and up to five sampled pixel colors. If you request several image actions in succession, only the latest result opens in the editor. OCR and QR require local Tesseract with English data and ZBar (zbarimg) respectively. They run only when pressed. Outputs open in the editor. PNG, JPEG and ½ PNG **save** a conversion under the private Clipit saved directory. Animated images use one frame and JPEG loses transparency. A warning indicates unavailable tools or invalid input.
- In Data, the temporary button switches to a separate 15-minute memory-only history and discards Undo and queue state. It blocks export and snippet saving and limits active temporary images to 32 MB, including images restored by Undo. Press ■ to end early. Regular history continues to expire during the session. Clipit discards temporary entries on exit or expiry. Memory can be swapped or captured by crash dumps. The OS clipboard, primary selection and other apps may retain copies.
- Data shows payload bytes. Image day and count buttons cycle extra unpinned limits (0 disables the extra limit). Lower limits take effect immediately. Clear 15m removes recent unpinned items. Large cleanup removes unpinned images above 1 MB and text plus HTML above 80 kB. Both clear Undo. Ordinary cleanup and purge leave exports and explicitly saved conversions alone.

See [verification and disposable smoke checks](ROADMAP.md) and [binary packages, upgrades and removal](packaging/README.md).

## Features

Capture:

- Text from any Wayland app that talks the regular clipboard
- Rich text: when an app offers `text/html`, Clipit stores it alongside the
  plain text and re-offers both on copy, so formatting survives a trip
  through history into HTML-aware apps. The expanded view can show the
  HTML source
- Images: PNG, JPEG, GIF, WebP, and BMP capture (probed in that order).
  Clipit checks the format and decodes images with size limits before capture.
  Each dimension must fit within 8,192 pixels and the decoder has a 96 MiB allocation budget. Re-copy serves the stored format's own MIME
  type. Animated GIFs capture whole and render their first frame in the
  popup
- Optional primary-selection capture: middle-click copies land in the same
  history (off by default, toggle in settings). Copies made from Clipit go
  to both the regular clipboard and the primary selection
- Re-copying the same content moves that row to the top and keeps the pin
- Ignore patterns: skip a text entry if its plain text or raw HTML contains a pattern
- Hard skips: text over 100 KB, images over 4 MB, non-UTF-8, undecodable
  image data
- Optional expiry of unpinned rows (1 / 7 / 30 days), checked at least once per minute while running

Popup and data:

- Search, pin, delete, undo, expand
- History size 50 / 100 / 250 / 500 / 1000 / 10000
- Fallback poll interval 300 / 800 / 1500 / 3000 ms
- Image capture on/off, primary-selection capture on/off
- Export a timestamped folder under `~/Documents`

Settings live in cosmic-config under `dev.clipit.Clipit` (version 4, with v3 fallback).

## Data and privacy

Clipit skips offers marked sensitive with the desktop password-manager hint before reading any payload. Not all applications mark secrets. In Settings → Privacy, turn on **Pause capture** before copying unmarked secrets. Choose 5, 15, 30 or 60 minutes or use the toggle until you resume or restart the applet. Timers are checked once a minute.

Stored under `$XDG_DATA_HOME/clipit` (usually `~/.local/share/clipit`):

| Path | Contents |
| --- | --- |
| `history.json` | Text entries, HTML alternatives, image filenames, pins, timestamps |
| `images/*` | Captured images (`.png`, `.jpg`, `.gif`, `.webp`, `.bmp`) |

Files are written `0600`, directories `0700`. On startup Clipit tightens older files that were created with looser permissions. This is not encryption. Anyone who can run as your user can read the files. Other accounts on the machine cannot, if the permissions hold.

Ignore patterns are case-insensitive substrings, not regex or a guarantee that secrets will be recognized. They check plain text and raw HTML, not images, browser-rendered HTML, or existing history. **Clear history** retains pins and clears undo. **Purge all history** in Settings → Data also removes pins and stored images. It does not overwrite freed disk blocks, remove exports or backups, or clear the current system clipboard.

Export writes to `~/Documents/clipit-export-<unix-time>/` with owner-only permissions. Simultaneous exports get separate numbered folders. The folder appears only after the snapshot and all referenced images are written. A missing image or a mismatch with its Clipit filename stops the export. Treat that folder like the live history.

## How it works

A persistent data-control connection observes regular selection offers and optionally primary text on one seat. It discards initial offers after startup or resume. It requests plain text and HTML from the same offer under a shared 500 ms transfer deadline. If the event stream ends, polling waits for a reliable first sample from each selection independently. A timeout leaves the last reliable sample intact. If the first read after resume fails, Clipit may skip a new copy to keep private content out of history. Both paths require compositor support. Rapid changes and connection failures can lose samples.

A copy includes a private ownership MIME marker. Clipit looks for that marker in an independent regular selection offer before promoting the entry or closing the popup. Primary mirroring is best effort. Pending writes run in order, with the newest request replacing any still waiting. This verifies observed selection ownership, not whether another application will accept a paste. The watcher skips Clipit offers and retains a sticky hash guard.

Text entries are keyed by the plain-text hash; the HTML variant hangs off the same entry. Image entries key on the byte hash, which is also the payload filename. The stored format comes from a magic-byte sniff, not from the sending app's claim. History is newest-first, pins sorted to the top. Saves go through a temp file then rename, so a crash mid-write does not wipe the list.

## Development

```sh
just run          # build --release and run
just test         # cargo test
just check        # clippy -W clippy::pedantic
just build-debug
just build-release
```

Without just: `cargo test`, `cargo build --release`, `cargo run --release`.

Tests cover history logic: dedupe, pins, trim, prune, ignore, undo, owner-only file modes, and image path traversal.

First build clones `pop-os/libcosmic` and `pop-os/cosmic-settings-daemon` and compiles a large iced/wgpu tree. Expect minutes, not seconds.

## Translating

UI strings live in [i18n/en/clipit.ftl](i18n/en/clipit.ftl) using
[Fluent](https://projectfluent.org/) syntax. Clipit picks the language from
the desktop locale and falls back to English.

Shipped locales: en, ar, cs, de, el, es, fr, he, hi, hu, id, it, ja, ko,
nl, pl, pt-BR, ro, ru, sv, th, tr, uk, vi, zh-CN, zh-TW. Each covers every
message, including CLDR plural rules (one/few/many and friends), and a
test enforces that no locale drifts out of sync with the English set.

To add or fix a language, copy `i18n/en/clipit.ftl` into a new locale
folder, keep the message IDs, translate the values. A build test fails on
missing or extra message IDs, so nothing silently falls back. Note: the
shipped translations were drafted with AI assistance; corrections from
native speakers are welcome as ordinary pull requests.

## Limits

- No paste injection. Copy, then Ctrl+V. Wayland does not let one app type
  into another; faking that with `wtype`-style virtual keyboards breaks on
  focus changes and risks pasting into the wrong window. A clipboard
  manager that guesses where your keystrokes land is a liability, so
  Clipit does not try.
- Rich text is stored and re-served as-is; the popup preview shows plain
  text (or the HTML source) only. Rendering HTML in the list would mean
  shipping a browser.
- Animated GIFs render their first frame in the popup; full animation
  playback in the list is not implemented.
- Shipped translations are AI-drafted; they cover every message but have
  not all been reviewed by native speakers.

## License

[MIT](LICENSE).
