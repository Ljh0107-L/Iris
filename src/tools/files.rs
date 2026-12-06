//! Reading, writing and editing files. A change the user made after the model
//! read a file is never silently overwritten.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Read;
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
/// Images already under both `MAX_IMAGE_SIDE` and this byte limit pass through untouched.
const PASSTHROUGH_IMAGE_BYTES: usize = 1024 * 1024;
/// PNGs above this threshold without alpha are compressed as JPEG q85 after resizing.
const PNG_KEEP_BYTES: usize = 512 * 1024;
/// Target encoded size per image sent to models / stored in history.
const MAX_ENCODED_IMAGE_BYTES: usize = 3_500_000;
/// Hard ceiling per encoded image after fallback compression.
const MAX_HARD_IMAGE_BYTES: usize = 5 * 1024 * 1024;
/// Combined binary cap per `view_image` call (8 MiB binary ≈ 10.7 MiB base64 < 12 MiB wire budget).
const MAX_TOTAL_IMAGE_BYTES: u64 = 8 * 1024 * 1024;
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
        self.complete
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(path)
            .copied()
    }

    fn set(&self, path: &Path, content: &str) {
        self.complete
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(path.to_path_buf(), hash(content));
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

fn image_media_type(header: &[u8]) -> Option<(&'static str, image::ImageFormat)> {
    if header.len() >= 8 && &header[..8] == b"\x89PNG\r\n\x1a\n" {
        Some(("image/png", image::ImageFormat::Png))
    } else if header.len() >= 3 && header[0] == 0xFF && header[1] == 0xD8 && header[2] == 0xFF {
        Some(("image/jpeg", image::ImageFormat::Jpeg))
    } else if header.len() >= 6 && (&header[..6] == b"GIF87a" || &header[..6] == b"GIF89a") {
        Some(("image/gif", image::ImageFormat::Gif))
    } else if header.len() >= 12 && &header[..4] == b"RIFF" && &header[8..12] == b"WEBP" {
        Some(("image/webp", image::ImageFormat::WebP))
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
fn peek_image_media_type(path: &Path) -> Option<&'static str> {
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut header = [0u8; 16];
    let n = file.read(&mut header).ok()?;
    image_media_type(&header[..n]).map(|(media, _)| media)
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
        let a = u16::from(src[3]);
        let inv = 255 - a;
        dst[0] = ((u16::from(src[0]) * a + 255 * inv + 127) / 255) as u8;
        dst[1] = ((u16::from(src[1]) * a + 255 * inv + 127) / 255) as u8;
        dst[2] = ((u16::from(src[2]) * a + 255 * inv + 127) / 255) as u8;
    }
    rgb
}

fn encode_jpeg(img: &image::DynamicImage, quality: u8) -> Result<Vec<u8>, String> {
    let rgb = composite_on_white(img);
    let mut buf = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, quality);
    encoder
        .encode_image(&rgb)
        .map_err(|e| format!("failed to encode JPEG: {e}"))?;
    Ok(buf)
}

fn encode_resized(
    img: &image::DynamicImage,
    prefer_jpeg: bool,
) -> Result<(&'static str, Vec<u8>), String> {
    if !prefer_jpeg {
        let png = encode_png(img)?;
        let png_limit = if img.color().has_alpha() {
            MAX_ENCODED_IMAGE_BYTES
        } else {
            PNG_KEEP_BYTES
        };
        if png.len() <= png_limit {
            return Ok(("image/png", png));
        }
    }
    let jpg = encode_jpeg(img, 85)?;
    if jpg.len() <= MAX_ENCODED_IMAGE_BYTES {
        return Ok(("image/jpeg", jpg));
    }
    let smaller = encode_jpeg(img, 70)?;
    Ok(("image/jpeg", smaller))
}

