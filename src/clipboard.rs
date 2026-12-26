use cosmic::iced::futures::SinkExt;
use cosmic::iced::{Subscription, futures};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::Duration;

pub fn hash_text(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

fn hash_regular_text(text: &str, html: Option<&str>) -> u64 {
    let mut hasher = DefaultHasher::new();
    ("text", text, html).hash(&mut hasher);
    hasher.finish()
}

/// Image payload formats Clipit can capture, store, and re-serve.
/// The iced image widget decodes exactly these (png+jpeg come from
/// libcosmic, webp+bmp+gif from the local image dependency). Animated
/// GIFs render their first frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageFormat {
    Png,
    Jpeg,
    Webp,
    Bmp,
    Gif,
}

impl ImageFormat {
    pub fn mime(self) -> &'static str {
        match self {
            ImageFormat::Png => "image/png",
            ImageFormat::Jpeg => "image/jpeg",
            ImageFormat::Webp => "image/webp",
            ImageFormat::Bmp => "image/bmp",
            ImageFormat::Gif => "image/gif",
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            ImageFormat::Png => "png",
            ImageFormat::Jpeg => "jpg",
            ImageFormat::Webp => "webp",
            ImageFormat::Bmp => "bmp",
            ImageFormat::Gif => "gif",
        }
    }
}

/// Sniffs the actual image format from magic bytes. Clipboard peers can
/// mislabel offers, so stored bytes are trusted over announced MIME types.
pub fn sniff_format(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        Some(ImageFormat::Png)
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some(ImageFormat::Jpeg)
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && bytes[8..12] == *b"WEBP" {
        Some(ImageFormat::Webp)
    } else if bytes.starts_with(b"GIF8") {
        Some(ImageFormat::Gif)
    } else if bytes.starts_with(b"BM") {
        Some(ImageFormat::Bmp)
    } else {
        None
    }
}

/// Content read from the clipboard.
#[derive(Debug, Clone)]
pub enum Clip {
    Text { text: String, html: Option<String> },
    Image { bytes: Vec<u8>, format: ImageFormat },
}

fn read_clipboard(capture_images: bool) -> Option<Clip> {
    match crate::selection::read(false, capture_images)? {
        crate::selection::Payload::Text { text, html } => Some(Clip::Text { text, html }),
        crate::selection::Payload::Image(bytes) if !bytes.is_empty() => {
            let format = sniff_format(&bytes)?;
            Some(Clip::Image { bytes, format })
        }
        crate::selection::Payload::Image(_) => None,
    }
}

fn read_primary_text() -> Option<String> {
    match crate::selection::read(true, false)? {
        crate::selection::Payload::Text { text, .. } => Some(text),
        crate::selection::Payload::Image(_) => None,
    }
}

