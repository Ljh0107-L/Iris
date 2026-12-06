//! Reading, writing and editing files. A change the user made after the model
//! read a file is never silently overwritten.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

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
const MAX_TOTAL_IMAGE_BYTES: u64 = 16 * 1024 * 1024;
/// Longest-edge pixel cap aligned with multimodal vision sweet spot (1568px).
const MAX_IMAGE_SIDE: u32 = 1568;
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

fn image_media_type(header: &[u8]) -> Option<&'static str> {
    if header.len() >= 8 && &header[..8] == b"\x89PNG\r\n\x1a\n" {
        Some("image/png")
    } else if header.len() >= 3 && header[0] == 0xFF && header[1] == 0xD8 && header[2] == 0xFF {
        Some("image/jpeg")
    } else if header.len() >= 6 && (&header[..6] == b"GIF87a" || &header[..6] == b"GIF89a") {
        Some("image/gif")
    } else if header.len() >= 12 && &header[..4] == b"RIFF" && &header[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

fn image_dimensions(media_type: &str, bytes: &[u8]) -> Option<(u32, u32)> {
    match media_type {
        "image/png" if bytes.len() >= 24 => Some((
            u32::from_be_bytes(bytes[16..20].try_into().ok()?),
            u32::from_be_bytes(bytes[20..24].try_into().ok()?),
        )),
        "image/gif" if bytes.len() >= 10 => Some((
            u32::from(u16::from_le_bytes(bytes[6..8].try_into().ok()?)),
            u32::from(u16::from_le_bytes(bytes[8..10].try_into().ok()?)),
        )),
        "image/jpeg" => {
            let mut i = 2usize;
            while i + 4 <= bytes.len() {
                while i < bytes.len() && bytes[i] == 0xFF {
                    i += 1;
                }
                if i >= bytes.len() {
                    break;
                }
                let marker = bytes[i];
                i += 1;
                if matches!(marker, 0xD8 | 0xD9 | 0x01) || (0xD0..=0xD7).contains(&marker) {
                    continue;
                }
                if i + 2 > bytes.len() {
                    break;
                }
                let seg_len = usize::from(u16::from_be_bytes([bytes[i], bytes[i + 1]]));
                if seg_len < 2 || i + seg_len > bytes.len() {
                    break;
                }
                let is_sof =
                    (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
                if is_sof && i + 7 <= bytes.len() {
                    let h = u32::from(u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]));
                    let w = u32::from(u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]));
                    return Some((w, h));
                }
                i += seg_len;
            }
            None
        }
        "image/webp" if bytes.len() >= 30 => match &bytes[12..16] {
            b"VP8X" => {
                let w = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], 0]) + 1;
                let h = u32::from_le_bytes([bytes[27], bytes[28], bytes[29], 0]) + 1;
                Some((w, h))
            }
            b"VP8 " => {
                let w = u32::from(u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3FFF);
                let h = u32::from(u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3FFF);
                Some((w, h))
            }
            b"VP8L" => {
                let v = u32::from_le_bytes(bytes[21..25].try_into().ok()?);
                Some(((v & 0x3FFF) + 1, ((v >> 14) & 0x3FFF) + 1))
            }
            _ => None,
        },
        _ => None,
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

fn peek_image_media_type(path: &Path) -> Option<&'static str> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut header = [0u8; 16];
    let n = file.read(&mut header).ok()?;
    image_media_type(&header[..n])
}

fn encode_png(img: &image::DynamicImage) -> Result<Vec<u8>, String> {
    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Png)
        .map_err(|e| format!("failed to encode PNG: {e}"))?;
    Ok(buf.into_inner())
}

fn encode_jpeg(img: &image::DynamicImage, quality: u8) -> Result<Vec<u8>, String> {
    let rgb = img.to_rgb8();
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
    let orig_media = image_media_type(&raw_bytes).ok_or_else(|| {
        format!(
            "{} is not a supported image (PNG, JPEG, GIF, WebP)",
            path.display()
        )
    })?;
    let orig_dims = image_dimensions(orig_media, &raw_bytes);
    let needs_resize = orig_dims.is_some_and(|(w, h)| w > max_side || h > max_side)
        || raw_bytes.len() > PASSTHROUGH_IMAGE_BYTES;

    let (media_type, bytes, final_dims, resized_from) = if !needs_resize {
        (orig_media, raw_bytes, orig_dims, None)
    } else {
        match image::load_from_memory(&raw_bytes) {
            Ok(decoded) => {
                let (ow, oh) = (decoded.width(), decoded.height());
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
                        "{} is still too large after resizing ({}; limit 5 MB)",
                        path.display(),
                        format_bytes(encoded.len())
                    ));
                }
                let (fw, fh) = (current.width(), current.height());
                let from = (fw != ow || fh != oh).then_some((ow, oh));
                (media, encoded, Some((fw, fh)), from)
            }
            Err(_) if raw_bytes.len() <= MAX_HARD_IMAGE_BYTES => {
                (orig_media, raw_bytes, orig_dims, None)
            }
            Err(error) => {
                return Err(format!(
                    "{} could not be decoded for resizing: {error}",
                    path.display()
                ));
            }
        }
    };

    let size = bytes.len();
    let summary = match (final_dims, resized_from) {
        (Some((w, h)), Some((ow, oh))) => format!(
            "Image: {display_label} ({media_type}, {w}×{h}, resized from {ow}×{oh}, {})",
            format_bytes(size)
        ),
        (Some((w, h)), None) => format!(
            "Image: {display_label} ({media_type}, {w}×{h}, {})",
            format_bytes(size)
        ),
        (None, _) => format!(
            "Image: {display_label} ({media_type}, {})",
            format_bytes(size)
        ),
    };
    let image = Image {
        media_type: media_type.to_string(),
        data: util::base64(&bytes),
        label: Some(display_label.to_string()),
    };
    Ok((summary, image, size))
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
pub fn view_images(cwd: &Path, requested: &[String], allow_images: bool) -> ToolOutput {
    if !allow_images {
        return ToolOutput::error("the current model does not support images");
    }
    if requested.is_empty() {
        return ToolOutput::error("provide `path` or a non-empty `paths` array");
    }
    if requested.len() > MAX_IMAGES_PER_CALL {
        return ToolOutput::error(format!(
            "view at most {MAX_IMAGES_PER_CALL} images per call (got {})",
            requested.len()
        ));
    }
    let mut lines = Vec::new();
    let mut images = Vec::new();
    let mut total_bytes = 0u64;
    for raw_path in requested {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() {
            continue;
        }
        let resolved = if Path::new(trimmed).is_absolute() {
            PathBuf::from(trimmed)
        } else {
            cwd.join(trimmed)
        };
        match load_image_file(&resolved, trimmed, MAX_IMAGE_SIDE) {
            Ok((summary, image, size)) => {
                if total_bytes + size as u64 > MAX_TOTAL_IMAGE_BYTES {
                    lines.push(format!(
                        "Error ({trimmed}): combined image batch exceeds 16 MB limit"
                    ));
                    continue;
                }
                total_bytes += size as u64;
                lines.push(summary);
                images.push(image);
            }
            Err(error) => lines.push(format!("Error ({trimmed}): {error}")),
        }
    }
    if images.is_empty() {
        ToolOutput::error(if lines.is_empty() {
            "no valid image paths were provided".to_string()
        } else {
            lines.join("\n")
        })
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
