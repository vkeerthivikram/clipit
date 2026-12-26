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

/// Places text or image bytes on the regular clipboard, and mirrors them
/// onto the primary selection so middle-click paste uses the same content.
/// The copy helper serves the selection in a detached child, so the content
/// survives this process exiting. Rich text entries offer both text/plain
/// and text/html.
pub fn set_clipboard(content: &Clip) -> bool {
    use wl_clipboard_rs::copy::ClipboardType;

    if let Err(why) = copy_to(ClipboardType::Regular, content) {
        eprintln!("clipit: cannot set clipboard: {why}");
        return false;
    }
    let mirror = content.clone();
    std::thread::spawn(move || {
        if let Err(why) = copy_to(ClipboardType::Primary, &mirror) {
            eprintln!("clipit: cannot set primary selection: {why}");
        }
    });
    true
}

fn copy_to(
    clipboard: wl_clipboard_rs::copy::ClipboardType,
    content: &Clip,
) -> Result<(), wl_clipboard_rs::copy::Error> {
    use wl_clipboard_rs::copy::{MimeSource, MimeType, Options, Source};

    let mut options = Options::new();
    options.clipboard(clipboard);
    match content {
        Clip::Text { text, html } => match html {
            Some(html) => options.copy_multi(vec![
                MimeSource {
                    source: Source::Bytes(text.clone().into_bytes().into_boxed_slice()),
                    mime_type: MimeType::Text,
                },
                MimeSource {
                    source: Source::Bytes(html.clone().into_bytes().into_boxed_slice()),
                    mime_type: MimeType::Specific("text/html".to_string()),
                },
            ]),
            None => options.copy(
                Source::Bytes(text.clone().into_bytes().into_boxed_slice()),
                MimeType::Text,
            ),
        },
        Clip::Image { bytes, format } => options.copy(
            Source::Bytes(bytes.clone().into_boxed_slice()),
            MimeType::Specific(format.mime().to_string()),
        ),
    }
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
                            baseline_primary = current_primary;
                            if let Some(content) = content
                                && output.send((epoch, content)).await.is_err()
                            {
                                break;
                            }
                            continue;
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