/// Wait until the regular offer is visible on an independent data-control
/// connection. Do not read a competing owner's clipboard to confirm ownership.
pub fn set_clipboard(content: &Clip) -> bool {
    use wl_clipboard_rs::copy::ClipboardType;
    static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let marker = format!(
        "application/x-clipit-owner-{}-{}",
        std::process::id(),
        SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    if copy_to(ClipboardType::Regular, content, &marker).is_err() {
        return false;
    }
    for _ in 0..8 {
        if crate::selection::owns(&marker) {
            let mirror = content.clone();
            std::thread::spawn(move || {
                let _ = copy_to(ClipboardType::Primary, &mirror, &marker);
            });
            return true;
        }
        std::thread::sleep(Duration::from_millis(12));
    }
    false
}
fn copy_to(
    clipboard: wl_clipboard_rs::copy::ClipboardType,
    content: &Clip,
    marker: &str,
) -> Result<(), wl_clipboard_rs::copy::Error> {
    use wl_clipboard_rs::copy::{MimeSource, MimeType, Options, Source};
    let mut options = Options::new();
    options.clipboard(clipboard);
    let source = |bytes: &[u8], mime_type| MimeSource {
        source: Source::Bytes(bytes.to_vec().into_boxed_slice()),
        mime_type,
    };
    let mut sources = vec![source(b"1", MimeType::Specific(marker.into()))];
    match content {
        Clip::Text { text, html } => {
            sources.push(source(text.as_bytes(), MimeType::Text));
            if let Some(h) = html {
                sources.push(source(h.as_bytes(), MimeType::Specific("text/html".into())));
            }
        }
        Clip::Image { bytes, format } => {
            sources.push(source(bytes, MimeType::Specific(format.mime().into())));
        }
    }
    options.copy_multi(sources)
}

/// Emits new clipboard content every time it changes, and (when enabled)
/// primary-selection text. The first read after startup establishes the
/// baseline and is not emitted: an empty startup state means the first copy
/// after launch is recorded, while an existing clipboard value is not
/// re-added to the restored history.
pub fn watch(
    poll_ms: u64,
    capture_images: bool,
    capture_primary: bool,
    epoch: u64,
) -> Subscription<(u64, Clip)> {
    Subscription::run_with(
        (poll_ms, capture_images, capture_primary, epoch),
        |params| {
            let (poll_ms, capture_images, capture_primary, epoch) = *params;
            cosmic::iced::stream::channel(
                4,
                move |mut output: futures::channel::mpsc::Sender<(u64, Clip)>| async move {
                    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
                    tokio::task::spawn_blocking(move || {
                        crate::selection::events(capture_primary, capture_images, &tx)
                    });
                    while let Some(payload) = rx.recv().await {
                        let clip = match payload {
                            crate::selection::Payload::Text { text, html } => {
                                Clip::Text { text, html }
                            }
                            crate::selection::Payload::Image(bytes) => {
                                let Some(format) = sniff_format(&bytes) else {
                                    continue;
                                };
                                Clip::Image { bytes, format }
                            }
                        };
                        if output.send((epoch, clip)).await.is_err() {
                            return;
                        }
                    }
                    // Data-control stream failed. Re-establish a polling baseline.
                    let mut ticker = tokio::time::interval(Duration::from_millis(poll_ms.max(100)));
                    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    // 0 means "no content on the clipboard".
                    let mut baseline_regular: u64 = 0;
                    let mut baseline_primary: u64 = 0;
                    let mut initialized = false;

                    loop {
                        ticker.tick().await;
                        let content =
                            tokio::task::spawn_blocking(move || read_clipboard(capture_images))
                                .await
                                .ok()
                                .flatten();
                        let primary = if capture_primary {
                            tokio::task::spawn_blocking(read_primary_text)
                                .await
                                .ok()
                                .flatten()
                        } else {
                            None
                        };
                        let current_regular = match &content {
                            Some(Clip::Text { text, html }) => {
                                hash_regular_text(text, html.as_deref())
                            }
                            Some(Clip::Image { bytes, .. }) => hash_bytes(bytes),
                            None => 0,
                        };
                        let current_primary = primary.as_deref().map_or(0, hash_text);
                        if !initialized {
                            initialized = true;
                            baseline_regular = current_regular;
                            baseline_primary = current_primary;
                            continue;
                        }
                        if current_regular != baseline_regular {
                            baseline_regular = current_regular;
                            if let Some(content) = content
                                && output.send((epoch, content)).await.is_err()
                            {
                                break;
                            }
                        }
                        if current_primary != baseline_primary {
                            baseline_primary = current_primary;
                            if let Some(text) = primary
                                && output
                                    .send((epoch, Clip::Text { text, html: None }))
                                    .await
                                    .is_err()
                            {
                                break;
                            }
                        }
                    }
                },
            )
        },
    )
}

pub(crate) fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniff_detects_all_supported_formats() {
        let png = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0];
        let jpeg = [0xff, 0xd8, 0xff, 0xe0, 0, 0];
        let mut webp = b"RIFF\x00\x00\x00\x00".to_vec();
        webp.extend_from_slice(b"WEBP");
        let bmp = b"BM\x00\x00".to_vec();
        let gif = b"GIF89a\x00\x00".to_vec();

        assert_eq!(sniff_format(&png), Some(ImageFormat::Png));
        assert_eq!(sniff_format(&jpeg), Some(ImageFormat::Jpeg));
        assert_eq!(sniff_format(&webp), Some(ImageFormat::Webp));
        assert_eq!(sniff_format(&bmp), Some(ImageFormat::Bmp));
        assert_eq!(sniff_format(&gif), Some(ImageFormat::Gif));
        assert_eq!(sniff_format(b"plain text"), None);
        assert_eq!(sniff_format(&[]), None);
    }

    #[test]
    fn formats_map_to_mime_and_ext() {
        for (format, mime, ext) in [
            (ImageFormat::Png, "image/png", "png"),
            (ImageFormat::Jpeg, "image/jpeg", "jpg"),
            (ImageFormat::Webp, "image/webp", "webp"),
            (ImageFormat::Bmp, "image/bmp", "bmp"),
            (ImageFormat::Gif, "image/gif", "gif"),
        ] {
            assert_eq!(format.mime(), mime);
            assert_eq!(format.ext(), ext);
        }
    }
}

