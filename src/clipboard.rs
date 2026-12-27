use crate::selection::Payload;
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

/// Re-check disk images as well as incoming offers. A valid header alone
/// does not mean a stored payload is still readable.
pub(crate) fn checked_image(bytes: Vec<u8>) -> Option<Clip> {
    let format = sniff_format(&bytes)?;
    crate::picture::decode(&bytes)?;
    Some(Clip::Image { bytes, format })
}

fn into_clip(payload: Payload) -> Option<Clip> {
    match payload {
        Payload::Empty => None,
        Payload::Text { text, html } => Some(Clip::Text { text, html }),
        Payload::Image(bytes) => checked_image(bytes),
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Baseline {
    #[default]
    Pending,
    Empty,
    Content(u64),
}

impl Baseline {
    /// Preserve the last confirmed state on a failed transfer. After resume
    /// the first successful sample may still contain a private selection.
    fn observe(&mut self, sample: Option<Payload>) -> Option<Clip> {
        let sample = sample?;
        // An owner can close the transfer without writing anything. Only a
        // confirmed empty selection or excluded offer resets the baseline.
        let hash = match &sample {
            Payload::Empty => {
                *self = Self::Empty;
                return None;
            }
            Payload::Text { text, html } => {
                if text.is_empty() || html.as_deref() == Some("") {
                    return None;
                }
                hash_regular_text(text, html.as_deref())
            }
            Payload::Image(bytes) => hash_bytes(bytes),
        };
        let next = Self::Content(hash);
        if *self == next {
            return None; // Avoid decoding an unchanged image on every poll.
        }
        let clip = into_clip(sample)?;
        let changed = *self != Self::Pending;
        *self = next;
        changed.then_some(clip)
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
    if copy_to(ClipboardType::Regular, content, &marker).is_err() || !wait_for_owner(&marker, false)
    {
        return false;
    }
    mirror_primary(content, marker);
    true
}

fn wait_for_owner(marker: &str, primary: bool) -> bool {
    for _ in 0..8 {
        if crate::selection::owns(marker, primary) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(12));
    }
    false
}

/// Serialize primary writes without making regular copy success wait on
/// middle-click support. Keep only the newest pending job if the owner stalls.
fn mirror_primary(content: &Clip, marker: String) {
    use std::sync::{LazyLock, Mutex};
    use std::thread;
    use wl_clipboard_rs::copy::ClipboardType;

    static PENDING: Mutex<Option<(Clip, String)>> = Mutex::new(None);
    static WORKER: LazyLock<Option<thread::JoinHandle<()>>> = LazyLock::new(|| {
        thread::Builder::new()
            .name("clipit-primary".into())
            .spawn(|| {
                loop {
                    let request = PENDING
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take();
                    let Some((clip, marker)) = request else {
                        thread::park();
                        continue;
                    };
                    if crate::selection::owns(&marker, false)
                        && copy_to(ClipboardType::Primary, &clip, &marker).is_ok()
                    {
                        // copy_multi returns on preparation. Let this offer reach
                        // the compositor before starting the next mirror.
                        wait_for_owner(&marker, true);
                    }
                }
            })
            .ok()
    });
    if let Some(worker) = WORKER.as_ref() {
        *PENDING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((content.clone(), marker));
        worker.thread().unpark();
    }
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
/// primary-selection text. Each target's first reliable sample establishes
/// its own baseline. An existing selection on startup or resume stays out of
/// history, while the first copy after an empty selection is captured.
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
                        let clip = if matches!(payload, Payload::Image(_)) {
                            tokio::task::spawn_blocking(move || into_clip(payload))
                                .await
                                .ok()
                                .flatten()
                        } else {
                            into_clip(payload)
                        };
                        if let Some(clip) = clip
                            && output.send((epoch, clip)).await.is_err()
                        {
                            return;
                        }
                    }
                    // Data-control stream failed. Re-establish a polling baseline.
                    let mut ticker = tokio::time::interval(Duration::from_millis(poll_ms.max(100)));
                    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    let mut regular = Baseline::default();
                    let mut primary = Baseline::default();

                    loop {
                        ticker.tick().await;
                        for (is_primary, baseline) in [(false, &mut regular), (true, &mut primary)]
                        {
                            if is_primary && !capture_primary {
                                continue;
                            }
                            let mut state = *baseline;
                            let Ok((next, clip)) = tokio::task::spawn_blocking(move || {
                                let sample = crate::selection::read(
                                    is_primary,
                                    !is_primary && capture_images,
                                );
                                let clip = state.observe(sample);
                                (state, clip)
                            })
                            .await
                            else {
                                continue;
                            };
                            *baseline = next;
                            if let Some(clip) = clip
                                && output.send((epoch, clip)).await.is_err()
                            {
                                return;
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

    fn image_bytes(format: image::ImageFormat, color: u8, width: u32) -> Vec<u8> {
        let img = image::RgbImage::from_pixel(width, 1, image::Rgb([color, 0, 0]));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    #[test]
    fn capture_requires_a_decodable_image_within_limits() {
        for (wire, expected) in [
            (image::ImageFormat::Png, ImageFormat::Png),
            (image::ImageFormat::Jpeg, ImageFormat::Jpeg),
            (image::ImageFormat::WebP, ImageFormat::Webp),
            (image::ImageFormat::Bmp, ImageFormat::Bmp),
            (image::ImageFormat::Gif, ImageFormat::Gif),
        ] {
            let bytes = image_bytes(wire, 7, 2);
            let truncated = bytes[..12].to_vec();
            assert_eq!(sniff_format(&truncated), Some(expected));
            assert!(into_clip(Payload::Image(truncated)).is_none());
            assert!(matches!(
                into_clip(Payload::Image(bytes.clone())),
                Some(Clip::Image { format, bytes: captured }) if format == expected && captured == bytes
            ));
        }
        let too_wide = image_bytes(image::ImageFormat::Png, 7, 8193);
        assert!(into_clip(Payload::Image(too_wide)).is_none());
    }

    fn sample(text: &str) -> Payload {
        Payload::Text {
            text: text.into(),
            html: None,
        }
    }

    #[test]
    fn polling_skips_private_text_after_initial_and_later_read_failures() {
        let mut baseline = Baseline::default();
        for input in [None, None, Some(sample("B")), None, Some(sample("B"))] {
            assert!(baseline.observe(input).is_none());
        }
        assert!(matches!(
            baseline.observe(Some(sample("C"))),
            Some(Clip::Text { text, .. }) if text == "C"
        ));
        assert!(baseline.observe(Some(sample("C"))).is_none());
    }

    #[test]
    fn polling_requires_nonempty_transfers_before_comparing_text() {
        let rich = || Payload::Text {
            text: "private".into(),
            html: Some("<b>private</b>".into()),
        };
        for failed in [
            sample(""),
            Payload::Text {
                text: "private".into(),
                html: Some(String::new()),
            },
        ] {
            let mut baseline = Baseline::default();
            assert!(baseline.observe(Some(failed)).is_none());
            assert!(baseline.observe(Some(rich())).is_none());
            assert!(baseline.observe(Some(sample("fresh"))).is_some());
        }
    }

    #[test]
    fn polling_does_not_count_a_broken_image_transfer_as_a_clear() {
        let mut baseline = Baseline::default();
        let private = || Payload::Image(image_bytes(image::ImageFormat::Gif, 0, 2));
        for input in [
            Payload::Image(vec![]),
            Payload::Image(b"GIF89a truncated".to_vec()),
            private(),
            Payload::Image(vec![0]),
            Payload::Image(b"GIF89a truncated".to_vec()),
            private(),
        ] {
            assert!(baseline.observe(Some(input)).is_none());
        }
        assert!(
            baseline
                .observe(Some(Payload::Image(image_bytes(
                    image::ImageFormat::Gif,
                    255,
                    2
                ))))
                .is_some()
        );
    }

    #[test]
    fn polling_keeps_independent_empty_and_unavailable_baselines() {
        let mut regular = Baseline::default();
        let mut primary = Baseline::default();
        assert!(regular.observe(Some(Payload::Empty)).is_none());
        assert!(primary.observe(None).is_none());
        assert!(regular.observe(Some(sample("first"))).is_some());
        assert!(primary.observe(Some(sample("private"))).is_none());
        assert!(primary.observe(Some(sample("fresh"))).is_some());
        assert!(regular.observe(Some(Payload::Empty)).is_none());
        assert!(regular.observe(Some(sample("first"))).is_some());
    }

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
    use wl_clipboard_rs::paste::{self, Seat};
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
        for i in 0..4 {
            assert!(set_clipboard(&Clip::Text {
                text: format!("dummy self {i}"),
                html: None
            }));
        }
        let marker = paste::get_mime_types(paste::ClipboardType::Regular, Seat::Unspecified)
            .unwrap()
            .into_iter()
            .find(|mime| mime.starts_with("application/x-clipit-owner-"))
            .unwrap();
        assert!(wait_for_owner(&marker, true));
        pause(100);
        assert!(
            crate::selection::owns(&marker, true),
            "older mirror overtook latest copy"
        );
        assert!(rx.try_recv().is_err());
        let t = std::time::Instant::now();
        let expected: Vec<_> = (0..20).map(|i| format!("dummy {i}")).collect();
        for text in &expected {
            put(text, false, false);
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
        assert_eq!(
            seen, expected,
            "missing, duplicated or reordered clipboard offers"
        );
    }
}
