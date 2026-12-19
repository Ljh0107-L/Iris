//! Reading, writing and editing files. A change the user made after the model
//! read a file is never silently overwritten.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use image::ImageDecoder;
use tokio_util::sync::CancellationToken;

use crate::message::Image;
use crate::tools::ToolOutput;
use crate::util;

const DEFAULT_LINES: usize = 2000;
const MAX_LINE_CHARS: usize = 2000;
const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;
/// Raw image file size accepted from disk before downscaling.
const MAX_RAW_IMAGE_BYTES: u64 = 30 * 1024 * 1024;
/// Normalize once, before the tool result is recorded. 768 KiB is exactly 1 MiB
/// in base64, so twelve images fit the history budget without later transcoding.
const MAX_ENCODED_IMAGE_BYTES: usize = 768 * 1024;
/// Bound vision cost even for highly compressible images. Wide screenshots
/// can still use the full 1568px long edge for readable text.
const MAX_IMAGE_PIXELS: u32 = 1_500_000;
/// Combined binary cap per `view_image` call (8 MiB binary ≈ 10.7 MiB base64 < 12 MiB wire budget).
pub(crate) const MAX_TOTAL_IMAGE_BYTES: usize = 8 * 1024 * 1024;
/// Decoded image memory cap to guard against decompression bombs.
const MAX_DECODED_IMAGE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_DECODED_IMAGE_DIM: u32 = 20_000;
/// Longest-edge pixel cap aligned with multimodal vision sweet spot (1568px).
pub const MAX_IMAGE_SIDE: u32 = 1568;
pub const MAX_IMAGES_PER_CALL: usize = 8;

/// What the model has seen of each file in this process.
#[derive(Default)]
pub struct Seen {
    /// Hash of the content, for files the model saw completely or wrote.
    complete: Mutex<HashMap<PathBuf, u64>>,
}

impl Seen {
    fn get(&self, path: &Path) -> Option<u64> {
        util::lock(&self.complete).get(path).copied()
    }

    fn set(&self, path: &Path, content: &str) {
        util::lock(&self.complete).insert(path.to_path_buf(), hash(content));
    }
}

fn hash(content: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    content.hash(&mut hasher);
    hasher.finish()
}

fn load(path: &Path) -> Result<String, String> {
    let metadata =
        std::fs::metadata(path).map_err(|error| format!("{}: {error}", path.display()))?;
    if metadata.is_dir() {
        return Err(format!(
            "{} is a directory: list it with a shell command",
            path.display()
        ));
    }
    if !metadata.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if metadata.len() > MAX_FILE_BYTES {
        return Err(format!(
            "{} is too large ({} bytes): use shell commands to read parts of it",
            path.display(),
            metadata.len()
        ));
    }
    let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    if bytes.contains(&0) {
        return Err(format!("{} is a binary file", path.display()));
    }
    String::from_utf8(bytes).map_err(|_| format!("{} is not valid UTF-8", path.display()))
}

fn image_format(header: &[u8]) -> Option<image::ImageFormat> {
    if header.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(image::ImageFormat::Png)
    } else if header.starts_with(b"\xff\xd8\xff") {
        Some(image::ImageFormat::Jpeg)
    } else if header.starts_with(b"GIF87a") || header.starts_with(b"GIF89a") {
        Some(image::ImageFormat::Gif)
    } else if header.starts_with(b"RIFF") && header.get(8..12) == Some(b"WEBP") {
        Some(image::ImageFormat::WebP)
    } else {
        None
    }
}

fn format_bytes(size: usize) -> String {
    if size < 1024 {
        format!("{size} B")
    } else if size < 1024 * 1024 {
        format!("{} KB", (size + 512) / 1024)
    } else {
        format!("{:.1} MB", size as f64 / (1024.0 * 1024.0))
    }
}

/// Checks regular-file metadata BEFORE opening so FIFOs/named pipes/devices never block.
fn peek_image_format(path: &Path) -> Option<image::ImageFormat> {
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut header = [0u8; 16];
    let n = file.read(&mut header).ok()?;
    image_format(&header[..n])
}

fn encode_png(img: &image::DynamicImage) -> Result<Vec<u8>, String> {
    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Png)
        .map_err(|e| format!("failed to encode PNG: {e}"))?;
    Ok(buf.into_inner())
}

