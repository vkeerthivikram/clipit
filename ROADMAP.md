# Clipit native verification

Local fixes are based on `68b0e1b`, eight commits after `a023c80`. No publication or merge to main.
“Unit” below means synthetic native Rust tests. “Live” means a disposable compositor or COSMIC session is still required.

| Priority | Change | Evidence and remaining checks |
|---|---|---|
| P0 | Sensitive MIME hint, same-offer HTML, transfer limits, stale events, expiry, private atomic history and image cleanup | Unit. Test live owner stalls, purge and resume below. A marker is voluntary. |
| P0 | Initial selection, navigation, scrolling by ID, ownership marker, failure and retry | Unit covers selection, navigation beyond the render cap, Escape, ignored captures and queue failure. Live confirmation of scroll, plain text, owner change and denied writes pending. |
| P1 | Compact rows, badges, swatches, exact match brackets, fuzzy search, filters, keyboard controls and local types | Unit covers combined query and matching line. Check keyboard reachability and screenshots live. Fuzzy-only hits may lack brackets. |
| P1 | Pause timers, indefinite pause, preview cover, clear recent, purge | Unit covers stale epochs and timed resume. Live panel indicator and exact timing pending. |
| P1 | Persistent ext/wlr event watch and independent primary offers. Polling fallback | Three local `tests/headless` runs on private Sway each received 20/20 numbered offers in order at 25 ms spacing. Each run also checked the final primary selection after four successive copies. Unit tests cover independent polling baselines, timeouts, stale capture settings and owners closing the pipe without sending data. Both paths require data control. No guarantee of every rapid or multi-seat copy. |
| P2 | Named, tagged, searchable snippets, Ctrl+N and Ctrl+E, ordered merge, draft editor and transformations | Unit covers persistence, failed create/edit/rename retries, same-name Undo conflicts, ordered merges at the 100,000-byte boundary, exact JSON numbers, URL decoding, command inertness and multiline URL rejection. Live editor and external browser confirmation pending. |
| P2 | Index cache, bounded rendering, storage usage, recent and large cleanup, optional image limits, 10k regression | Synthetic JSON benchmark below. Existing global TTL and count remain ceilings for all unpinned entries. Snapshot writes remain synchronous. No SQLite conversion. |
| P3 | Local OCR, QR, PNG/JPEG, half-size PNG, HEX palette and metadata | Unit and tests/images. Check file save path and editing in COSMIC. Requires optional local binaries for extraction. |
| P3 | Explicit queue and temporary text/image session | Unit tests cover late results, queue retries, export failures and collisions, regular expiry during temporary sessions, Clear retry, large-image cleanup and the 32 MB active image limit on Undo. Live manual paste and process restart pending. |
| P3 | Debian, RPM, Arch and binary archive, native CI, upgrade/uninstall, Flatpak notes | See packaging/README.md. CI workflow has not run on GitHub. Test installs on disposable per-distro systems before publishing. |
| P3 | AccessKit, native themes, 26 Fluent bundles, RTL alignment and isolation | Key parity and selected plural tests. Verify native-speaker wording, RTL layout, high contrast, scaling and assistive technology manually. Visible editor actions and entry types use Fluent. Query operators stay literal. |
| P3 | Legacy object/array loading, pins, HTML/images, corruption, cleanup, secondary writer and limits | Unit. Do not use a real history to test upgrades. |

## Reproduce the checks

Run from the project root with the system libraries in README. No app launch is part of the Rust tests.

```sh
cargo fmt --check
cargo check --locked
cargo test --locked
cargo clippy --locked --all-targets -- -W clippy::pedantic -D warnings
cargo build --release --locked
cargo test --release --locked scale_10k -- --ignored --nocapture
tests/images     # ImageMagick convert, DejaVu Sans, qrencode, tesseract + English, zbarimg
tests/headless   # Sway 1.10+, wlroots headless and pixman, Unix socket permission
```

Never run the entire ignored suite indiscriminately. The last script starts a separate Sway compositor with no nested desktop input or session bus. It exercises only clipboard helpers against dummy offers. It does not launch Clipit or validate the COSMIC panel. The burst check fails if any of the 20 numbered copies is missing, duplicated or out of order.