#[cfg(test)]
mod integration {
    use super::*;
    use wl_clipboard_rs::copy::{ClipboardType, MimeSource, MimeType, Options, Source};
    // Never point this test at a session display. tests/headless creates a
    // fresh private socket and a headless compositor with no desktop peers.
    #[test]
    #[ignore = "run only through tests/headless"]
    fn disposable_wayland() {
        let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap();
        assert!(runtime.starts_with("/tmp/clipit-headless-"));
        assert_eq!(std::env::var("WAYLAND_DISPLAY").unwrap(), "wayland-1");
        assert!(std::path::Path::new(&runtime).join("fixture").exists());
        let put = |text: &str, primary: bool, secret: bool| {
            let mut options = Options::new();
            if primary {
                options.clipboard(ClipboardType::Primary);
            }
            let source = |v: &str, mime_type| MimeSource {
                source: Source::Bytes(v.as_bytes().into()),
                mime_type,
            };
            let mut all = vec![
                source(text, MimeType::Text),
                source(
                    &format!("<b>{text}</b>"),
                    MimeType::Specific("text/html".into()),
                ),
            ];
            if secret {
                all.push(source(
                    "secret",
                    MimeType::Specific("x-kde-passwordManagerHint".into()),
                ));
            }
            options.copy_multi(all).unwrap();
        };
        let pause = |n| std::thread::sleep(Duration::from_millis(n));
        let start = || {
            let (tx, rx) = tokio::sync::mpsc::channel(32);
            std::thread::spawn(move || crate::selection::events(true, true, &tx));
            pause(150);
            rx
        };
        put("dummy baseline", false, false);
        pause(100);
        let mut rx = start();
        assert!(rx.try_recv().is_err());
        put("dummy sensitive", false, true);
        pause(100);
        assert!(rx.try_recv().is_err());
        put("dummy regular", false, false);
        pause(150);
        assert!(
            matches!(rx.try_recv(),Ok(crate::selection::Payload::Text{text,html}) if text=="dummy regular"&&html.as_deref()==Some("<b>dummy regular</b>"))
        );
        put("dummy primary", true, false);
        pause(150);
        assert!(
            matches!(rx.try_recv(),Ok(crate::selection::Payload::Text{text,html:None}) if text=="dummy primary")
        );
        drop(rx);
        put("dummy paused", false, false);
        pause(150);
        let mut rx = start();
        assert!(rx.try_recv().is_err());
        assert!(set_clipboard(&Clip::Text {
            text: "dummy self".into(),
            html: None
        }));
        pause(100);
        assert!(rx.try_recv().is_err());
        let t = std::time::Instant::now();
        for i in 0..20 {
            put(&format!("dummy {i}"), false, false);
            pause(25);
        }
        pause(200);
        let mut seen = vec![];
        while let Ok(crate::selection::Payload::Text { text, html }) = rx.try_recv() {
            assert_eq!(html, Some(format!("<b>{text}</b>")));
            seen.push(text);
        }
        eprintln!(
            "burst {} of 20, 25 ms spacing, elapsed {:?}",
            seen.len(),
            t.elapsed()
        );
        assert_ne!(seen, [] as [std::string::String; 0]);
    }
}