/// Composites any alpha channel onto a clean white background before JPEG encoding so
/// transparent plots/diagrams never turn black or expose uninitialized RGB beneath alpha.
fn composite_on_white(img: &image::DynamicImage) -> image::RgbImage {
    if !img.color().has_alpha() {
        return img.to_rgb8();
    }
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let mut rgb = image::RgbImage::new(w, h);
    for (dst, src) in rgb.pixels_mut().zip(rgba.pixels()) {
        let [r, g, b, alpha] = src.0;
        let a = u16::from(alpha);
        dst.0 = [r, g, b].map(|c| ((u16::from(c) * a + 255 * (255 - a) + 127) / 255) as u8);
    }
    rgb
}

fn encode_jpeg(rgb: &image::RgbImage, quality: u8) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, quality);
    encoder
        .encode_image(rgb)
        .map_err(|e| format!("failed to encode JPEG: {e}"))?;
    Ok(buf)
}

fn encode_resized(
    img: &image::DynamicImage,
    prefer_jpeg: bool,
) -> Result<(&'static str, Vec<u8>), String> {
    if !prefer_jpeg {
        let png = encode_png(img)?;
        if png.len() <= MAX_ENCODED_IMAGE_BYTES {
            return Ok(("image/png", png));
        }
    }
    let rgb = composite_on_white(img);
    let jpg = encode_jpeg(&rgb, 85)?;
    if jpg.len() <= MAX_ENCODED_IMAGE_BYTES {
        return Ok(("image/jpeg", jpg));
    }
    Ok(("image/jpeg", encode_jpeg(&rgb, 70)?))
}

fn check_image_size(size: u64, label: impl std::fmt::Display) -> Result<(), String> {
    if size > MAX_RAW_IMAGE_BYTES {
        return Err(format!(
            "{label} is too large ({}; raw image limit is 30 MB): resize or crop it first",
            format_bytes(size as usize)
        ));
    }
    Ok(())
}

/// Strictly decodes, validates (with decompression-bomb limits), applies EXIF orientation,
/// normalizes GIFs to PNG for cross-provider compatibility, and downscales oversized images.
pub fn decode_and_normalize_image(
    raw_bytes: &[u8],
    display_label: &str,
    max_side: u32,
) -> Result<(String, Image, usize), String> {
    check_image_size(raw_bytes.len() as u64, display_label)?;
    let format = image_format(raw_bytes).ok_or_else(|| {
        format!("{display_label} is not a supported image (PNG, JPEG, GIF, WebP)")
    })?;

    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(raw_bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DECODED_IMAGE_DIM);
    limits.max_image_height = Some(MAX_DECODED_IMAGE_DIM);
    limits.max_alloc = Some(MAX_DECODED_IMAGE_BYTES);
    reader.limits(limits);

    let mut decoder = reader
        .into_decoder()
        .map_err(|e| format!("{display_label} is not a valid readable image: {e}"))?;
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut decoded = image::DynamicImage::from_decoder(decoder)
        .map_err(|e| format!("{display_label} could not be decoded: {e}"))?;
    decoded.apply_orientation(orientation);

    let (ow, oh) = (decoded.width(), decoded.height());
    let is_gif = format == image::ImageFormat::Gif;
    let scale = (f64::from(MAX_IMAGE_PIXELS) / (f64::from(ow) * f64::from(oh)))
        .sqrt()
        .min(f64::from(max_side) / f64::from(ow.max(oh)));
    let oversized = scale < 1.0;
    // Gemini does not accept `image/gif` and OpenAI rejects animated GIFs.
    let needs_reencode = is_gif
        || orientation != image::metadata::Orientation::NoTransforms
        || oversized
        || raw_bytes.len() > MAX_ENCODED_IMAGE_BYTES;

    let (mut media_type, mut bytes) = if needs_reencode {
        if oversized {
            let scaled = |dim| ((f64::from(dim) * scale) as u32).max(1);
            decoded = decoded.resize_exact(
                scaled(ow),
                scaled(oh),
                image::imageops::FilterType::CatmullRom,
            );
        }
        let prefer_jpeg = format == image::ImageFormat::Jpeg && !decoded.color().has_alpha();
        let (mut media, mut encoded) = encode_resized(&decoded, prefer_jpeg)?;
        // Only noisy images that still exceed the budget at JPEG q70 lose more pixels.
        while encoded.len() > MAX_ENCODED_IMAGE_BYTES && decoded.width().max(decoded.height()) > 512
        {
            let side = (decoded.width().max(decoded.height()) * 3 / 4).max(512);
            decoded = decoded.resize(side, side, image::imageops::FilterType::CatmullRom);
            (media, encoded) = encode_resized(&decoded, true)?;
        }
        if encoded.len() > MAX_ENCODED_IMAGE_BYTES {
            return Err(format!(
                "{display_label} is still too large after resizing ({}; limit {})",
                format_bytes(encoded.len()),
                format_bytes(MAX_ENCODED_IMAGE_BYTES)
            ));
        }
        (media, Cow::Owned(encoded))
    } else {
        (format.to_mime_type(), Cow::Borrowed(raw_bytes))
    };

    // Every subsequent request replays these bytes. Compare once, before recording
    // the result, so retries and resumed conversations keep an identical prefix.
    if media_type == "image/png"
        && bytes.len() >= 128 * 1024
        && (!decoded.color().has_alpha()
            || decoded
                .as_rgba8()
                .is_some_and(|img| img.pixels().all(|p| p[3] == 255)))
        && let Ok(jpeg) = encode_jpeg(&decoded.to_rgb8(), 90)
        && jpeg.len() <= bytes.len() * 3 / 4
    {
        media_type = "image/jpeg";
        bytes = Cow::Owned(jpeg);
    }

    let (fw, fh) = (decoded.width(), decoded.height());
    let size = bytes.len();
    let mut notes = vec![media_type.to_string(), format!("{fw}×{fh}")];
    if is_gif {
        notes.push("first frame from GIF".into());
    }
    if (fw, fh) != (ow, oh) {
        notes.push(format!("resized from {ow}×{oh}"));
    }
    notes.push(format_bytes(size));
    let summary = format!("Image: {display_label} ({})", notes.join(", "));
    let image = Image {
        media_type: media_type.to_string(),
        data: util::base64(&bytes),
        label: Some(display_label.to_string()),
    };
    Ok((summary, image, size))
}

