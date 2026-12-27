# Architecture and config schema

## One binary, two modes

- `src/main.rs` — entrypoint. `clipit --toggle` is a thin D-Bus client that
  pokes the running applet; without the flag it runs as a libcosmic panel
  applet.

## Module map

- `src/clipboard.rs` — Wayland selection events and polling fallback (`wl-clipboard-rs`),
  image format sniffing, clipboard writes (regular + primary selection).
- `src/history.rs` — storage model, content-hash IDs and dedupe,
  private-permission file helpers. Deliberately free of i18n and cosmic
  dependencies.
- `src/app.rs` — app state, subscriptions, result selection, cosmic-config
  settings, D-Bus `Toggle` service and Super+V shortcut registration.
- `src/app/update.rs` — message handlers, capture sessions, expiry and copy acknowledgments.
- `src/app/view.rs` — localized popup, editor, history rows and settings.
- `src/app/export.rs` — validates image payloads and publishes completed private exports using an atomic rename.
- `src/selection.rs` — same-offer transfers and ownership checks.
- `src/actions.rs`, `src/search.rs`, `src/picture.rs` — local transformations, query handling and explicit image actions.
- `src/i18n.rs` — fluent loader plus the `fl!` macro.

## Config and schema

- `Config` in `src/app.rs` carries `#[version = 4]` (cosmic_config). Bump
  the version whenever its fields change; older configs on disk merge
  missing fields from `Default`.
- `history::Entry` must stay backward compatible: new fields need
  `#[serde(default)]`, and existing `history.json` files must keep loading.