## Disposable COSMIC checks — unverified

1. Log in as a new test user in a fresh COSMIC Wayland session with no private material, sync, other clipboard managers or production accounts. Record `git rev-parse HEAD`, distro, panel and compositor versions. Back up nothing from a real profile. Install only this build under the test account with `just install-user`. Add Clipit once via COSMIC Settings → Panel → Applets. Confirm an existing unrelated Super+V mapping is unchanged. Use `clipit --toggle` when necessary.
2. Copy dummy A into a scratch editor, then pause capture. Copy dummy B, resume with B still selected and wait two fallback intervals. B must remain absent. Copy fresh C once. Expect exactly one C. Test each timer, restart while paused, toggle middle-click capture and repeat with a distinct primary selection. Verify stale events cannot cross resume. Confirm a sensitive fixture does not appear. Repeat with an owner that leaves its transfer pipe open and confirm later normal copies recover.
3. Copy two different multiline strings containing timeout on the second line, one rich text snippet, a URL, a hex color and a dummy screenshot. Open and search timeout. Enter must copy the highlighted first result, Down must move exactly once, Up must return. Manually paste into the scratch editor. Check Shift+Enter strips formatting. With enough entries to scroll, keep the selected ID stable while another test client copies. Check Escape clears first, returns focus to search and then closes. Tab to Pin and press Enter. The item should toggle its pin without copying. Start a draft copy, then open another draft before the first result arrives. Verify the newer editor stays open. Check Ctrl+P and Ctrl+Z.
4. In a disposable compositor fixture refusing regular data-control writes, select the second item. The popup and selection must remain and order must be unchanged. Restore regular writes and use Retry. Deny primary alone and verify successful regular copy still closes. Never infer success from visibility of the source row alone.
5. Ctrl+N, enter dummy name and tags, save and restart. Query is:snippet, edit and save again. Confirm trim and sorting preserve source rows. With Ctrl+M mark two rows out of order. Verify both merge separators and copy next twice, manually pressing Ctrl+V in the editor after each. Copied command strings must never run. Open only a deliberately chosen local test HTTP URL by pressing the browser button.
6. Expand a synthetic screenshot. Verify dimensions, size, HEX, text and QR results. Check edited OCR and converted files, including 0600 modes. Start OCR and then QR for the same image. Verify only the latest result opens the editor. Start temporary mode, copy unique dummy text and image, check export is unavailable and verify neither payload appears on disk. Wait for expiry and check regular history returns with no temporary Undo, editor or queue entries. Check a restart also discards temporary history.
7. Confirm an ordinary captured image exists under `${XDG_DATA_HOME:-$HOME/.local/share}/clipit/images`. Pin it, delete a second item, confirm purge, wait for cleanup and restart. Check pins, Undo, history.json and payload files. Export twice within a second and verify separate folders. Verify a missing referenced image reports export failure. Verify saved conversions and exports are independent. This test does not demonstrate secure erasure.
8. Repeat under both themes, Arabic and Hebrew, large fonts, keyboard-only and Orca. Check names, focus order, contrast, clipping and mixed-direction strings. Record opening latency over 30 toggles and idle/capture CPU and RSS with `pidstat -r -u -p "$(pgrep -n -x clipit)" 1 60`. Compare 20 numbered dummy offers at 25 ms spacing on each supported protocol. No physical popup, idle or capture timings have been measured here.

## Benchmark

The ignored test creates 10,000 synthetic text entries in a unique temporary directory, loads a private JSON snapshot and searches for an absent term including fuzzy matching. The debug run measured 322 ms save, 227 ms load, 130 ms cold search and 59 ms mean warm search over 20 runs. This is a synthetic workload on a shared cloud machine. No claim about interactive latency or multi-megabyte media follows from it.

With release optimizations on the same machine the JSON test measured 8.74 ms save, 21.31 ms load, 4.84 ms cold search and 1.93 ms warm search. This result does not justify the migration cost or a second persistent copy of clipboard data. A full snapshot on every capture can still be expensive on slower storage. Retest with representative synthetic entry sizes before considering SQLite. Preserve the old store and verify counts, IDs, pins, timestamps, HTML and image bytes before any future cutover.