fn load_image_file(path: &Path, display_label: &str) -> Result<(String, Image, usize), String> {
    let metadata =
        std::fs::metadata(path).map_err(|error| format!("{}: {error}", path.display()))?;
    if metadata.is_dir() {
        return Err(format!("{} is a directory, not an image", path.display()));
    }
    if !metadata.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    check_image_size(metadata.len(), path.display())?;
    let raw_bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    decode_and_normalize_image(&raw_bytes, display_label, MAX_IMAGE_SIDE)
}

/// Reads a text file, or visually returns a PNG/JPEG/GIF/WebP image when the
/// target file is a supported raster image.
pub fn read_or_image(
    seen: &Seen,
    path: &Path,
    display_label: &str,
    offset: Option<usize>,
    limit: Option<usize>,
    max_chars: usize,
    allow_images: bool,
) -> ToolOutput {
    if peek_image_format(path).is_some() {
        if offset.is_some() || limit.is_some() {
            return ToolOutput::error("offset and limit apply to text, not images");
        }
        if !allow_images {
            return ToolOutput::error(format!(
                "{}: the current model does not support images",
                path.display()
            ));
        }
        return match load_image_file(path, display_label) {
            Ok((summary, image, _)) => ToolOutput::with_images(summary, vec![image]),
            Err(error) => ToolOutput::error(error),
        };
    }
    read(seen, path, offset, limit, max_chars).into()
}

/// Loads one or more local image files (PNG, JPEG, GIF, WebP) for visual inspection.
pub fn view_images(
    cwd: &Path,
    requested: &[String],
    allow_images: bool,
    stop: Option<&CancellationToken>,
) -> ToolOutput {
    if !allow_images {
        return ToolOutput::error("the current model does not support images");
    }
    let mut unique = Vec::new();
    let mut seen_paths = HashSet::new();
    for raw_path in requested {
        if raw_path.trim().is_empty() {
            continue;
        }
        let resolved = cwd.join(raw_path);
        if seen_paths.insert(resolved.clone()) {
            unique.push((raw_path, resolved));
        }
    }
    if unique.is_empty() {
        return ToolOutput::error("provide `path` or a non-empty `paths` array");
    }
    if unique.len() > MAX_IMAGES_PER_CALL {
        return ToolOutput::error(format!(
            "view at most {MAX_IMAGES_PER_CALL} images per call (got {})",
            unique.len()
        ));
    }
    let mut lines = Vec::new();
    let mut images = Vec::new();
    let mut total_bytes = 0;
    for (raw_path, resolved) in unique {
        if stop.is_some_and(CancellationToken::is_cancelled) {
            return ToolOutput::error(crate::tools::NOT_RUN);
        }
        match load_image_file(&resolved, raw_path) {
            Ok((summary, image, size)) => {
                if total_bytes + size > MAX_TOTAL_IMAGE_BYTES {
                    lines.push(format!(
                        "Error ({raw_path}): combined image batch exceeds 8 MB limit"
                    ));
                    continue;
                }
                total_bytes += size;
                lines.push(summary);
                images.push(image);
            }
            Err(error) => lines.push(format!("Error ({raw_path}): {error}")),
        }
    }
    if images.is_empty() {
        ToolOutput::error(lines.join("\n"))
    } else {
        ToolOutput::with_images(lines.join("\n"), images)
    }
}

