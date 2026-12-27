//! Explicit image operations. Never pass clipboard text through a shell.
use crate::history::{MAX_ENTRY_BYTES, MAX_IMAGE_BYTES, ensure_private_dir, write_private};
use image::{DynamicImage, GenericImageView, ImageFormat, ImageReader};
use std::io::{Cursor, Read};

pub(crate) fn decode(bytes: &[u8]) -> Option<DynamicImage> {
    if bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(96 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().ok()
}
fn palette(img: &DynamicImage) -> String {
    let mut counts = std::collections::BTreeMap::new();
    // Sample at most 16,384 original pixels. Rotate the offset within each
    // block to avoid always hitting the same stripe in a repeating pattern.
    let total = img.width() * img.height();
    let span = total.div_ceil(128 * 128).max(1);
    for block in 0..total.div_ceil(span) {
        let start = block * span;
        let index = start + block % span.min(total - start);
        let [r, g, b, a] = img.get_pixel(index % img.width(), index / img.width()).0;
        if a < 128 {
            continue;
        }
        *counts.entry((r, g, b)).or_insert(0usize) += 1;
    }
    let mut colors: Vec<_> = counts.into_iter().collect();
    colors.sort_by_key(|x| std::cmp::Reverse(x.1));
    colors
        .iter()
        .take(5)
        .map(|((r, g, b), _)| format!("#{r:02X}{g:02X}{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}
fn encode(img: &DynamicImage, jpg: bool) -> Option<Vec<u8>> {
    let mut out = Cursor::new(Vec::new());
    if jpg {
        DynamicImage::ImageRgb8(img.to_rgb8())
            .write_to(&mut out, ImageFormat::Jpeg)
            .ok()?;
    } else {
        img.write_to(&mut out, ImageFormat::Png).ok()?;
    }
    Some(out.into_inner())
}
async fn extract(png: Vec<u8>, qr: bool) -> Option<String> {
    use std::process::Stdio;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut cmd = tokio::process::Command::new(if qr { "zbarimg" } else { "tesseract" });
    if qr {
        cmd.args([
            "--quiet",
            "--raw",
            "--nodbus",
            "-Sdisable",
            "-Sqrcode.enable",
            "-",
        ]);
    } else {
        cmd.args(["stdin", "stdout"]);
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let mut stdout = child.stdout.take()?.take(MAX_ENTRY_BYTES as u64 + 1);
    let mut buf = Vec::new();
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        stdin.write_all(&png).await.ok()?;
        drop(stdin);
        stdout.read_to_end(&mut buf).await.ok()?;
        if buf.len() > MAX_ENTRY_BYTES || !child.wait().await.ok()?.success() {
            return None;
        }
        String::from_utf8(buf).ok().filter(|t| !t.trim().is_empty())
    })
    .await
    .ok()?
}
pub async fn run(path: std::path::PathBuf, action: &'static str) -> Option<String> {
    let (img, len) = tokio::task::spawn_blocking(move || {
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .ok()?
            .take(MAX_IMAGE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        Some((decode(&bytes)?, bytes.len()))
    })
    .await
    .ok()??;
    match action {
        "OCR" | "QR" => extract(encode(&img, false)?, action == "QR").await,
        "HEX" => Some(format!(
            "{} × {} · {} B\n{}",
            img.width(),
            img.height(),
            len,
            palette(&img)
        )),
        "PNG" | "JPEG" | "½ PNG" => {
            let img = if action == "½ PNG" {
                img.thumbnail((img.width() / 2).max(1), (img.height() / 2).max(1))
            } else {
                img
            };
            let jpg = action == "JPEG";
            let dir = crate::history::data_dir().join("saved");
            ensure_private_dir(&dir).ok()?;
            let path = dir.join(format!(
                "{}.{}",
                chrono::Utc::now().timestamp_nanos_opt()?,
                if jpg { "jpg" } else { "png" }
            ));
            write_private(&path, &encode(&img, jpg)?).ok()?;
            Some(path.display().to_string())
        }
        _ => None,
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_samples_actual_visible_colors_without_blending() {
        let stripes = image::RgbaImage::from_fn(256, 128, |x, _| match x % 2 {
            0 => image::Rgba([255, 0, 0, 255]),
            _ => image::Rgba([0, 0, 255, 255]),
        });
        assert_eq!(
            palette(&DynamicImage::ImageRgba8(stripes)),
            "#0000FF #FF0000"
        );
        let mut img = image::RgbaImage::from_pixel(3, 2, image::Rgba([4, 5, 6, 0]));
        img.put_pixel(1, 1, image::Rgba([1, 2, 3, 255]));
        assert_eq!(palette(&DynamicImage::ImageRgba8(img)), "#010203");
    }

    #[test]
    fn synthetic_image() {
        let img =
            DynamicImage::ImageRgb8(image::RgbImage::from_pixel(8, 6, image::Rgb([255, 0, 0])));
        assert_eq!(palette(&img), "#FF0000");
        for jpg in [true, false] {
            assert_eq!(decode(&encode(&img, jpg).unwrap()).unwrap().height(), 6);
        }
        assert!(decode(b"bad").is_none());
    }

    #[tokio::test]
    #[ignore = "run with tests/images and optional offline tools"]
    async fn offline_helpers() {
        let dir = std::path::PathBuf::from(std::env::var_os("CLIPIT_DUMMY_FIXTURES").unwrap());
        for (file, action, expected) in [
            ("ocr.png", "OCR", "DUMMY 42"),
            ("qr.png", "QR", "dummy QR 42"),
        ] {
            let text = run(dir.join(file), action).await.unwrap();
            assert_eq!(text.trim(), expected);
        }
    }
}