/// Strictly decodes, validates (with decompression-bomb limits), applies EXIF orientation,
/// normalizes GIFs to PNG for cross-provider compatibility, and downscales oversized images.
pub fn decode_and_normalize_image(
    raw_bytes: &[u8],
    display_label: &str,
    max_side: u32,
) -> Result<(String, Image, usize), String> {
    if raw_bytes.len() as u64 > MAX_RAW_IMAGE_BYTES {
        return Err(format!(
            "{display_label} is too large ({}; raw image limit is 30 MB): resize or crop it first",
            format_bytes(raw_bytes.len())
        ));
    }
    let (orig_media, format) = image_media_type(raw_bytes).ok_or_else(|| {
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
    let is_gif = orig_media == "image/gif";
    // Gemini does not accept `image/gif` and OpenAI rejects animated GIFs, so GIFs always
    // normalize to a clean still PNG frame; upright compact PNG/JPEG/WebP pass through losslessly.
    let needs_reencode = is_gif
        || orientation != image::metadata::Orientation::NoTransforms
        || ow > max_side
        || oh > max_side
        || raw_bytes.len() > PASSTHROUGH_IMAGE_BYTES;

    let (media_type, bytes, (fw, fh), resized_from) = if !needs_reencode {
        (orig_media, raw_bytes.to_vec(), (ow, oh), None)
    } else {
        let mut current = if ow > max_side || oh > max_side {
            decoded.resize(max_side, max_side, image::imageops::FilterType::CatmullRom)
        } else {
            decoded
        };
        let prefer_jpeg = orig_media == "image/jpeg" && !current.color().has_alpha();
        let (mut media, mut encoded) = encode_resized(&current, prefer_jpeg)?;
        if encoded.len() > MAX_HARD_IMAGE_BYTES {
            let half = (max_side / 2).max(512);
            current = current.resize(half, half, image::imageops::FilterType::CatmullRom);
            (media, encoded) = encode_resized(&current, true)?;
        }
        if encoded.len() > MAX_HARD_IMAGE_BYTES {
            return Err(format!(
                "{display_label} is still too large after resizing ({}; limit 5 MB)",
                format_bytes(encoded.len())
            ));
        }
        let dims = (current.width(), current.height());
        let from = (dims.0 != ow || dims.1 != oh).then_some((ow, oh));
        (media, encoded, dims, from)
    };

    let size = bytes.len();
    let mut notes = vec![media_type.to_string(), format!("{fw}×{fh}")];
    if is_gif {
        notes.push("first frame from GIF".into());
    }
    if let Some((orig_w, orig_h)) = resized_from {
        notes.push(format!("resized from {orig_w}×{orig_h}"));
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

fn load_image_file(
    path: &Path,
    display_label: &str,
    max_side: u32,
) -> Result<(String, Image, usize), String> {
    let metadata =
        std::fs::metadata(path).map_err(|error| format!("{}: {error}", path.display()))?;
    if metadata.is_dir() {
        return Err(format!("{} is a directory, not an image", path.display()));
    }
    if !metadata.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if metadata.len() > MAX_RAW_IMAGE_BYTES {
        return Err(format!(
            "{} is too large ({}; raw image limit is 30 MB): resize or crop it first",
            path.display(),
            format_bytes(metadata.len() as usize)
        ));
    }
    let raw_bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    decode_and_normalize_image(&raw_bytes, display_label, max_side)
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
    if peek_image_media_type(path).is_some() {
        if !allow_images {
            return ToolOutput::error(format!(
                "{}: the current model does not support images",
                path.display()
            ));
        }
        return match load_image_file(path, display_label, MAX_IMAGE_SIDE) {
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
    let mut unique: Vec<(String, PathBuf)> = Vec::new();
    let mut seen_paths: HashSet<PathBuf> = HashSet::new();
    for raw_path in requested {
        if raw_path.trim().is_empty() {
            continue;
        }
        let resolved = if Path::new(raw_path).is_absolute() {
            PathBuf::from(raw_path)
        } else {
            cwd.join(raw_path)
        };
        if seen_paths.insert(resolved.clone()) {
            unique.push((raw_path.clone(), resolved));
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
    let mut total_bytes = 0u64;
    for (raw_path, resolved) in unique {
        if stop.is_some_and(CancellationToken::is_cancelled) {
            return ToolOutput::error(crate::tools::NOT_RUN);
        }
        match load_image_file(&resolved, &raw_path, MAX_IMAGE_SIDE) {
            Ok((summary, image, size)) => {
                if total_bytes + size as u64 > MAX_TOTAL_IMAGE_BYTES {
                    lines.push(format!(
                        "Error ({raw_path}): combined image batch exceeds 8 MB limit"
                    ));
                    continue;
                }
                total_bytes += size as u64;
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

pub fn write(seen: &Seen, path: &Path, content: &str) -> Result<String, String> {
    let existed = path.exists();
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
    std::fs::write(path, content).map_err(|error| format!("{}: {error}", path.display()))?;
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
) -> Result<String, String> {
    if old.is_empty() {
        return Err("old_string is empty: use write_file to create a file".into());
    }
    if old == new {
        return Err("old_string and new_string are the same".into());
    }
    let current = load(path)?;
    let count = current.matches(old).count();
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
    let changed = if replace_all {
        current.replace(old, new)
    } else {
        current.replacen(old, new, 1)
    };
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