pub fn read(
    seen: &Seen,
    path: &Path,
    offset: Option<usize>,
    limit: Option<usize>,
    max_chars: usize,
) -> Result<String, String> {
    let content = load(path)?;
    if content.is_empty() {
        seen.set(path, &content);
        return Ok("(the file is empty)".into());
    }
    let total = content.lines().count();
    let first = offset.unwrap_or(1).max(1);
    if first > total {
        return Err(format!("offset {first} is past the end: {total} lines"));
    }
    let limit = limit.unwrap_or(DEFAULT_LINES).max(1);
    let mut out = String::new();
    let mut used = 0;
    let mut shown = 0;
    let mut cut_lines = false;
    for (index, line) in content.lines().enumerate().skip(first - 1).take(limit) {
        let mut text: String = line.chars().take(MAX_LINE_CHARS).collect();
        if text.len() < line.len() {
            text.push_str(" [line cut]");
            cut_lines = true;
        }
        let numbered = format!("{:>6}\t{text}\n", index + 1);
        let length = numbered.chars().count();
        if used + length > max_chars && shown > 0 {
            break;
        }
        used += length;
        shown += 1;
        out.push_str(&numbered);
    }
    let last = first + shown - 1;
    if first == 1 && last == total && !cut_lines {
        seen.set(path, &content);
    }
    if last < total {
        out.push_str(&format!(
            "[showing lines {first}-{last} of {total}; continue with offset={}]\n",
            last + 1
        ));
    }
    Ok(out)
}

pub fn write(
    seen: &Seen,
    path: &Path,
    content: &str,
    mode: Option<&str>,
) -> Result<String, String> {
    let existed = path.exists();
    match (mode, existed) {
        (Some("create"), true) => {
            return Err(format!(
                "{} already exists; create will not overwrite it",
                path.display()
            ));
        }
        (Some("replace"), false) => {
            return Err(format!(
                "{} does not exist; replace will not create it",
                path.display()
            ));
        }
        _ => {}
    }
    if existed {
        let current = load(path)?;
        match seen.get(path) {
            Some(known) if known == hash(&current) => {}
            Some(_) => {
                return Err(format!(
                    "{} changed after you read it: read it again before overwriting it",
                    path.display()
                ));
            }
            None => {
                return Err(format!(
                    "{} already exists: read all of it first, or change it with edit_file",
                    path.display()
                ));
            }
        }
    } else if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(!existed)
        .truncate(existed)
        .open(path)
        .and_then(|mut file| file.write_all(content.as_bytes()))
        .map_err(|error| format!("{}: {error}", path.display()))?;
    seen.set(path, content);
    let verb = if existed { "Overwrote" } else { "Created" };
    Ok(format!(
        "{verb} {} ({} lines).",
        path.display(),
        content.lines().count()
    ))
}

pub fn edit(
    seen: &Seen,
    path: &Path,
    old: &str,
    new: &str,
    replace_all: bool,
    expected_matches: Option<u64>,
) -> Result<String, String> {
    if old.is_empty() {
        return Err("old_string is empty: use write_file to create a file".into());
    }
    if old == new {
        return Err("old_string and new_string are the same".into());
    }
    let current = load(path)?;
    let count = current.matches(old).count();
    if let Some(expected) = expected_matches
        && count as u64 != expected
    {
        return Err(format!(
            "expected {expected} matches, found {count}; no changes made"
        ));
    }
    if count == 0 {
        let squash = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        let hint = if squash(&current).contains(&squash(old)) {
            " The text is there with different whitespace or indentation: copy it exactly."
        } else {
            " Read the file again and copy the text exactly."
        };
        return Err(format!(
            "old_string was not found in {}.{hint}",
            path.display()
        ));
    }
    if count > 1 && !replace_all {
        return Err(format!(
            "old_string appears {count} times in {}: add surrounding lines to make it unique, or set replace_all",
            path.display()
        ));
    }
    let changed = current.replace(old, new);
    std::fs::write(path, &changed).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut message = format!(
        "Edited {} ({count} replacement{}).",
        path.display(),
        if count == 1 { "" } else { "s" }
    );
    match seen.get(path) {
        Some(known) if known == hash(&current) => seen.set(path, &changed),
        // The model has not seen the rest, so it still may not overwrite it.
        Some(_) => message.push_str(
            " Note: the file had other changes since you read it; read it again before relying on its contents.",
        ),
        None => {}
    }
    Ok(message)
}
