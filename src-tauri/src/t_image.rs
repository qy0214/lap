/**
 * Image processing utilities.
 * project: Lap
 * author:  julyx10
 * date:    2024-08-08
 */
use arboard::Clipboard;
use exif::{In, Reader, Tag};
use fast_image_resize as fir;
use image::{DynamicImage, GenericImageView, ImageFormat, ImageReader, RgbImage};
use once_cell::sync::Lazy;

use rusqlite::Result;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::fs::File;
use std::io::{BufReader, Cursor, Read};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::Command;
use std::sync::Mutex;
use std::time::UNIX_EPOCH;
use uuid::Uuid;
use walkdir::WalkDir;

use crate::{t_jxl, t_libraw, t_utils};
use crate::t_raw_display::RawDisplayOptions;

#[derive(Default)]
pub struct CaptureSettings {
    pub exposure_time: Option<String>,
    pub f_number: Option<String>,
    pub focal_length: Option<String>,
    pub iso_speed: Option<String>,
}

/// Fallback EXIF capture-settings reader for JPEGs whose EXIF block is
/// rejected by kamadak-exif (for example, a malformed IFD chain). It scans the
/// JPEG APP1 segment directly and extracts only the four capture settings.
pub fn read_capture_settings_fallback(file_path: &str) -> CaptureSettings {
    if !is_jpeg_path(file_path) {
        return CaptureSettings::default();
    }
    panic::catch_unwind(AssertUnwindSafe(|| {
        let Some(tiff) = read_jpeg_exif_tiff(file_path) else {
            return CaptureSettings::default();
        };
        parse_capture_settings_from_tiff(&tiff)
    }))
    .unwrap_or_default()
}

fn read_jpeg_exif_tiff(file_path: &str) -> Option<Vec<u8>> {
    use std::io::{Read, Seek};

    if !t_utils::content_readable(file_path) {
        return None;
    }
    let mut file = File::open(file_path).ok()?;
    let mut header = [0u8; 2];
    file.read_exact(&mut header).ok()?;
    if header != [0xFF, 0xD8] {
        return None;
    }

    loop {
        let mut marker = [0u8; 2];
        if file.read_exact(&mut marker).is_err() {
            break;
        }
        if marker[0] != 0xFF {
            break;
        }
        let mut marker_code = marker[1];
        while marker_code == 0xFF {
            let mut next = [0u8; 1];
            if file.read_exact(&mut next).is_err() {
                return None;
            }
            marker_code = next[0];
        }
        if marker_code == 0xD9 || marker_code == 0xDA {
            break;
        }
        if marker_code == 0x01 || (0xD0..=0xD7).contains(&marker_code) {
            continue;
        }

        let mut len_bytes = [0u8; 2];
        if file.read_exact(&mut len_bytes).is_err() {
            break;
        }
        let len = usize::from(u16::from_be_bytes(len_bytes));
        if len < 2 {
            break;
        }
        let segment_len = len - 2;

        if marker_code == 0xE1 {
            let mut segment = vec![0u8; segment_len];
            if file.read_exact(&mut segment).is_err() {
                break;
            }
            if let Some(tiff) = segment.strip_prefix(b"Exif\0\0") {
                if is_tiff_header(tiff) {
                    return Some(tiff.to_vec());
                }
            }
        } else if file
            .seek(std::io::SeekFrom::Current(t_utils::sql_i64_usize(segment_len)))
            .is_err()
        {
            break;
        }
    }

    // Last resort for malformed JPEG segment chains: look for an Exif header
    // in the leading bytes, mirroring read_exif_from_bytes_permissive.
    let mut file = File::open(file_path).ok()?;
    let mut buffer = vec![0u8; 128 * 1024];
    let n = file.read(&mut buffer).unwrap_or(0);
    find_tiff_after_exif(&buffer[..n]).map(<[u8]>::to_vec)
}

/// Finds the first `Exif\0\0` marker followed by a valid TIFF header. A
/// malformed earlier segment must not hide a later valid one.
fn find_tiff_after_exif(data: &[u8]) -> Option<&[u8]> {
    let mut search_from = 0usize;
    while let Some(slice) = data.get(search_from..) {
        let relative = slice.windows(6).position(|window| window == b"Exif\0\0")?;
        let tiff_start = search_from.checked_add(relative)?.checked_add(6)?;
        let tiff = data.get(tiff_start..)?;
        if is_tiff_header(tiff) {
            return Some(tiff);
        }
        search_from = tiff_start;
    }
    None
}

fn is_tiff_header(tiff: &[u8]) -> bool {
    tiff.starts_with(&[0x49, 0x49, 0x2A, 0x00]) || tiff.starts_with(&[0x4D, 0x4D, 0x00, 0x2A])
}

#[derive(Default)]
struct RawCaptureTags {
    exposure_time: Option<f64>,
    f_number: Option<f64>,
    focal_length: Option<f64>,
    iso_short: Option<u32>,
    iso_speed: Option<u32>,
}

struct TiffView<'a> {
    data: &'a [u8],
    little_endian: bool,
}

impl TiffView<'_> {
    fn u16_at(&self, offset: usize) -> Option<u16> {
        let bytes = self.data.get(offset..offset.checked_add(2)?)?;
        let pair = [bytes.first().copied()?, bytes.get(1).copied()?];
        Some(if self.little_endian {
            u16::from_le_bytes(pair)
        } else {
            u16::from_be_bytes(pair)
        })
    }

    fn u32_at(&self, offset: usize) -> Option<u32> {
        let bytes = self.data.get(offset..offset.checked_add(4)?)?;
        let quad = [
            bytes.first().copied()?,
            bytes.get(1).copied()?,
            bytes.get(2).copied()?,
            bytes.get(3).copied()?,
        ];
        Some(if self.little_endian {
            u32::from_le_bytes(quad)
        } else {
            u32::from_be_bytes(quad)
        })
    }

    fn i32_at(&self, offset: usize) -> Option<i32> {
        let bytes = self.data.get(offset..offset.checked_add(4)?)?;
        let quad = [
            bytes.first().copied()?,
            bytes.get(1).copied()?,
            bytes.get(2).copied()?,
            bytes.get(3).copied()?,
        ];
        Some(if self.little_endian {
            i32::from_le_bytes(quad)
        } else {
            i32::from_be_bytes(quad)
        })
    }

    fn rational_at(&self, type_id: u16, value_field: usize) -> Option<f64> {
        if !matches!(type_id, 5 | 10) {
            return None;
        }
        let offset = usize::try_from(self.u32_at(value_field)?).ok()?;
        let (numerator, denominator) = if type_id == 10 {
            (
                f64::from(self.i32_at(offset)?),
                f64::from(self.i32_at(offset.checked_add(4)?)?),
            )
        } else {
            (
                f64::from(self.u32_at(offset)?),
                f64::from(self.u32_at(offset.checked_add(4)?)?),
            )
        };
        (denominator != 0.0).then(|| numerator / denominator)
    }

    fn unsigned_at(&self, type_id: u16, value_field: usize) -> Option<u32> {
        match type_id {
            1 => self.data.get(value_field).map(|value| u32::from(*value)),
            3 => self.u16_at(value_field).map(u32::from),
            4 => self.u32_at(value_field),
            _ => None,
        }
    }

    fn collect_ifd(
        &self,
        offset: usize,
        depth: u8,
        visited: &mut Vec<usize>,
        tags: &mut RawCaptureTags,
    ) {
        if offset == 0 || depth > 4 || visited.contains(&offset) {
            return;
        }
        visited.push(offset);
        let Some(count) = self.u16_at(offset) else {
            return;
        };
        let Some(entries_start) = offset.checked_add(2) else {
            return;
        };
        let count = usize::from(count).min(512);
        for index in 0..count {
            let Some(entry) = index.checked_mul(12).and_then(|skip| entries_start.checked_add(skip))
            else {
                break;
            };
            if entry >= self.data.len() || self.data.len() - entry < 12 {
                break;
            }
            let Some(tag) = self.u16_at(entry) else {
                break;
            };
            let Some(type_id) = self.u16_at(entry + 2) else {
                break;
            };
            let value_field = entry + 8;
            match tag {
                0x8769 => {
                    if let Some(sub_ifd) = self.u32_at(value_field).and_then(|value| usize::try_from(value).ok()) {
                        self.collect_ifd(sub_ifd, depth + 1, visited, tags);
                    }
                }
                0x829A => {
                    if let Some(value) = self.rational_at(type_id, value_field)
                        .filter(|value| value.is_finite() && *value > 0.0)
                    {
                        tags.exposure_time = Some(value);
                    }
                }
                0x829D => {
                    if let Some(value) = self.rational_at(type_id, value_field)
                        .filter(|value| value.is_finite() && *value > 0.0)
                    {
                        tags.f_number = Some(value);
                    }
                }
                0x920A => {
                    if let Some(value) = self.rational_at(type_id, value_field)
                        .filter(|value| value.is_finite() && *value > 0.0)
                    {
                        tags.focal_length = Some(value);
                    }
                }
                0x8827 => tags.iso_short = self.unsigned_at(type_id, value_field),
                0x8833 => tags.iso_speed = self.unsigned_at(type_id, value_field),
                _ => {}
            }
        }
    }
}

fn parse_capture_settings_from_tiff(tiff: &[u8]) -> CaptureSettings {
    if tiff.len() < 8 {
        return CaptureSettings::default();
    }
    let little_endian = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return CaptureSettings::default(),
    };
    let view = TiffView { data: tiff, little_endian };
    if view.u16_at(2) != Some(42) {
        return CaptureSettings::default();
    }
    let Some(ifd0) = view.u32_at(4).and_then(|value| usize::try_from(value).ok()) else {
        return CaptureSettings::default();
    };
    let mut tags = RawCaptureTags::default();
    let mut visited = Vec::new();
    view.collect_ifd(ifd0, 0, &mut visited, &mut tags);

    CaptureSettings {
        exposure_time: tags.exposure_time.and_then(format_shutter_speed),
        f_number: tags.f_number.map(|value| format!("f/{value}")),
        focal_length: tags.focal_length.map(|value| format!("{value} mm")),
        iso_speed: tags
            .iso_short
            .or(tags.iso_speed)
            .filter(|value| *value != 0)
            .map(|value| value.to_string()),
    }
}

fn format_shutter_speed(value: f64) -> Option<String> {
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    if value >= 1.0 {
        Some(format!("{value} s"))
    } else {
        Some(format!("1/{} s", 1.0 / value))
    }
}

/// Quick probing of image dimensions without loading the entire file
pub fn get_image_dimensions(file_path: &str) -> Result<(u32, u32), String> {
    if t_utils::is_cloud_only_path(file_path) {
        return Err(t_utils::online_only_message(Path::new(file_path)));
    }
    if crate::t_affinity::is_affinity_path(file_path) {
        // The embedded preview dimensions do not describe the document canvas.
        return Ok((0, 0));
    }
    if t_jxl::is_jxl_path(file_path) {
        return t_jxl::get_jxl_dimensions(file_path);
    }

    if is_ffmpeg_backed_image_path(file_path) {
        let metadata = crate::t_video::get_video_metadata(file_path)?;
        return Ok((metadata.width, metadata.height));
    }

    if is_heic_path(file_path) {
        if let Ok(dimensions) = crate::t_heif::get_heif_dimensions(file_path) {
            return Ok(dimensions);
        }
        if let Ok(metadata) = crate::t_video::get_video_metadata(file_path) {
            if metadata.width > 0 && metadata.height > 0 {
                return Ok((metadata.width, metadata.height));
            }
        }
    }

    // Catch potential panics in the third-party imagesize crate
    let result = panic::catch_unwind(|| imagesize::size(file_path));

    match result {
        Ok(Ok(dimensions)) => {
            let width = t_utils::sql_u32(dimensions.width);
            let height = t_utils::sql_u32(dimensions.height);

            if crate::t_libraw::is_tiff_path(file_path) {
                if let Ok((raw_width, raw_height)) = crate::t_libraw::get_raw_dimensions(file_path)
                {
                    if raw_width > width || raw_height > height {
                        return Ok((raw_width, raw_height));
                    }
                }
            }

            Ok((width, height))
        }
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => {
            crate::t_log::lap_warn!("Panic caught while getting dimensions for: {file_path}");
            Err(
                "Failed to parse image dimensions due to panic (corrupt or invalid file)"
                    .to_string(),
            )
        }
    }
}

fn get_raw_dimensions_from_exif(file_path: &str) -> Result<Option<(u32, u32)>, String> {
    let exif = match read_exif_permissive(file_path) {
        Some(exif) => exif,
        None => return Ok(None),
    };

    let dimension_tag_pairs = [
        (Tag::PixelXDimension, Tag::PixelYDimension),
        (Tag::ImageWidth, Tag::ImageLength),
    ];

    for (width_tag, height_tag) in dimension_tag_pairs {
        let width = exif
            .get_field(width_tag, In::PRIMARY)
            .and_then(|field| field.value.get_uint(0));
        let height = exif
            .get_field(height_tag, In::PRIMARY)
            .and_then(|field| field.value.get_uint(0));

        if let (Some(width), Some(height)) = (width, height) {
            if width > 0 && height > 0 {
                return Ok(Some((width, height)));
            }
        }
    }

    Ok(None)
}

pub fn read_exif_from_bytes_permissive(data: &[u8]) -> Option<exif::Exif> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut cursor = Cursor::new(data);
        if let Some(exif) = read_exif_container_with_recovery(&mut cursor) {
            return Some(exif);
        }
        if let Some(pos) = data.windows(6).position(|w| w == b"Exif\0\0") {
            let exif_start = pos + 6;
            if exif_start < data.len() {
                if let Some(exif) = read_exif_raw_with_recovery(data[exif_start..].to_vec()) {
                    return Some(exif);
                }
            }
        }
        for sig in [b"II\x2a\x00", b"MM\x00\x2a"] {
            if let Some(pos) = data.windows(4).position(|w| w == sig) {
                if let Some(exif) = read_exif_raw_with_recovery(data[pos..].to_vec()) {
                    return Some(exif);
                }
            }
        }
        None
    }))
    .unwrap_or(None)
}

fn read_exif_container_with_recovery(cursor: &mut Cursor<&[u8]>) -> Option<exif::Exif> {
    let mut reader = Reader::new();
    reader.continue_on_error(true);
    read_exif_result_with_recovery(reader.read_from_container(cursor))
}

fn read_exif_raw_with_recovery(data: Vec<u8>) -> Option<exif::Exif> {
    let mut reader = Reader::new();
    reader.continue_on_error(true);
    read_exif_result_with_recovery(reader.read_raw(data))
}

fn read_exif_result_with_recovery(result: Result<exif::Exif, exif::Error>) -> Option<exif::Exif> {
    result
        .or_else(|error| error.distill_partial_result(|_| {}))
        .ok()
}

/// A very aggressive binary scanner that looks for the EXIF Orientation tag (0x0112)
/// directly in the byte stream. This is used as a final fallback for non-standard devices.
pub fn scan_orientation_binary(data: &[u8]) -> Option<i32> {
    // Orientation tag is 0x0112. In TIFF, it's a Short (3) with Count 1.
    // Little Endian: 12 01 03 00 01 00 00 00 [Value] 00 00 00
    // Big Endian:    01 12 00 03 00 00 00 01 00 [Value] 00 00

    // Little Endian search
    if let Some(pos) = data
        .windows(12)
        .position(|w| w[0..8] == [0x12, 0x01, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00])
    {
        let val = data[pos + 8] as i32;
        if (1..=8).contains(&val) {
            return Some(val);
        }
    }

    // Big Endian search
    if let Some(pos) = data
        .windows(12)
        .position(|w| w[0..8] == [0x01, 0x12, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01])
    {
        let val = data[pos + 9] as i32;
        if (1..=8).contains(&val) {
            return Some(val);
        }
    }

    None
}

pub fn read_exif_permissive(file_path: &str) -> Option<exif::Exif> {
    if !t_utils::content_readable(file_path) {
        return None;
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        use std::io::{Read, Seek};
        let mut file = File::open(file_path).ok()?;
        let mut header = [0u8; 2];
        file.read_exact(&mut header).ok()?;

        if header != [0xFF, 0xD8] {
            return None;
        }

        loop {
            let mut marker = [0u8; 2];
            if file.read_exact(&mut marker).is_err() {
                break;
            }
            if marker[0] != 0xFF {
                break;
            }
            if marker[1] == 0xD9 || marker[1] == 0xDA {
                break;
            }

            let mut len_bytes = [0u8; 2];
            if file.read_exact(&mut len_bytes).is_err() {
                break;
            }
            let len = u16::from_be_bytes(len_bytes) as usize;
            if len < 2 {
                break;
            }
            let segment_len = len - 2;

            if marker[1] == 0xE1 {
                // APP1
                let mut segment_data = vec![0u8; segment_len];
                if file.read_exact(&mut segment_data).is_err() {
                    break;
                }
                if segment_data.starts_with(b"Exif\0\0") {
                    if let Some(exif) = read_exif_raw_with_recovery(segment_data[6..].to_vec()) {
                        return Some(exif);
                    }
                }
            } else {
                if file
                    .seek(std::io::SeekFrom::Current(t_utils::sql_i64_usize(segment_len)))
                    .is_err()
                {
                    break;
                }
            }
        }
        None
    }))
    .unwrap_or(None)
    .or_else(|| {
        let mut file = File::open(file_path).ok()?;
        let mut buffer = vec![0u8; 128 * 1024];
        let n = file.read(&mut buffer).unwrap_or(0);
        read_exif_from_bytes_permissive(&buffer[..n])
    })
}

pub fn get_image_orientation(file_path: &str) -> i32 {
    if !t_utils::content_readable(file_path) {
        return 1;
    }
    let data = match File::open(file_path) {
        Ok(mut f) => {
            let mut buf = vec![0u8; 128 * 1024];
            let n = f.read(&mut buf).unwrap_or(0);
            buf.truncate(n);
            buf
        }
        Err(_) => return 1,
    };

    // 1. Try modern logic
    if let Some(exif) = read_exif_from_bytes_permissive(&data) {
        let orient = exif
            .get_field(Tag::Orientation, In::PRIMARY)
            .or_else(|| exif.fields().find(|f| f.tag == Tag::Orientation))
            .and_then(|field| field.value.get_uint(0))
            .map(|value| i32::try_from(value).unwrap_or(0));

        if let Some(o) = orient {
            return o;
        }
    }

    // 2. Industry Fallback: Binary Scan
    // This handles K800i and other phones with broken IFD chains
    scan_orientation_binary(&data).unwrap_or(1)
}

fn apply_orientation(img: DynamicImage, orientation: i32) -> DynamicImage {
    match orientation {
        2 => img.fliph(),
        3 => img.rotate180(),
        4 => img.flipv(),
        5 => img.rotate90().fliph(),
        6 => img.rotate90(),
        7 => img.rotate270().fliph(),
        8 => img.rotate270(),
        _ => img,
    }
}

/// Minimum short edge as a fraction of `thumbnail_size` (1/4).
const MIN_SHORT_EDGE_DIVISOR: u32 = 4;

/// Computes thumbnail dimensions, keeping the short edge >= `thumbnail_size / 4`
/// (never upscaling); the long edge may exceed `thumbnail_size`.
fn compute_thumbnail_dimensions(width: u32, height: u32, thumbnail_size: u32) -> (u32, u32) {
    if width == 0 || height == 0 || thumbnail_size == 0 {
        return (1, 1);
    }

    if width <= thumbnail_size && height <= thumbnail_size {
        return (width.max(1), height.max(1));
    }

    let long = width.max(height) as f32;
    let short = width.min(height) as f32;
    let min_short_edge = (thumbnail_size / MIN_SHORT_EDGE_DIVISOR).max(1) as f32;
    let fit_scale = thumbnail_size as f32 / long;
    let fit_short = short * fit_scale;
    // Keep the short edge at least min_short_edge, but never upscale it.
    let scale = if fit_short < min_short_edge {
        (short.min(min_short_edge)) / short
    } else {
        fit_scale
    };
    let dst_w = t_utils::px_u32(((width as f32) * scale).round().max(1.0));
    let dst_h = t_utils::px_u32(((height as f32) * scale).round().max(1.0));
    (dst_w, dst_h)
}

fn encode_jpeg_rgb8(rgb: &image::RgbImage) -> Result<Vec<u8>, String> {
    crate::t_jpeg::encode_rgb8(rgb, 85)
        .map_err(|e| format!("Failed to encode JPEG thumbnail: {e}"))
}

fn resize_rgb_image_to_jpeg(rgb: image::RgbImage, thumbnail_size: u32) -> Result<Vec<u8>, String> {
    let (src_w, src_h) = rgb.dimensions();
    let (dst_w, dst_h) = compute_thumbnail_dimensions(src_w, src_h, thumbnail_size);

    if src_w == dst_w && src_h == dst_h {
        return encode_jpeg_rgb8(&rgb);
    }

    let src_image =
        fir::images::Image::from_vec_u8(src_w, src_h, rgb.into_raw(), fir::PixelType::U8x3)
            .map_err(|e| format!("Failed to prepare RGB source image for resize: {e}"))?;
    let mut dst_image = fir::images::Image::new(dst_w, dst_h, fir::PixelType::U8x3);
    let mut resizer = fir::Resizer::new();
    let options = fir::ResizeOptions::new()
        .resize_alg(fir::ResizeAlg::Convolution(fir::FilterType::Bilinear));

    resizer
        .resize(&src_image, &mut dst_image, &options)
        .map_err(|e| format!("Failed to resize RGB thumbnail: {e}"))?;

    let resized = image::RgbImage::from_raw(dst_w, dst_h, dst_image.into_vec())
        .ok_or_else(|| "Failed to build resized RGB image".to_string())?;
    encode_jpeg_rgb8(&resized)
}

fn resize_rgba_image_to_png(
    rgba: image::RgbaImage,
    thumbnail_size: u32,
) -> Result<Vec<u8>, String> {
    let (src_w, src_h) = rgba.dimensions();
    let (dst_w, dst_h) = compute_thumbnail_dimensions(src_w, src_h, thumbnail_size);

    let resized = if src_w == dst_w && src_h == dst_h {
        rgba
    } else {
        let src_image =
            fir::images::Image::from_vec_u8(src_w, src_h, rgba.into_raw(), fir::PixelType::U8x4)
                .map_err(|e| format!("Failed to prepare PNG source image for resize: {e}"))?;
        let mut dst_image = fir::images::Image::new(dst_w, dst_h, fir::PixelType::U8x4);
        let mut resizer = fir::Resizer::new();
        let options = fir::ResizeOptions::new()
            .resize_alg(fir::ResizeAlg::Convolution(fir::FilterType::Bilinear));

        resizer
            .resize(&src_image, &mut dst_image, &options)
            .map_err(|e| format!("Failed to resize PNG thumbnail: {e}"))?;

        image::RgbaImage::from_raw(dst_w, dst_h, dst_image.into_vec())
            .ok_or_else(|| "Failed to build resized PNG thumbnail".to_string())?
    };

    let mut output = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(resized)
        .write_to(&mut output, ImageFormat::Png)
        .map_err(|e| format!("Failed to encode PNG thumbnail: {e}"))?;
    Ok(output.into_inner())
}

pub(crate) fn should_use_png_thumbnail(file_path: &str) -> bool {
    if crate::t_affinity::is_affinity_path(file_path) {
        return true;
    }
    Path::new(file_path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "png" | "gif"))
}

pub fn is_jpeg_path(file_path: &str) -> bool {
    Path::new(file_path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "jpg" | "jpeg" | "jpe" | "jfif"))
}

fn decode_scaled_jpeg_image(
    file_path: &str,
    _orientation: i32,
    thumbnail_size: u32,
) -> Result<Option<DynamicImage>, String> {
    if !is_jpeg_path(file_path) || thumbnail_size == 0 {
        return Ok(None);
    }

    // Decode straight to the thumbnail edge (libjpeg-turbo picks 1/2..1/8 so
    // output lands between thumbnail_size and 2x it). Requesting 2x here forced
    // an extra DCT step: a 4000x3000 source decoded to 2000x1500 (3 MP) for a
    // 512px thumbnail instead of 1000x750.
    //
    // Reference (idea only, independently reimplemented on LAP's
    // libjpeg-turbo shim): Picaluma,
    // https://github.com/mokyiichek/picaluma (commit 562133dda76c3881d6ea59728b683cbf7c8d3f08),
    // src-tauri/src/thumbs.rs `decode_scaled` / `decode_jpeg_scaled` — DCT
    // scaling 1/2..1/8 straight to the thumbnail edge. Picaluma is dual
    // licensed MIT / Apache-2.0; no Picaluma code is copied here.
    let turbo_target = thumbnail_size;
    match crate::t_jpeg::decode_rgb8_scaled(file_path, turbo_target, turbo_target) {
        Ok((pixels, w, h)) => {
            let img = RgbImage::from_raw(w, h, pixels)
                .ok_or_else(|| "Failed to build RGB image from turbo pixels".to_string())?;
            Ok(Some(DynamicImage::ImageRgb8(img)))
        }
        Err(e) => {
            crate::t_log::lap_warn!(
                "libjpeg-turbo scaled decode failed for {file_path}: {e}"
            );
            Ok(None) // Fallback to standard decode
        }
    }
}

pub(crate) fn resize_dynamic_image_to_jpeg(
    img: DynamicImage,
    orientation: i32,
    thumbnail_size: u32,
) -> Result<Vec<u8>, String> {
    let adjusted = apply_orientation(img, orientation);

    if !adjusted.color().has_alpha() {
        return resize_rgb_image_to_jpeg(adjusted.to_rgb8(), thumbnail_size);
    }

    let rgba = adjusted.to_rgba8();
    let (src_w, src_h) = rgba.dimensions();
    let (dst_w, dst_h) = compute_thumbnail_dimensions(src_w, src_h, thumbnail_size);

    if src_w == dst_w && src_h == dst_h {
        return encode_jpeg_rgb8(&DynamicImage::ImageRgba8(rgba).to_rgb8());
    }

    let src_image =
        fir::images::Image::from_vec_u8(src_w, src_h, rgba.into_raw(), fir::PixelType::U8x4)
            .map_err(|e| format!("Failed to prepare source image for resize: {e}"))?;
    let mut dst_image = fir::images::Image::new(dst_w, dst_h, fir::PixelType::U8x4);
    let mut resizer = fir::Resizer::new();
    let options = fir::ResizeOptions::new()
        .resize_alg(fir::ResizeAlg::Convolution(fir::FilterType::Bilinear));

    resizer
        .resize(&src_image, &mut dst_image, &options)
        .map_err(|e| format!("Failed to resize thumbnail: {e}"))?;

    let resized = image::RgbaImage::from_raw(dst_w, dst_h, dst_image.into_vec())
        .ok_or_else(|| "Failed to build resized RGBA image".to_string())?;
    encode_jpeg_rgb8(&DynamicImage::ImageRgba8(resized).to_rgb8())
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchThumbnailStats {
    pub processed: usize,
    pub succeeded: usize,
    pub failed: usize,
}

pub fn generate_directory_thumbnails(
    dir_path: &str,
    output_dir: &str,
    thumbnail_size: u32,
) -> Result<BatchThumbnailStats, String> {
    let dir_root = Path::new(dir_path);
    let files: Vec<PathBuf> = WalkDir::new(dir_path)
        .into_iter()
        .filter_entry(crate::t_utils::is_visible_or_root)
        .filter_map(std::result::Result::ok)
        .filter(|entry| entry.file_type().is_file())
        .map(walkdir::DirEntry::into_path)
        .collect();

    fs::create_dir_all(output_dir)
        .map_err(|e| format!("Failed to create thumbnail output directory: {e}"))?;

    let processed = files.len();
    let results: Vec<bool> = files
        .iter()
        .map(|path| {
            let path_str = path.to_string_lossy().to_string();
            let Some(file_type) = t_utils::get_file_type(&path_str) else {
                return false;
            };
            if file_type != 1 && file_type != 3 {
                return false;
            }

            let orientation = get_image_orientation(&path_str);
            let thumb = if file_type == 3 {
                get_raw_thumbnail(&path_str, orientation, thumbnail_size, RawDisplayOptions::rendered_bright())
            } else {
                get_image_thumbnail(&path_str, orientation, thumbnail_size)
            };

            let Ok(Some(data)) = thumb else {
                return false;
            };

            let relative_path = path.strip_prefix(dir_root).ok().unwrap_or(path.as_path());
            let output_path = Path::new(output_dir)
                .join(relative_path)
                .with_extension("jpg");
            if let Some(parent) = output_path.parent() {
                if fs::create_dir_all(parent).is_err() {
                    return false;
                }
            }
            fs::write(output_path, data).is_ok()
        })
        .collect();

    let succeeded = results.iter().filter(|ok| **ok).count();
    Ok(BatchThumbnailStats {
        processed,
        succeeded,
        failed: processed.saturating_sub(succeeded),
    })
}

/// Get a thumbnail from an image file path
/// Maximum decoded pixel count allowed on the generic `image` path (OPT-G2).
/// Beyond this a full in-memory decode plus RGBA conversion can exceed 256MB
/// for a single 50MP+ HEIC/WebP/PNG, so we try the bundled FFmpeg shrink-on-load
/// path first and otherwise refuse rather than risk an OOM.
const MAX_FULL_DECODE_PIXELS: u64 = 40_000_000;
const MAX_DECODE_ESTIMATED_BYTES: u64 = 256 * 1024 * 1024;

fn legacy_decode_enabled() -> bool {
    std::env::var("LAP_DECODE_LEGACY")
        .map(|value| matches!(value.as_str(), "1" | "true" | "on"))
        .unwrap_or(false)
}

pub fn get_image_thumbnail(
    file_path: &str,
    orientation: i32,
    thumbnail_size: u32,
) -> Result<Option<Vec<u8>>, String> {
    get_image_thumbnail_with_encoding(file_path, orientation, thumbnail_size, false)
}

pub(crate) fn get_image_thumbnail_with_encoding(
    file_path: &str,
    orientation: i32,
    thumbnail_size: u32,
    force_jpeg: bool,
) -> Result<Option<Vec<u8>>, String> {
    t_utils::require_local_content(Path::new(file_path)).map_err(|e| e.to_string())?;
    if crate::t_affinity::is_affinity_path(file_path) {
        return crate::t_affinity::decode_preview(file_path)
            .map(|img| {
                if force_jpeg {
                    resize_dynamic_image_to_jpeg(img, 1, thumbnail_size)
                } else {
                    resize_rgba_image_to_png(img.to_rgba8(), thumbnail_size)
                }
            })
            .transpose();
    }
    if t_jxl::is_jxl_path(file_path) {
        return t_jxl::get_jxl_thumbnail(file_path, thumbnail_size);
    }

    if is_ffmpeg_backed_image_path(file_path) {
        return crate::t_video::get_video_thumbnail_sync(file_path, thumbnail_size, None, None);
    }

    if crate::t_libraw::is_tiff_path(file_path) {
        if let Ok(Some(data)) = crate::t_libraw::get_raw_thumbnail(file_path, thumbnail_size, RawDisplayOptions::rendered_bright()) {
            return Ok(Some(data));
        }
    }

    let result = panic::catch_unwind(|| {
        let img =
            if let Some(img) = decode_scaled_jpeg_image(file_path, orientation, thumbnail_size)? {
                img
            } else {
                if !legacy_decode_enabled() {
                    if let Ok(Ok(dimensions)) = panic::catch_unwind(|| imagesize::size(file_path)) {
                        let width = u32::try_from(dimensions.width).unwrap_or(0);
                        let height = u32::try_from(dimensions.height).unwrap_or(0);
                        let pixels = u64::from(width).saturating_mul(u64::from(height));
                        let estimated_bytes = pixels.saturating_mul(4);
                        if pixels > MAX_FULL_DECODE_PIXELS
                            || estimated_bytes > MAX_DECODE_ESTIMATED_BYTES
                        {
                            crate::t_log::lap_warn!(
                                "[decode] large image {}x{} (~{} MiB estimated) rejected for generic decode: {file_path}",
                                width,
                                height,
                                estimated_bytes / (1024 * 1024)
                            );
                            if let Ok(Some(data)) = crate::t_video::get_video_thumbnail_sync(
                                file_path,
                                thumbnail_size,
                                None,
                                None,
                            ) {
                                return Ok(Some(data));
                            }
                            return Err(format!(
                                "Image {width}x{height} exceeds in-memory decode budget"
                            ));
                        }
                        // Non-JPEG shrink-on-load without new dependencies:
                        // large PNG/WebP/TIFF/AVIF frames otherwise decode into
                        // a full RGBA buffer before the generic resizer runs.
                        // The bundled FFmpeg sidecar scales during decode.
                        if pixels > 8_000_000 {
                            if let Ok(Some(data)) = crate::t_video::get_video_thumbnail_sync(
                                file_path,
                                thumbnail_size,
                                None,
                                None,
                            ) {
                                return Ok(Some(data));
                            }
                        }
                    }
                }
                let img_reader = ImageReader::open(file_path)
                    .map_err(|e| format!("Failed to open image: {e}"))?;

                match img_reader.decode() {
                    Ok(img) => img,
                    Err(e) => {
                        // Some formats/variants (notably AVIF) may fail to decode via `image` depending on
                        // the underlying codec support. On macOS, fall back to `sips` which supports
                        // more system formats and returns a JPEG directly.
                        #[cfg(target_os = "macos")]
                        if let Ok(Some(data)) = get_thumbnail_with_sips(file_path, thumbnail_size) {
                            return Ok(Some(data));
                        }
                        // On other platforms, fall back to the bundled FFmpeg sidecar when available.
                        // This is already used for HEIC/HEIF on non-macOS and tends to support more
                        // real-world AVIF variants than the pure-Rust decode path.
                        #[cfg(not(target_os = "macos"))]
                        {
                            if let Ok(Some(data)) = crate::t_video::get_video_thumbnail_sync(
                                file_path,
                                thumbnail_size,
                                None,
                                None,
                            ) {
                                return Ok(Some(data));
                            }
                        }
                        return Err(format!("Failed to decode image: {e}"));
                    }
                }
            };
        if !force_jpeg && should_use_png_thumbnail(file_path) {
            resize_rgba_image_to_png(
                apply_orientation(img, orientation).to_rgba8(),
                thumbnail_size,
            )
            .map(Some)
        } else {
            resize_dynamic_image_to_jpeg(img, orientation, thumbnail_size).map(Some)
        }
    });

    match result {
        Ok(v) => v,
        Err(_) => {
            crate::t_log::lap_warn!(
                "Panic caught while creating image thumbnail for: {file_path}"
            );
            Ok(None)
        }
    }
}

fn select_embedded_jpeg(
    file_path: &str,
    thumbnail_size: Option<u32>,
) -> Result<Option<crate::t_embedded_jpeg::Preview>, String> {
    let mut file = File::open(file_path).map_err(|e| e.to_string())?;
    let mut header = [0; 4];
    file.read_exact(&mut header).map_err(|e| e.to_string())?;
    if header == *b"II\x2a\x00" || header == *b"MM\x00\x2a" {
        // TIFF offsets refer to the file, not the bounded metadata buffer.
        let exif = crate::t_embedded_jpeg::read_tiff_metadata(&mut file)?;
        crate::t_embedded_jpeg::select(&mut file, &exif, thumbnail_size)
    } else {
        let exif = match read_exif_permissive(file_path) {
            Some(exif) => exif,
            None => return Ok(None),
        };
        crate::t_embedded_jpeg::select(&mut Cursor::new(exif.buf()), &exif, thumbnail_size)
    }
}

fn select_embedded_jpeg_for_preview(
    file_path: &str,
) -> Result<Option<crate::t_embedded_jpeg::Preview>, String> {
    select_embedded_jpeg(file_path, None)
}

fn select_embedded_jpeg_for_thumbnail(
    file_path: &str,
    thumbnail_size: u32,
) -> Result<Option<crate::t_embedded_jpeg::Preview>, String> {
    select_embedded_jpeg(file_path, Some(thumbnail_size))
}

pub fn get_raw_preview_image(
    file_path: &str,
    prefer_embedded_jpeg: RawDisplayOptions,
) -> Result<Option<Vec<u8>>, String> {
    if let Ok(Some(data)) = t_libraw::get_raw_preview_image(file_path, prefer_embedded_jpeg) {
        return Ok(Some(data));
    }

    get_raw_preview_fallback_image(file_path)
}

fn get_raw_preview_fallback_image(file_path: &str) -> Result<Option<Vec<u8>>, String> {
    // Match embedded browsing before falling back to generic TIFF/JPEG extraction,
    // which can expose only the small EXIF thumbnail for some unsupported RAWs.
    if let Some(data) = get_embedded_preview(file_path) {
        return Ok(Some(data));
    }
    // Final fallback for unsupported RAW renderers or files without a usable
    // processed output. The selected source still controls the normal path.
    if let Ok(Some(preview)) = select_embedded_jpeg_for_preview(file_path) {
        // A readable JPEG header does not guarantee a decodable payload.
        // Preserve the remaining fallbacks if the embedded image is damaged.
        if let Ok(image) = image::load_from_memory(&preview.data) {
            let image = apply_orientation(image, preview.orientation);
            let buf = crate::t_jpeg::encode_rgb8(&image.to_rgb8(), 85)
                .map_err(|e| format!("Failed to encode embedded RAW preview: {e}"))?;
            return Ok(Some(buf));
        }
    }

    #[cfg(target_os = "macos")]
    if let Ok(Some(data)) = get_thumbnail_with_sips(file_path, 4096) {
        return Ok(Some(data));
    }

    let orientation = get_image_orientation(file_path);

    // Final fallback for formats that can be decoded directly by `image`.
    if let Ok(Some(data)) = get_image_thumbnail(file_path, orientation, 4096) {
        return Ok(Some(data));
    }

    Ok(None)
}

pub fn get_raw_dimensions(file_path: &str) -> Result<(u32, u32), String> {
    if let Ok((width, height, _raw_flip)) = t_libraw::get_raw_dimensions_with_flip(file_path) {
        if width > 0 && height > 0 {
            return Ok((width, height));
        }
    }

    if let Ok((width, height)) = get_image_dimensions(file_path) {
        if width > 0 && height > 0 {
            return Ok((width, height));
        }
    }

    if let Ok(Some((width, height))) = get_raw_dimensions_from_exif(file_path) {
        return Ok((width, height));
    }

    #[cfg(target_os = "macos")]
    if let Ok(Some((width, height))) = get_dimensions_with_sips(file_path) {
        return Ok((width, height));
    }

    if let Ok(Some(preview)) = select_embedded_jpeg_for_preview(file_path) {
        return Ok((preview.width, preview.height));
    }

    Err("Failed to resolve RAW dimensions".to_string())
}

pub fn get_raw_thumbnail(
    file_path: &str,
    orientation: i32,
    thumbnail_size: u32,
    prefer_embedded_jpeg: RawDisplayOptions,
) -> Result<Option<Vec<u8>>, String> {
    if let Ok(Some(data)) = t_libraw::get_raw_thumbnail(
        file_path,
        thumbnail_size,
        prefer_embedded_jpeg,
    ) {
        return Ok(Some(data));
    }

    // DNG 1.7 RGB previews can be JPEG XL. Decode the largest embedded
    // preview before giving up on thumbnail generation.
    if let Some(data) = crate::t_dng_preview::get_embedded_jxl_preview(file_path) {
        if let Ok(Some(jpeg)) = crate::t_jxl::get_jxl_preview_from_bytes(&data, thumbnail_size) {
            return Ok(Some(jpeg));
        }
    }

    // Fallback: EXIF-based embedded JPEG extraction
    if let Ok(Some(preview)) = select_embedded_jpeg_for_thumbnail(file_path, thumbnail_size) {
        if let Ok(img) = image::load_from_memory(&preview.data) {
            return resize_dynamic_image_to_jpeg(img, preview.orientation, thumbnail_size).map(Some);
        }
    }

    #[cfg(target_os = "macos")]
    if let Ok(Some(data)) = get_thumbnail_with_sips(file_path, thumbnail_size) {
        return Ok(Some(data));
    }

    // Fallback for formats that can be decoded directly by `image`.
    get_image_thumbnail(file_path, orientation, thumbnail_size)
}

/// edit image impl
/// crop data
#[derive(Debug, Deserialize, Serialize)]
pub struct CropData {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

/// resize data
#[derive(Debug, Deserialize, Serialize)]
pub struct ResizeData {
    width: Option<u32>,
    height: Option<u32>,
}

/// edit params
#[derive(Debug, Deserialize, Serialize)]
pub struct EditParams {
    #[serde(rename = "sourceFilePath")]
    source_file_path: String,
    #[serde(rename = "rawDisplayOptions", default)]
    raw_display_options: Option<RawDisplayOptions>,
    #[serde(rename = "destFilePath")]
    dest_file_path: String,
    #[serde(rename = "outputFormat")]
    output_format: String,
    orientation: i32, // exif orientation value
    #[serde(rename = "flipHorizontal")]
    flip_horizontal: bool,
    #[serde(rename = "flipVertical")]
    flip_vertical: bool,
    rotate: i32,
    #[serde(rename = "cropAngle", default)]
    crop_angle: f32,
    crop: CropData,
    resize: ResizeData,
    quality: Option<u8>,
    // New adjustments
    filter: Option<String>,  // "grayscale", "sepia", "invert"
    brightness: Option<i32>, // -100 to 100
    contrast: Option<f32>,   // -100.0 to 100.0
    blur: Option<f32>,       // sigma > 0
    hue_rotate: Option<i32>, // degrees
    saturation: Option<f32>, // multiplier, 1.0 is normal
}

fn is_writable_edit_extension(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref(),
        Some("jpg" | "jpeg" | "jfif" | "png" | "webp")
    )
}

fn replace_edit_destination(staged: &Path, dest: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        fs::rename(staged, dest).map_err(|e| format!("Failed to finalize edited image: {e}"))
    }
    #[cfg(windows)]
    {
        if !dest.exists() {
            return fs::rename(staged, dest)
                .map_err(|e| format!("Failed to finalize edited image: {e}"));
        }
        let backup = dest.with_file_name(format!(
            ".{}.lap-edit-bak-{}",
            dest.file_name().and_then(|n| n.to_str()).unwrap_or("img"),
            Uuid::new_v4()
        ));
        fs::rename(dest, &backup).map_err(|e| format!("Failed to backup destination: {e}"))?;
        if let Err(err) = fs::rename(staged, dest) {
            let _ = fs::rename(&backup, dest);
            return Err(format!("Failed to finalize edited image: {err}"));
        }
        let _ = fs::remove_file(&backup);
        Ok(())
    }
}

/// edit an image and save to dest file atomically
pub async fn edit_image(params: EditParams) -> bool {
    let source_path = Path::new(&params.source_file_path);
    let dest_path = Path::new(&params.dest_file_path);
    let format = match params.output_format.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" | "jfif" => image::ImageFormat::Jpeg,
        "png" => image::ImageFormat::Png,
        "webp" => image::ImageFormat::WebP,
        _ => return false,
    };
    let is_overwrite = params.source_file_path == params.dest_file_path
        || crate::t_utils::paths_refer_to_same_item(source_path, dest_path);
    if is_overwrite && !is_writable_edit_extension(dest_path) {
        return false;
    }

    let Ok(img) = get_edited_image(&params).await else {
        return false;
    };

    let ext = dest_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("tmp");
    let staged_path = dest_path.with_file_name(format!(
        ".lap-edit-{}.{}",
        Uuid::new_v4(),
        ext
    ));

    let quality = params.quality.unwrap_or(80);
    let save_ok = if format == image::ImageFormat::Jpeg {
        std::fs::File::create(&staged_path)
            .and_then(|mut file| {
                let mut encoder =
                    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut file, quality);
                encoder
                    .encode_image(&img)
                    .map_err(|e| std::io::Error::other(e.to_string()))?;
                file.sync_all()
            })
            .is_ok()
    } else {
        img.save_with_format(&staged_path, format).is_ok()
    };

    if !save_ok {
        let _ = fs::remove_file(&staged_path);
        return false;
    }

    if format == image::ImageFormat::Jpeg || format == image::ImageFormat::WebP {
        if copy_metadata_to_output(source_path, &staged_path).is_err() {
            let _ = fs::remove_file(&staged_path);
            return false;
        }
    }

    if replace_edit_destination(&staged_path, dest_path).is_err() {
        let _ = fs::remove_file(&staged_path);
        return false;
    }

    true
}

/// Copies metadata from source to destination.
/// Uses kamadak-exif for reading and encodes EXIF into JPEG/WebP outputs.
fn copy_metadata_to_output(source_path: &Path, dest_path: &Path) -> Result<(), String> {
    // Check file type to detect RAW formats
    let file_type =
        crate::t_utils::get_file_type(source_path.to_str().unwrap_or_default()).unwrap_or(0);
    let is_raw = file_type == 3;

    match encode_editable_exif(source_path) {
        Ok(Some(data)) => write_output_metadata(dest_path, &data),
        Ok(None) => Ok(()),
        Err(error) => {
            if is_raw {
                Err(format!("RAW metadata extraction failed: {error}"))
            } else {
                Err(format!("Metadata copy failed: {error}"))
            }
        }
    }
}

/// Filter for EXIF fields to copy.
/// We mainly copy PRIMARY IFD and exclude pointers or hardware-specific tags that
/// might be invalidated by the image edit (like StripOffsets or Orientation).
fn should_copy_exif_field(field: &exif::Field) -> bool {
    if field.ifd_num != In::PRIMARY {
        return false;
    }

    !matches!(
        field.tag,
        Tag::ExifIFDPointer
            | Tag::GPSInfoIFDPointer
            | Tag::InteropIFDPointer
            | Tag::StripOffsets
            | Tag::StripByteCounts
            | Tag::TileOffsets
            | Tag::TileByteCounts
            | Tag::JPEGInterchangeFormat
            | Tag::JPEGInterchangeFormatLength
            | Tag::Orientation
            | Tag::ImageWidth
            | Tag::ImageLength
            | Tag::PixelXDimension
            | Tag::PixelYDimension
    )
}

/// Reads EXIF from an edit source, including JPEGs whose container structure
/// kamadak-exif rejects but that still carry a usable EXIF APP1 block.
fn read_exif_for_edit(source_path: &Path) -> Result<Option<exif::Exif>, String> {
    let file = File::open(source_path)
        .map_err(|e| format!("Failed to open source metadata file: {e}"))?;
    let mut reader = BufReader::new(file);

    // Try read_from_container first (handles JPEG/TIFF/RAW-TIFF/PNG/WebP/HEIF)
    let container_error = match Reader::new().read_from_container(&mut reader) {
        Ok(exif) => return Ok(Some(exif)),
        Err(error) => error,
    };

    // Fallback: try raw TIFF read (some RAWs are just TIFF structures)
    let data = fs::read(source_path).map_err(|e| e.to_string())?;
    let has_exif_marker = data.windows(6).any(|window| window == b"Exif\0\0");
    let raw_error = match Reader::new().read_raw(data) {
        Ok(exif) => return Ok(Some(exif)),
        Err(error) => error,
    };

    // Some legacy JPEGs have broken container markers but a readable APP1
    // EXIF block; use the same permissive scanner as the indexer.
    let path_str = source_path.to_str().unwrap_or_default();
    if is_jpeg_path(path_str) {
        if let Some(exif) = read_exif_permissive(path_str) {
            return Ok(Some(exif));
        }
    }

    if has_exif_marker {
        crate::t_log::lap_warn!(
            "Failed to parse EXIF metadata from {}: container={container_error}; raw={raw_error}",
            source_path.display()
        );
    }
    Ok(None)
}

/// Extracts EXIF from a (potentially RAW) source and encodes it as a TIFF block.
/// Includes a three-pass reduction logic to ensure metadata fits within the 64KB JPEG segment limit.
fn encode_editable_exif(source_path: &Path) -> Result<Option<Vec<u8>>, String> {
    let Some(exif) = read_exif_for_edit(source_path)? else {
        return Ok(None);
    };

    // Helper to attempt encoding a set of fields and check if it fits in 64KB
    let encode_and_check = |fields: Vec<&exif::Field>| -> Option<Vec<u8>> {
        if fields.is_empty() {
            return None;
        }
        let mut writer = exif::experimental::Writer::new();
        for field in fields {
            writer.push_field(field);
        }
        let mut tiff_cursor = Cursor::new(Vec::new());
        if writer.write(&mut tiff_cursor, exif.little_endian()).is_ok() {
            let data = tiff_cursor.into_inner();
            if data.len() <= 65527 {
                // JPEG APP1 max is 65535, minus 8 bytes header
                return Some(data);
            }
        }
        None
    };

    // Pass 1: Attempt to copy all standard fields
    let initial_fields: Vec<&exif::Field> = exif
        .fields()
        .filter(|f| should_copy_exif_field(f))
        .collect();
    if initial_fields.is_empty() {
        return Ok(None);
    }
    let mut exif_data = encode_and_check(initial_fields);

    // Pass 2: If too large, strip typically large vendor blocks (MakerNote, UserComment)
    if exif_data.is_none() {
        let reduced_fields: Vec<&exif::Field> = exif
            .fields()
            .filter(|f| should_copy_exif_field(f))
            .filter(|f| !matches!(f.tag, Tag::MakerNote | Tag::UserComment))
            .collect();
        exif_data = encode_and_check(reduced_fields);
    }

    // Pass 3: If still too large, keep only the most essential photography and GPS tags
    if exif_data.is_none() {
        let essential_fields: Vec<&exif::Field> = exif
            .fields()
            .filter(|f| should_copy_exif_field(f))
            .filter(|f| {
                matches!(
                    f.tag,
                    Tag::Make
                        | Tag::Model
                        | Tag::DateTimeOriginal
                        | Tag::DateTimeDigitized
                        | Tag::ExposureTime
                        | Tag::FNumber
                        | Tag::PhotographicSensitivity
                        | Tag::FocalLength
                        | Tag::LensMake
                        | Tag::LensModel
                        | Tag::ExposureBiasValue
                        | Tag::GPSLatitudeRef
                        | Tag::GPSLatitude
                        | Tag::GPSLongitudeRef
                        | Tag::GPSLongitude
                        | Tag::GPSAltitudeRef
                        | Tag::GPSAltitude
                )
            })
            .collect();
        exif_data = encode_and_check(essential_fields);
    }

    if exif_data.is_none() {
        crate::t_log::lap_warn!(
            "EXIF metadata still too large even after stripping for {}; skipping",
            source_path.display()
        );
    }
    Ok(exif_data)
}

/// Dispatches encoded EXIF to the correct container writer based on the
/// destination file signature.
fn write_output_metadata(dest_path: &Path, exif_tiff_data: &[u8]) -> Result<(), String> {
    let file = File::open(dest_path)
        .map_err(|e| format!("Failed to open destination image: {e}"))?;
    let mut reader = BufReader::new(file);
    let mut header = [0u8; 12];
    let read = reader
        .read(&mut header)
        .map_err(|e| format!("Failed to read destination image: {e}"))?;
    if read >= 2 && header[0] == 0xFF && header[1] == 0xD8 {
        return write_jpeg_exif_block(dest_path, exif_tiff_data);
    }
    if read == 12 && &header[0..4] == b"RIFF" && &header[8..12] == b"WEBP" {
        return write_webp_exif_block(dest_path, exif_tiff_data);
    }
    Err("Unsupported metadata destination format".to_string())
}

/// Removes existing APP1 Exif segments from a JPEG buffer so the new block does
/// not leave duplicate EXIF segments behind.
fn strip_jpeg_exif_segments(file_buffer: &mut Vec<u8>) {
    if file_buffer.len() < 4 || file_buffer[0] != 0xFF || file_buffer[1] != 0xD8 {
        return;
    }
    let data = file_buffer.as_slice();
    let mut kept = Vec::with_capacity(data.len());
    kept.extend_from_slice(&data[..2]);
    let mut pos = 2usize;
    while pos + 1 < data.len() {
        if data[pos] != 0xFF {
            break;
        }
        let marker = data[pos + 1];
        if marker == 0xFF {
            pos += 1;
            continue;
        }
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            kept.extend_from_slice(&data[pos..pos + 2]);
            pos += 2;
            continue;
        }
        if pos + 4 > data.len() {
            break;
        }
        let segment_len = usize::from(u16::from_be_bytes([data[pos + 2], data[pos + 3]]));
        if segment_len < 2 {
            break;
        }
        let Some(segment_end) = pos.checked_add(2).and_then(|start| start.checked_add(segment_len))
        else {
            break;
        };
        if segment_end > data.len() {
            break;
        }
        let is_exif = marker == 0xE1
            && data
                .get(pos + 4..segment_end)
                .is_some_and(|payload| payload.starts_with(b"Exif\0\0"));
        if !is_exif {
            kept.extend_from_slice(&data[pos..segment_end]);
        }
        pos = segment_end;
    }
    if pos < data.len() {
        kept.extend_from_slice(&data[pos..]);
    }
    *file_buffer = kept;
}

/// Manually injects a TIFF-formatted EXIF block into a JPEG file's APP1 segment.
fn write_jpeg_exif_block(dest_path: &Path, exif_tiff_data: &[u8]) -> Result<(), String> {
    let mut file_buffer =
        fs::read(dest_path).map_err(|e| format!("Failed to read destination JPEG: {e}"))?;

    if file_buffer.len() < 2 || file_buffer[0] != 0xFF || file_buffer[1] != 0xD8 {
        return Err("Destination file is not a valid JPEG".to_string());
    }
    strip_jpeg_exif_segments(&mut file_buffer);

    // Prepare APP1 segment: FF E1 + Length + "Exif\0\0" + TIFF data
    let app1_length = u16::try_from(2 + 6 + exif_tiff_data.len())
        .map_err(|_| "EXIF block exceeds JPEG APP1 size limit".to_string())?;
    let mut app1_segment = Vec::with_capacity(2 + 2 + 6 + exif_tiff_data.len());
    app1_segment.extend_from_slice(&[0xFF, 0xE1]);
    app1_segment.extend_from_slice(&app1_length.to_be_bytes());
    app1_segment.extend_from_slice(b"Exif\0\0");
    app1_segment.extend_from_slice(exif_tiff_data);

    // Reconstruct file: FF D8 + New APP1 + Remainder of file
    let mut output = Vec::with_capacity(file_buffer.len() + app1_segment.len());
    output.extend_from_slice(&file_buffer[..2]);
    output.extend_from_slice(&app1_segment);
    output.extend_from_slice(&file_buffer[2..]);

    fs::write(dest_path, output).map_err(|e| format!("Failed to write destination JPEG: {e}"))
}

type WebpChunk<'a> = ([u8; 4], &'a [u8]);

fn parse_webp_chunks(data: &[u8]) -> Result<Vec<WebpChunk<'_>>, String> {
    if data.len() < 12 || &data[0..4] != b"RIFF" || &data[8..12] != b"WEBP" {
        return Err("Destination file is not a valid WebP".to_string());
    }
    let mut chunks = Vec::new();
    let mut pos = 12usize;
    while pos + 8 <= data.len() {
        let fourcc = [data[pos], data[pos + 1], data[pos + 2], data[pos + 3]];
        let size = usize::try_from(u32::from_le_bytes([
            data[pos + 4],
            data[pos + 5],
            data[pos + 6],
            data[pos + 7],
        ]))
        .map_err(|_| "Invalid WebP chunk size".to_string())?;
        let start = pos + 8;
        let end = start
            .checked_add(size)
            .filter(|end| *end <= data.len())
            .ok_or_else(|| "Truncated WebP chunk".to_string())?;
        chunks.push((fourcc, &data[start..end]));
        let mut next = end;
        if next < data.len() && (size & 1) == 1 {
            next += 1;
        }
        pos = next;
    }
    if chunks.is_empty() {
        return Err("WebP file has no chunks".to_string());
    }
    Ok(chunks)
}

fn parse_vp8_dimensions(payload: &[u8]) -> Result<(u32, u32), String> {
    if payload.len() < 10 || payload[3..6] != [0x9D, 0x01, 0x2A] {
        return Err("Invalid VP8 frame header".to_string());
    }
    let width = u32::from(u16::from_le_bytes([payload[6], payload[7]]) & 0x3FFF);
    let height = u32::from(u16::from_le_bytes([payload[8], payload[9]]) & 0x3FFF);
    if width == 0 || height == 0 {
        return Err("Invalid VP8 dimensions".to_string());
    }
    Ok((width, height))
}

fn parse_vp8l_dimensions(payload: &[u8]) -> Result<(u32, u32, bool), String> {
    if payload.len() < 5 || payload[0] != 0x2F {
        return Err("Invalid VP8L header".to_string());
    }
    let info = u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]);
    let width = (info & 0x3FFF) + 1;
    let height = ((info >> 14) & 0x3FFF) + 1;
    let has_alpha = (info >> 28) & 1 != 0;
    Ok((width, height, has_alpha))
}

fn write_riff_chunk(
    output: &mut Vec<u8>,
    fourcc: &[u8; 4],
    payload: &[u8],
) -> Result<(), String> {
    let size = u32::try_from(payload.len()).map_err(|_| "WebP chunk too large".to_string())?;
    output.extend_from_slice(fourcc);
    output.extend_from_slice(&size.to_le_bytes());
    output.extend_from_slice(payload);
    if payload.len() % 2 == 1 {
        output.push(0);
    }
    Ok(())
}

/// Injects a TIFF-formatted EXIF block into a WebP `EXIF` chunk, converting a
/// simple WebP into the extended format with a VP8X header when needed.
fn write_webp_exif_block(dest_path: &Path, exif_tiff_data: &[u8]) -> Result<(), String> {
    let data = fs::read(dest_path).map_err(|e| format!("Failed to read destination WebP: {e}"))?;
    let chunks = parse_webp_chunks(&data)?;

    let existing_vp8x = chunks
        .iter()
        .find(|(fourcc, _)| *fourcc == *b"VP8X")
        .map(|(_, payload)| *payload);
    let (width, height, mut flags) = if let Some(payload) = existing_vp8x {
        if payload.len() < 10 {
            return Err("Invalid WebP VP8X chunk".to_string());
        }
        let width = 1 + u32::from_le_bytes([payload[4], payload[5], payload[6], 0]);
        let height = 1 + u32::from_le_bytes([payload[7], payload[8], payload[9], 0]);
        (width, height, payload[0])
    } else {
        let (fourcc, payload) = chunks
            .iter()
            .find(|(fourcc, _)| *fourcc == *b"VP8 " || *fourcc == *b"VP8L")
            .ok_or_else(|| "WebP file has no image chunk".to_string())?;
        if *fourcc == *b"VP8 " {
            let (width, height) = parse_vp8_dimensions(payload)?;
            (width, height, 0)
        } else {
            let (width, height, has_alpha) = parse_vp8l_dimensions(payload)?;
            (width, height, if has_alpha { 0x10 } else { 0 })
        }
    };
    flags |= 0x08; // EXIF flag

    let mut output = Vec::with_capacity(data.len() + exif_tiff_data.len() + 32);
    output.extend_from_slice(b"RIFF");
    output.extend_from_slice(&[0u8; 4]);
    output.extend_from_slice(b"WEBP");

    if existing_vp8x.is_none() {
        let mut vp8x = vec![0u8; 10];
        vp8x[0] = flags;
        let width_m1 = width
            .checked_sub(1)
            .map(|value| value & 0x00FF_FFFF)
            .ok_or_else(|| "Invalid WebP width".to_string())?;
        let height_m1 = height
            .checked_sub(1)
            .map(|value| value & 0x00FF_FFFF)
            .ok_or_else(|| "Invalid WebP height".to_string())?;
        vp8x[4..7].copy_from_slice(&width_m1.to_le_bytes()[..3]);
        vp8x[7..10].copy_from_slice(&height_m1.to_le_bytes()[..3]);
        write_riff_chunk(&mut output, b"VP8X", &vp8x)?;
    }

    for (fourcc, payload) in chunks.iter() {
        if *fourcc == *b"EXIF" {
            continue;
        }
        if *fourcc == *b"VP8X" {
            let mut updated = payload.to_vec();
            updated[0] = flags;
            write_riff_chunk(&mut output, b"VP8X", &updated)?;
        } else {
            write_riff_chunk(&mut output, fourcc, payload)?;
        }
    }
    write_riff_chunk(&mut output, b"EXIF", exif_tiff_data)?;

    let riff_size = u32::try_from(output.len() - 8)
        .map_err(|_| "WebP file too large for RIFF header".to_string())?;
    output[4..8].copy_from_slice(&riff_size.to_le_bytes());
    fs::write(dest_path, output).map_err(|e| format!("Failed to write destination WebP: {e}"))
}

/// copy an image to clipboard
pub fn copy_image_to_clipboard(img: DynamicImage) -> bool {
    let (width, height) = img.dimensions();
    let rgba = img.to_rgba8();
    let bytes = rgba.into_raw();

    if let Ok(mut clipboard) = Clipboard::new() {
        let image_data = arboard::ImageData {
            width: width as usize,
            height: height as usize,
            bytes: std::borrow::Cow::Owned(bytes),
        };
        return clipboard.set_image(image_data).is_ok();
    }
    false
}

pub(crate) fn is_heic_path(file_path: &str) -> bool {
    matches!(
        t_utils::get_file_extension(file_path)
            .unwrap_or_default()
            .to_lowercase()
            .as_str(),
        "heic" | "heif" | "hif"
    )
}

fn is_avif_path(file_path: &str) -> bool {
    matches!(
        t_utils::get_file_extension(file_path)
            .unwrap_or_default()
            .to_lowercase()
            .as_str(),
        "avif"
    )
}

pub(crate) fn is_ffmpeg_backed_image_path(file_path: &str) -> bool {
    t_utils::get_file_extension(file_path).is_some_and(|extension| {
        crate::t_common::FFMPEG_BACKED_IMGS
            .iter()
            .any(|item| item.eq_ignore_ascii_case(&extension))
    })
}

fn is_preview_only_document(file_path: &str) -> bool {
    crate::t_affinity::is_affinity_path(file_path)
        || Path::new(file_path)
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("psd"))
}

fn should_generate_preview_for_file(file_path: &str, file_type: i64) -> bool {
    file_type == 3
        || crate::t_libraw::is_tiff_path(file_path)
        || t_jxl::is_jxl_path(file_path)
        || crate::t_affinity::is_affinity_path(file_path)
        || is_heic_path(file_path)
        || is_ffmpeg_backed_image_path(file_path)
        || is_avif_path(file_path)
}

pub(crate) async fn get_editable_preview_bytes(file_path: &str) -> Result<Option<Vec<u8>>, String> {
    if is_preview_only_document(file_path) {
        return Ok(None);
    }
    get_generated_preview_bytes(file_path).await
}

pub(crate) async fn get_editable_raw_bytes(
    path: &str,
    options: RawDisplayOptions,
) -> Result<Vec<u8>, String> {
    t_utils::require_local_content(Path::new(path)).map_err(|e| e.to_string())?;
    let options = RawDisplayOptions {
        prefer_pair: false,
        ..options
    };
    get_raw_preview_cached(path, options, true, None)
        .await
        .map(|(bytes, _, _)| bytes)
}

async fn get_generated_preview_bytes(file_path: &str) -> Result<Option<Vec<u8>>, String> {
    t_utils::require_local_content(Path::new(file_path)).map_err(|e| e.to_string())?;
    let file_type = t_utils::get_file_type(file_path).unwrap_or(0);

    if file_type == 3 {
        return get_raw_preview_image(file_path, RawDisplayOptions::rendered_bright());
    }

    if crate::t_affinity::is_affinity_path(file_path) {
        let path = file_path.to_string();
        return tauri::async_runtime::spawn_blocking(move || crate::t_affinity::preview_png(&path))
            .await
            .map_err(|e| e.to_string());
    }

    if t_jxl::is_jxl_path(file_path) {
        return t_jxl::get_jxl_preview_image(file_path, 4096);
    }

    if crate::t_libraw::is_tiff_path(file_path) {
        return match get_raw_preview_image(file_path, RawDisplayOptions::rendered_bright()) {
            Ok(Some(data)) => Ok(Some(data)),
            _ => {
                #[cfg(target_os = "macos")]
                {
                    get_thumbnail_with_sips(file_path, 4096)
                }
                #[cfg(not(target_os = "macos"))]
                {
                    Ok(None)
                }
            }
        };
    }

    if is_heic_path(file_path) {
        return crate::t_heif::get_heif_preview(
            file_path,
            get_image_orientation(file_path),
            4096,
        );
    }

    if is_ffmpeg_backed_image_path(file_path) {
        return crate::t_video::get_video_thumbnail(file_path, 4096, None, None).await;
    }

    if is_avif_path(file_path) {
        return get_image_thumbnail(file_path, get_image_orientation(file_path), 4096);
    }

    Ok(None)
}

async fn clipboard_preview_png(file_paths: &[String]) -> Option<Vec<u8>> {
    for file_path in file_paths {
        if !t_utils::content_readable(file_path) {
            continue;
        }
        let file_type = t_utils::get_file_type(file_path).unwrap_or(0);
        if file_type != 1 && file_type != 3 {
            continue;
        }
        let img = if should_generate_preview_for_file(file_path, file_type) {
            let Some(preview) = get_generated_preview_bytes(file_path).await.ok().flatten() else {
                continue;
            };
            let Ok(img) = image::load_from_memory(&preview) else {
                continue;
            };
            img
        } else {
            let Ok(img) = image::open(Path::new(file_path)) else {
                continue;
            };
            img
        };
        let mut png = std::io::Cursor::new(Vec::new());
        if img.write_to(&mut png, image::ImageFormat::Png).is_ok() {
            return Some(png.into_inner());
        }
    }
    None
}

pub async fn copy_files_to_clipboard(
    app_handle: &tauri::AppHandle,
    file_paths: Vec<String>,
    files_only: bool,
) -> Result<usize, String> {
    let file_paths = file_paths
        .into_iter()
        // The UI limits copying to 10 content items. RAW+JPEG pairs expand
        // one item into two physical files, so retain both components.
        .take(20)
        .collect::<Vec<_>>();
    if file_paths.is_empty() {
        return Err("No valid files to copy".to_string());
    }
    // Do not silently copy only part of a RAW pair or multi-file selection.
    if let Some(path) = file_paths.iter().find(|path| !Path::new(path).is_file()) {
        return Err(format!("File is unavailable: {path}"));
    }
    // A single-image representation lets paste targets pick pixels instead of
    // the file list. Copy a complete RAW pair as files only.
    let preview = if files_only { None } else { clipboard_preview_png(&file_paths).await };
    crate::t_pasteboard::copy_files_and_image(app_handle, &file_paths, preview.as_deref()).await?;
    Ok(file_paths.len())
}

/// copy an edited image to clipboard
pub async fn copy_edited_image_to_clipboard(params: EditParams) -> bool {
    if let Ok(img) = get_edited_image(&params).await {
        return copy_image_to_clipboard(img);
    }
    false
}

/// Rotate an image by an arbitrary angle (degrees), producing an axis-aligned
/// bounding-box output with transparent corners, using bilinear interpolation.
/// Takes `img` by value and uses `into_rgba8` so an already-RGBA source reuses
/// its buffer instead of allocating a second full-image copy.
pub(crate) fn rotate_arbitrary(img: DynamicImage, angle_deg: f32) -> DynamicImage {
    let angle = angle_deg.to_radians();
    let src = img.into_rgba8();
    let (sw, sh) = (src.width() as f32, src.height() as f32);
    let cos = angle.cos().abs();
    let sin = angle.sin().abs();
    let bb_w = t_utils::px_u32((sw * cos + sh * sin).ceil());
    let bb_h = t_utils::px_u32((sh * cos + sw * sin).ceil());

    let (dw, dh) = (bb_w as f32, bb_h as f32);
    let cos_a = angle.cos();
    let sin_a = angle.sin();

    let mut dst = image::RgbaImage::new(bb_w, bb_h);
    for (x, y, px) in dst.enumerate_pixels_mut() {
        let dx = x as f32 - dw / 2.0;
        let dy = y as f32 - dh / 2.0;
        // Inverse rotation maps this output pixel back into source space.
        let sx = dx * cos_a + dy * sin_a + sw / 2.0;
        let sy = -dx * sin_a + dy * cos_a + sh / 2.0;

        // Anti-aliased edge: up to one pixel outside the source, opacity fades
        // with the distance to it; pixels inside are unchanged.
        let outside = (-sx).max(-sy).max(sx - (sw - 1.0)).max(sy - (sh - 1.0));
        if outside >= 1.0 {
            *px = image::Rgba([0, 0, 0, 0]);
            continue;
        }
        let coverage = (1.0 - outside).min(1.0);
        let sx = sx.clamp(0.0, sw - 1.0);
        let sy = sy.clamp(0.0, sh - 1.0);

        let x0 = t_utils::px_u32(sx.floor());
        let y0 = t_utils::px_u32(sy.floor());
        let x1 = (x0 + 1).min(src.width() - 1);
        let y1 = (y0 + 1).min(src.height() - 1);
        let fx = sx - x0 as f32;
        let fy = sy - y0 as f32;

        let p00 = src.get_pixel(x0, y0).0;
        let p10 = src.get_pixel(x1, y0).0;
        let p01 = src.get_pixel(x0, y1).0;
        let p11 = src.get_pixel(x1, y1).0;

        let mut out = [0u8; 4];
        for i in 0..4 {
            let top = p00[i] as f32 * (1.0 - fx) + p10[i] as f32 * fx;
            let bottom = p01[i] as f32 * (1.0 - fx) + p11[i] as f32 * fx;
            out[i] = t_utils::px_u8((top * (1.0 - fy) + bottom * fy).round());
        }
        out[3] = t_utils::px_u8((out[3] as f32 * coverage).round());
        *px = image::Rgba(out);
    }

    DynamicImage::ImageRgba8(dst)
}

/// Decode a source image upright: formats the `image` crate cannot read
/// (RAW, HEIC, JXL, ...) go through their generated preview, which is already
/// oriented; the others are decoded directly and the EXIF orientation applied.
pub(crate) async fn load_oriented_image(
    file_path: &str,
    orientation: i32,
) -> Result<DynamicImage, String> {
    t_utils::require_local_content(Path::new(file_path)).map_err(|e| e.to_string())?;
    let file_type = t_utils::get_file_type(file_path).unwrap_or(0);
    if crate::t_affinity::is_affinity_path(file_path) {
        let path = file_path.to_string();
        return tauri::async_runtime::spawn_blocking(move || {
            crate::t_affinity::decode_preview(&path)
                .ok_or_else(|| "Missing embedded Affinity preview".to_string())
        })
        .await
        .map_err(|e| e.to_string())?;
    }
    // decoding is CPU-bound: keep it off the async runtime threads
    if should_generate_preview_for_file(file_path, file_type) {
        let preview = get_generated_preview_bytes(file_path)
            .await?
            .ok_or_else(|| "Failed to resolve editable preview image".to_string())?;
        tauri::async_runtime::spawn_blocking(move || {
            image::load_from_memory(&preview)
                .map_err(|e| format!("Failed to decode editable preview image: {e}"))
        })
        .await
        .map_err(|e| format!("Failed to join decode task: {e}"))?
    } else {
        let path = file_path.to_string();
        tauri::async_runtime::spawn_blocking(move || {
            // Prefer the file signature, as File Info does for its format label.
            let img = ImageReader::open(&path)
                .and_then(image::ImageReader::with_guessed_format)
                .map_err(|e| e.to_string())?
                .decode()
                .map_err(|e| e.to_string())?;
            Ok(apply_orientation(img, orientation))
        })
        .await
        .map_err(|e| format!("Failed to join decode task: {e}"))?
    }
}

/// get an edited image
async fn get_edited_image(params: &EditParams) -> Result<DynamicImage, String> {
    if is_preview_only_document(&params.source_file_path) {
        return Err("This document format only supports preview".to_string());
    }
    let mut img = if let Some(options) = params
        .raw_display_options
        .filter(|_| t_utils::get_file_type(&params.source_file_path) == Some(3))
    {
        let bytes = get_editable_raw_bytes(&params.source_file_path, options).await?;
        tauri::async_runtime::spawn_blocking(move || image::load_from_memory(&bytes))
            .await
            .map_err(|err| err.to_string())?
            .map_err(|err| err.to_string())?
    } else {
        load_oriented_image(&params.source_file_path, params.orientation).await?
    };

    // 1. Flip
    if params.flip_horizontal {
        img = img.fliph();
    }
    if params.flip_vertical {
        img = img.flipv();
    }

    // 2. Rotate (90° multiples)
    match params.rotate {
        90 => img = img.rotate90(),
        180 => img = img.rotate180(),
        270 => img = img.rotate270(),
        -90 => img = img.rotate270(),
        -180 => img = img.rotate180(),
        -270 => img = img.rotate90(),
        _ => {}
    }

    // 2b. Arbitrary-angle rotation (straighten), producing an axis-aligned
    // bounding box that the subsequent crop indexes into. Offloaded to a
    // blocking thread: it is a CPU-heavy full-image pass that should not occupy
    // the async executor (matches the project's spawn_blocking convention).
    if params.crop_angle != 0.0 {
        let angle = params.crop_angle;
        img = tauri::async_runtime::spawn_blocking(move || rotate_arbitrary(img, angle))
            .await
            .map_err(|e| format!("Failed to join rotate task: {e}"))?;
    }

    // 3. Crop
    if params.crop.width > 0 && params.crop.height > 0 {
        img = img.crop_imm(
            params.crop.x,
            params.crop.y,
            params.crop.width,
            params.crop.height,
        );
    }

    // 4. Resize
    if let (Some(w), Some(h)) = (params.resize.width, params.resize.height) {
        if w > 0 && h > 0 {
            img = img.resize_exact(w, h, image::imageops::FilterType::Lanczos3);
        }
    }

    // 5. Adjustments & Filters
    // NOTE: These implementations match CSS filter spec so preview == saved result.

    // Brightness: CSS brightness(X%) multiplies each channel by X/100.
    // Frontend sends -100..100, meaning factor = (100 + b) / 100.
    if let Some(b) = params.brightness {
        if b != 0 {
            let factor = (100 + b) as f32 / 100.0;
            let mut rgba = img.to_rgba8();
            for pixel in rgba.pixels_mut() {
                pixel[0] = t_utils::px_u8((pixel[0] as f32 * factor).clamp(0.0, 255.0));
                pixel[1] = t_utils::px_u8((pixel[1] as f32 * factor).clamp(0.0, 255.0));
                pixel[2] = t_utils::px_u8((pixel[2] as f32 * factor).clamp(0.0, 255.0));
            }
            img = DynamicImage::ImageRgba8(rgba);
        }
    }

    // Contrast: CSS contrast(X%) scales deviation from 128 gray by X/100.
    // Frontend sends -100..100, meaning factor = (100 + c) / 100.
    if let Some(c) = params.contrast {
        if c != 0.0 {
            let factor = (100.0 + c) / 100.0;
            let mut rgba = img.to_rgba8();
            for pixel in rgba.pixels_mut() {
                pixel[0] = t_utils::px_u8(((pixel[0] as f32 - 128.0) * factor + 128.0).clamp(0.0, 255.0));
                pixel[1] = t_utils::px_u8(((pixel[1] as f32 - 128.0) * factor + 128.0).clamp(0.0, 255.0));
                pixel[2] = t_utils::px_u8(((pixel[2] as f32 - 128.0) * factor + 128.0).clamp(0.0, 255.0));
            }
            img = DynamicImage::ImageRgba8(rgba);
        }
    }

    // Blur
    if let Some(sigma) = params.blur {
        if sigma > 0.0 {
            img = img.blur(sigma);
        }
    }

    // Hue Rotate
    if let Some(hue) = params.hue_rotate {
        if hue != 0 {
            img = img.huerotate(hue);
        }
    }

    // Saturation
    if let Some(saturation) = params.saturation {
        if (saturation - 1.0).abs() > f32::EPSILON {
            let mut rgba = img.to_rgba8();
            for pixel in rgba.pixels_mut() {
                let r = pixel[0] as f32;
                let g = pixel[1] as f32;
                let b = pixel[2] as f32;

                // Simple saturation: blend pixel with its grayscale value
                // Luma = 0.299 * R + 0.587 * G + 0.114 * B
                let luma = 0.299 * r + 0.587 * g + 0.114 * b;

                let new_r = t_utils::px_u8((luma + saturation * (r - luma)).clamp(0.0, 255.0));
                let new_g = t_utils::px_u8((luma + saturation * (g - luma)).clamp(0.0, 255.0));
                let new_b = t_utils::px_u8((luma + saturation * (b - luma)).clamp(0.0, 255.0));

                pixel[0] = new_r;
                pixel[1] = new_g;
                pixel[2] = new_b;
            }
            img = DynamicImage::ImageRgba8(rgba);
        }
    }

    // Filter
    if let Some(filter) = &params.filter {
        match filter.as_str() {
            "grayscale" => {
                img = DynamicImage::ImageLuma8(img.to_luma8());
            }
            "invert" => {
                img.invert();
            }
            "sepia" => {
                // Manual Sepia implementation since standard image crate might not have it exposed simply
                // Formula:
                // R = (r * 0.393) + (g * 0.769) + (b * 0.189)
                // G = (r * 0.349) + (g * 0.686) + (b * 0.168)
                // B = (r * 0.272) + (g * 0.534) + (b * 0.131)
                let mut rgba = img.to_rgba8();
                for pixel in rgba.pixels_mut() {
                    let r = pixel[0] as f32;
                    let g = pixel[1] as f32;
                    let b = pixel[2] as f32;

                    let new_r = t_utils::px_u8((r * 0.393 + g * 0.769 + b * 0.189).min(255.0));
                    let new_g = t_utils::px_u8((r * 0.349 + g * 0.686 + b * 0.168).min(255.0));
                    let new_b = t_utils::px_u8((r * 0.272 + g * 0.534 + b * 0.131).min(255.0));

                    pixel[0] = new_r;
                    pixel[1] = new_g;
                    pixel[2] = new_b;
                    // alpha unchanged
                }
                img = DynamicImage::ImageRgba8(rgba);
            }
            _ => {}
        }
    }

    Ok(img)
}

#[cfg(target_os = "macos")]
pub fn get_thumbnail_with_sips(
    file_path: &str,
    thumbnail_size: u32,
) -> Result<Option<Vec<u8>>, String> {
    use std::fs;
    use std::process::Command;
    use std::time::{SystemTime, UNIX_EPOCH};

    let temp_dir = std::env::temp_dir();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| format!("System clock error: {}", e))?
        .subsec_nanos();
    let temp_file = temp_dir.join(format!("thumb_{}.jpg", nanos));
    let temp_output = temp_file.to_str().ok_or("Invalid temp path")?;

    let output = Command::new("sips")
        .arg("--resampleHeight")
        .arg(thumbnail_size.to_string())
        .arg("-s")
        .arg("format")
        .arg("jpeg")
        .arg(file_path)
        .arg("--out")
        .arg(temp_output)
        .output()
        .map_err(|e| format!("Failed to run sips: {}", e))?;

    if !output.status.success() {
        return Err(format!(
            "sips failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }

    let data = fs::read(&temp_file).map_err(|e| format!("Failed to read temp file: {}", e))?;
    let _ = fs::remove_file(temp_file);

    Ok(Some(data))
}

#[cfg(target_os = "macos")]
pub fn get_dimensions_with_sips(file_path: &str) -> Result<Option<(u32, u32)>, String> {
    let output = Command::new("sips")
        .arg("-g")
        .arg("pixelWidth")
        .arg("-g")
        .arg("pixelHeight")
        .arg(file_path)
        .output()
        .map_err(|e| format!("Failed to run sips for dimensions: {}", e))?;

    if !output.status.success() {
        return Err(format!(
            "sips dimension probe failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;

    for line in stdout.lines() {
        let line = line.trim();
        if let Some(value) = line.strip_prefix("pixelWidth:") {
            width = value.trim().parse::<u32>().ok();
        } else if let Some(value) = line.strip_prefix("pixelHeight:") {
            height = value.trim().parse::<u32>().ok();
        }
    }

    match (width, height) {
        (Some(width), Some(height)) if width > 0 && height > 0 => Ok(Some((width, height))),
        _ => Ok(None),
    }
}

const FILE_IMAGE_RESULT_CACHE_MAX: usize = 8;

#[derive(Clone)]
struct FileImageCacheEntry {
    signature: (u64, u128),
    prefer_embedded_raw_preview: RawDisplayOptions,
    data: Vec<u8>,
}

struct FileImageResultCache {
    entries: HashMap<String, FileImageCacheEntry>,
    order: VecDeque<String>,
}

impl FileImageResultCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn get(
        &mut self,
        file_path: &str,
        signature: (u64, u128),
        prefer_embedded_raw_preview: RawDisplayOptions,
    ) -> Option<Vec<u8>> {
        let entry = self.entries.get(file_path)?;
        if entry.signature != signature
            || entry.prefer_embedded_raw_preview != prefer_embedded_raw_preview
        {
            self.entries.remove(file_path);
            self.order.retain(|item| item != file_path);
            return None;
        }

        self.order.retain(|item| item != file_path);
        self.order.push_back(file_path.to_string());
        Some(entry.data.clone())
    }

    fn insert(
        &mut self,
        file_path: String,
        signature: (u64, u128),
        prefer_embedded_raw_preview: RawDisplayOptions,
        data: Vec<u8>,
    ) {
        self.entries.insert(
            file_path.clone(),
            FileImageCacheEntry {
                signature,
                prefer_embedded_raw_preview,
                data,
            },
        );
        self.order.retain(|item| item != &file_path);
        self.order.push_back(file_path);

        while self.order.len() > FILE_IMAGE_RESULT_CACHE_MAX {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
    }
}

static FILE_IMAGE_RESULT_CACHE: Lazy<Mutex<FileImageResultCache>> =
    Lazy::new(|| Mutex::new(FileImageResultCache::new()));

/// Read an existing preview without touching an unavailable original or decoding.
pub fn get_cached_preview_bytes(path: &str, options: RawDisplayOptions) -> Option<Vec<u8>> {
    if let Ok(cache) = RAW_PREVIEW_CACHE.lock() {
        if let Some(entry) = cache
            .iter()
            .rev()
            .find(|entry| entry.0 == path && entry.2 == options)
            .or_else(|| cache.iter().rev().find(|entry| entry.0 == path))
        {
            return Some(entry.3 .0.clone());
        }
    }
    FILE_IMAGE_RESULT_CACHE
        .lock()
        .ok()?
        .entries
        .get(path)
        .map(|entry| entry.data.clone())
}

fn get_file_signature(file_path: &str) -> Result<(u64, u128), String> {
    let metadata = fs::metadata(file_path)
        .map_err(|e| format!("Failed to read file metadata for cache: {e}"))?;
    let modified = metadata
        .modified()
        .map_err(|e| format!("Failed to read file modified time for cache: {e}"))?
        .duration_since(UNIX_EPOCH)
        .map_err(|e| format!("Invalid file modified time for cache: {e}"))?
        .as_millis();
    Ok((metadata.len(), modified))
}

pub async fn get_file_image_bytes_cached(
    file_path: &str,
    prefer_embedded_raw_preview: RawDisplayOptions,
) -> Result<Vec<u8>, String> {
    let file_type = t_utils::get_file_type(file_path).unwrap_or(0);
    let cache_signature = if should_generate_preview_for_file(file_path, file_type) {
        Some(get_file_signature(file_path)?)
    } else {
        None
    };

    if let Some(signature) = cache_signature {
        if let Ok(mut cache) = FILE_IMAGE_RESULT_CACHE.lock() {
            if let Some(cached) = cache.get(file_path, signature, prefer_embedded_raw_preview) {
                return Ok(cached);
            }
        }
    }

    t_utils::require_local_content(Path::new(file_path)).map_err(|e| e.to_string())?;
    let image_data = if file_type == 3 {
        get_raw_preview_image(file_path, prefer_embedded_raw_preview)?
            .ok_or_else(|| format!("Failed to resolve RAW preview image: {file_path}"))?
    } else if crate::t_affinity::is_affinity_path(file_path) {
        let path = file_path.to_string();
        tauri::async_runtime::spawn_blocking(move || {
            crate::t_affinity::preview_png(&path).unwrap_or_else(|| {
                include_bytes!("../../src-vite/src/assets/images/image-file.png").to_vec()
            })
        })
        .await
        .map_err(|e| e.to_string())?
    } else if t_jxl::is_jxl_path(file_path) {
        t_jxl::get_jxl_preview_image(file_path, 4096)?
            .ok_or_else(|| format!("Failed to resolve JXL preview image: {file_path}"))?
    } else if is_heic_path(file_path) {
        crate::t_heif::get_heif_preview(file_path, get_image_orientation(file_path), 4096)?
            .ok_or_else(|| format!("Failed to resolve HEIC preview image: {file_path}"))?
    } else if is_ffmpeg_backed_image_path(file_path) {
        crate::t_video::get_video_thumbnail(file_path, 4096, None, None)
            .await?
            .ok_or_else(|| {
                format!(
                    "Failed to resolve FFmpeg-backed preview image: {file_path}"
                )
            })?
    } else if cfg!(target_os = "linux") && is_avif_path(file_path) {
        get_image_thumbnail(file_path, get_image_orientation(file_path), 4096)?
            .ok_or_else(|| format!("Failed to resolve AVIF preview image: {file_path}"))?
    } else if crate::t_libraw::is_tiff_path(file_path) {
        match get_raw_preview_image(file_path, RawDisplayOptions::rendered_bright()) {
            Ok(Some(data)) => data,
            _ => tokio::fs::read(file_path)
                .await
                .map_err(|e| format!("Failed to read the image: {e}"))?,
        }
    } else {
        tokio::fs::read(file_path)
            .await
            .map_err(|e| format!("Failed to read the image: {e}"))?
    };

    if let Some(signature) = cache_signature {
        if let Ok(mut cache) = FILE_IMAGE_RESULT_CACHE.lock() {
            cache.insert(
                file_path.to_string(),
                signature,
                prefer_embedded_raw_preview,
                image_data.clone(),
            );
        }
    }

    Ok(image_data)
}

fn get_embedded_preview(path: &str) -> Option<Vec<u8>> {
    if let Ok(Some(data)) = t_libraw::get_embedded_raw_preview_image(path) {
        return Some(data);
    }
    // DNG 1.7 stores embedded RGB previews as JPEG XL. LibRaw without the
    // Adobe DNG SDK cannot read those preview IFDs, but jxl-oxide can.
    if let Some(data) = crate::t_dng_preview::get_embedded_jxl_preview(path) {
        if let Ok(Some(jpeg)) = crate::t_jxl::get_jxl_preview_from_bytes(&data, 4096) {
            return Some(jpeg);
        }
    }
    // Some cameras expose previews that LibRaw cannot extract. Preserve the
    // existing JPEG extraction fallback, with accurate source metadata.
    if let Ok(Some(preview)) = select_embedded_jpeg_for_preview(path) {
        let (raw_width, raw_height, _) = t_libraw::get_raw_dimensions_with_flip(path).unwrap_or((1024, 512, 0));
        if t_libraw::embedded_preview_is_large_enough(preview.width, preview.height, raw_width, raw_height)
            && let Ok(image) = image::load_from_memory(&preview.data) {
            let image = apply_orientation(image, preview.orientation);
            let data = crate::t_jpeg::encode_rgb8(&image.to_rgb8(), 85).ok()?;
            return Some(data);
        }
    }
    None
}

fn get_raw_preview_with_source(path: &str, options: RawDisplayOptions, full_size: bool) -> Result<RawPreviewResult, String> {
    if options.embedded() {
        if let Some(data) = get_embedded_preview(path) {
            return Ok((data, "embedded", false));
        }
    }
    let rendered = RawDisplayOptions { mode: crate::t_raw_display::RawPreviewMode::Rendered, ..options };
    match t_libraw::get_raw_preview_with_size(path, rendered, full_size) {
        Ok((data, source, _)) => Ok((data, source, options.embedded())),
        Err(error) => {
            if !options.embedded() {
                if let Some(data) = get_embedded_preview(path) {
                    return Ok((data, "embedded", false));
                }
            }
            // Thumbnail and editing paths also accept files whose contents do
            // not match their RAW extension. Keep browsing's final fallback.
            let image = ImageReader::open(path).ok()
                .and_then(|reader| reader.with_guessed_format().ok())
                .and_then(|reader| reader.decode().ok());
            if let Some(image) = image {
                let data = resize_dynamic_image_to_jpeg(image, get_image_orientation(path), 4096)?;
                return Ok((data, "image", false));
            }
            match get_raw_preview_fallback_image(path)? {
                Some(data) => Ok((data, "image", false)),
                None => Err(error),
            }
        },
    }
}

// Keep decoder work off the async runtime and bound concurrent full RAW previews.
type RawPreviewResult = (Vec<u8>, &'static str, bool);
type RawPreviewEntry = (String, (u64, u128), RawDisplayOptions, RawPreviewResult, bool);
type PreviewPermits = Vec<std::sync::Arc<tokio::sync::Semaphore>>;
static RAW_PREVIEW_CACHE: Lazy<Mutex<VecDeque<RawPreviewEntry>>> = Lazy::new(|| Mutex::new(VecDeque::new()));
static RAW_PREVIEW_PERMITS: Lazy<PreviewPermits> = Lazy::new(|| (0..2).map(|_| std::sync::Arc::new(tokio::sync::Semaphore::new(1))).collect());
static RAW_PREVIEW_LOCKS: Lazy<Vec<tokio::sync::Mutex<()>>> = Lazy::new(|| (0..64).map(|_| tokio::sync::Mutex::new(())).collect());
static RAW_PREVIEW_REQUESTS: Lazy<Mutex<HashMap<String, std::sync::Weak<std::sync::atomic::AtomicBool>>>> = Lazy::new(|| Mutex::new(HashMap::new()));

pub fn register_raw_preview_request(viewer: &str) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
    let active = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    if let Ok(mut requests) = RAW_PREVIEW_REQUESTS.lock() {
        requests.retain(|_, request| request.strong_count() > 0);
        if let Some(previous) = requests.insert(viewer.to_string(), std::sync::Arc::downgrade(&active)).and_then(|request| request.upgrade()) {
            previous.store(false, std::sync::atomic::Ordering::Relaxed);
        }
    }
    active
}

fn raw_preview_disk_path(path: &str, signature: (u64, u128), options: RawDisplayOptions, full_size: bool) -> Result<std::path::PathBuf, String> {
    let key = blake3::hash(format!("raw-preview-v6:{}:{path}:{signature:?}:{options:?}:{full_size}", options.cache_tag()).as_bytes());
    Ok(crate::t_config::get_app_cache_dir()?.join("raw-previews").join(key.to_hex().as_str()))
}

fn read_raw_preview_disk(path: &std::path::Path) -> Option<RawPreviewResult> {
    let bytes = fs::read(path).ok()?;
    let source = match *bytes.first()? { 1 => "embedded", 2 => "rendered", 3 => "brightened", 4 => "image", _ => return None };
    let unavailable = *bytes.get(1)? != 0;
    let data = bytes.get(2..)?;
    if !data.starts_with(&[0xff, 0xd8]) || !data.ends_with(&[0xff, 0xd9]) { return None; }
    Some((data.to_vec(), source, unavailable))
}

fn write_raw_preview_disk(path: &std::path::Path, result: &RawPreviewResult) {
    let Some(dir) = path.parent() else { return; };
    if fs::create_dir_all(dir).is_err() { return; }
    let mut bytes = vec![match result.1 { "embedded" => 1, "brightened" => 3, "image" => 4, _ => 2 }, result.2 as u8];
    bytes.extend_from_slice(&result.0);
    let temp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    if fs::write(&temp, bytes).is_ok() { let _ = fs::rename(&temp, path); }
    let _ = fs::remove_file(&temp);
    let mut entries: Vec<_> = fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|entry| {
        if entry.path().extension().is_some() { return None; }
        let meta = entry.metadata().ok()?;
        Some((entry.path(), meta.len(), meta.modified().ok()?))
    }).collect();
    let mut size: u64 = entries.iter().map(|entry| entry.1).sum();
    entries.sort_by_key(|entry| entry.2);
    for (file, len, _) in entries {
        if size <= 512 * 1024 * 1024 { break; }
        if fs::remove_file(file).is_ok() { size = size.saturating_sub(len); }
    }
}

pub async fn get_raw_preview_cached(path: &str, options: RawDisplayOptions, full_size: bool, active: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>) -> Result<RawPreviewResult, String> {
    let signature = get_file_signature(path)?;
    let disk = raw_preview_disk_path(path, signature, options, full_size).ok();
    let hash = blake3::hash(format!("{path}:{options:?}:{full_size}").as_bytes());
    let _request = RAW_PREVIEW_LOCKS[hash.as_bytes()[0] as usize % 64].lock().await;
    let check_active = || {
        if active.as_ref().is_some_and(|active| !active.load(std::sync::atomic::Ordering::Relaxed)) {
            Err("RAW preview superseded".to_string())
        } else { Ok(()) }
    };
    check_active()?;
    if let Ok(cache) = RAW_PREVIEW_CACHE.lock() {
        if let Some(entry) = cache.iter().find(|entry| entry.0 == path && entry.1 == signature && entry.2 == options && entry.4 == full_size) {
            return Ok(entry.3.clone());
        }
    }
    let cached = if let Some(disk) = disk.clone() {
        tauri::async_runtime::spawn_blocking(move || read_raw_preview_disk(&disk)).await.map_err(|e| e.to_string())?
    } else { None };
    let result = if let Some(cached) = cached { cached } else {
        let permit = RAW_PREVIEW_PERMITS[full_size as usize].clone().acquire_owned().await.map_err(|e| e.to_string())?;
        check_active()?;
        let path = path.to_string();
        tauri::async_runtime::spawn_blocking(move || {
            let _permit = permit;
            t_utils::require_local_content(Path::new(&path)).map_err(|e| e.to_string())?;
            let result = get_raw_preview_with_source(&path, options, full_size)?;
            if options.embedded() || result.1 != "embedded" {
                if let Some(disk) = disk { write_raw_preview_disk(&disk, &result); }
            }
            Ok::<_, String>(result)
        }).await.map_err(|e| e.to_string())??
    };
    if !options.embedded() && result.1 == "embedded" { return Ok(result); }
    if let Ok(mut cache) = RAW_PREVIEW_CACHE.lock() {
        cache.retain(|entry| entry.0 != path || (entry.1 == signature && (entry.2 != options || entry.4 != full_size)));
        cache.push_back((path.to_string(), signature, options, result.clone(), full_size));
        while cache.len() > 8 { cache.pop_front(); }
    }
    Ok(result)
}

#[cfg(test)]
mod offline_preview_tests {
    use super::*;

    #[test]
    fn raw_preview_disk_cache_invalidates_legacy_orientation_results() {
        let path = "/fixture/pentax/sample.pef";
        let signature = (123, 456);
        let options = RawDisplayOptions::default();
        let legacy = blake3::hash(format!("raw-preview-v6:{path}:{signature:?}:{options:?}:false").as_bytes());
        let current = raw_preview_disk_path(path, signature, options, false).unwrap();
        assert_ne!(current.file_name().unwrap().to_str().unwrap(), legacy.to_hex().as_str());
        assert_ne!(current, raw_preview_disk_path(path, signature, options, true).unwrap());
        assert_ne!(current, raw_preview_disk_path(path, signature, RawDisplayOptions::rendered_bright(), false).unwrap());
    }

    #[test]
    #[ignore = "requires LAP_RAW_ORIENTATION_MANIFEST listing local RAW samples"]
    fn raw_fixture_batch_orientation() {
        let manifest = std::env::var("LAP_RAW_ORIENTATION_MANIFEST").unwrap();
        let output = std::env::temp_dir().join("lap-raw-orientation");
        fs::create_dir_all(&output).unwrap();
        for path in fs::read_to_string(manifest).unwrap().lines() {
            let name = Path::new(path).file_name().unwrap().to_str().unwrap();
            println!("FILE {name}, type={:?}, EXIF={}", t_utils::get_file_type(path), get_image_orientation(path));
            t_libraw::inspect_raw_fixture_orientation(path);
            for mode in [crate::t_raw_display::RawPreviewMode::Embedded, crate::t_raw_display::RawPreviewMode::Rendered] {
                let options = RawDisplayOptions { mode, prefer_pair: false, auto_bright: false };
                let thumb = if t_utils::get_file_type(path) == Some(3) {
                    get_raw_thumbnail(path, get_image_orientation(path), 512, options)
                } else { get_image_thumbnail(path, get_image_orientation(path), 512) }.unwrap().unwrap();
                let (preview, source) = if t_utils::get_file_type(path) == Some(3) {
                    let (data, source, _) = get_raw_preview_with_source(path, options, false).unwrap();
                    (data, source)
                } else { (tauri::async_runtime::block_on(get_file_image_bytes_cached(path, options)).unwrap(), "tiff") };
                let a = image::load_from_memory(&thumb).unwrap();
                let b = image::load_from_memory(&preview).unwrap();
                println!("  {mode:?}: thumb={}x{} preview={}x{} source={source}",a.width(),a.height(),b.width(),b.height());
                assert_eq!(a.width() > a.height(), b.width() > b.height(), "{name}: {mode:?} orientation differs");
                fs::write(output.join(format!("{name}-{mode:?}-thumb.jpg")), thumb).unwrap();
                fs::write(output.join(format!("{name}-{mode:?}-preview.jpg")), preview).unwrap();
            }
        }
    }

    #[test]
    #[ignore = "requires LAP_RAW_PREVIEW_FIXTURE pointing to a portrait Nikon E5700 NEF"]
    fn nikon_e5700_thumbnail_matches_preview_orientation() {
        let path = std::env::var("LAP_RAW_PREVIEW_FIXTURE").unwrap();
        for mode in [crate::t_raw_display::RawPreviewMode::Embedded, crate::t_raw_display::RawPreviewMode::Rendered] {
            let options = RawDisplayOptions { mode, prefer_pair: false, auto_bright: false };
            let thumbnail = get_raw_thumbnail(&path, get_image_orientation(&path), 512, options).unwrap().unwrap();
            let thumbnail_image = image::load_from_memory(&thumbnail).unwrap();
            let (preview, source, _) = get_raw_preview_with_source(&path, options, false).unwrap();
            let preview_image = image::load_from_memory(&preview).unwrap();
            println!("{mode:?}: thumbnail {}x{}, preview {}x{} ({source})",
                thumbnail_image.width(), thumbnail_image.height(), preview_image.width(), preview_image.height());
            assert!(preview_image.height() > preview_image.width());
            assert!(thumbnail_image.height() > thumbnail_image.width());
        }
    }

    #[test]
    #[ignore = "requires LAP_RAW_PREVIEW_FIXTURE pointing to an unsupported RAW file"]
    fn editable_raw_preview_falls_back_to_embedded_pixels() {
        let path = std::env::var("LAP_RAW_PREVIEW_FIXTURE").unwrap();
        assert!(t_libraw::get_raw_preview_image(&path, RawDisplayOptions::rendered_bright()).is_err());
        let embedded = get_embedded_preview(&path).expect("embedded preview must be available");
        let editing = tauri::async_runtime::block_on(get_generated_preview_bytes(&path))
            .unwrap().unwrap();
        let image = image::load_from_memory(&editing).unwrap();
        println!("Editable embedded preview: {} × {}", image.width(), image.height());
        assert_eq!(editing, embedded);
        // Export/crop must decode the same oriented pixels as the editing preview.
        let export = tauri::async_runtime::block_on(load_oriented_image(&path, 1)).unwrap();
        assert_eq!(export.to_rgb8(), image.to_rgb8());
    }

    #[test]
    fn editable_png_with_jpeg_extension_uses_file_signature() {
        let dir = std::env::temp_dir().join(format!("lap-edit-format-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sample.jpg");
        let pixels = image::RgbaImage::from_pixel(4, 3, image::Rgba([60, 120, 180, 128]));
        pixels.save_with_format(&path, ImageFormat::Png).unwrap();

        let result = tauri::async_runtime::block_on(load_oriented_image(path.to_str().unwrap(), 1));
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(result.unwrap().into_rgba8(), pixels);
    }

    #[test]
    fn raw_extension_with_jpeg_contents_uses_generic_preview_fallback() {
        let dir = std::env::temp_dir().join(format!("lap-raw-fallback-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let pixels = image::RgbImage::from_pixel(32, 24, image::Rgb([60, 120, 180]));
        let jpeg = crate::t_jpeg::encode_rgb8(&pixels, 85).unwrap();
        for extension in ["nef", "cr2"] {
            let path = dir.join(format!("sample.{extension}"));
            fs::write(&path, &jpeg).unwrap();
            let path = path.to_str().unwrap();
            for mode in [crate::t_raw_display::RawPreviewMode::Embedded, crate::t_raw_display::RawPreviewMode::Rendered] {
                let options = RawDisplayOptions { mode, auto_bright: true, prefer_pair: false };
                for full_size in [false, true] {
                    let (data, source, unavailable) = get_raw_preview_with_source(path, options, full_size).unwrap();
                    let decoded = image::load_from_memory(&data).unwrap();
                    assert_eq!((decoded.width(), decoded.height()), (32, 24));
                    assert_eq!(source, "image");
                    assert!(!unavailable);
                }
            }
            fs::write(path, b"not an image").unwrap();
            assert!(get_raw_preview_with_source(path, RawDisplayOptions::rendered_bright(), false).is_err());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn raw_disk_cache_preserves_source_and_rejects_incomplete_data() {
        let viewer = uuid::Uuid::new_v4().to_string();
        let previous = register_raw_preview_request(&viewer);
        let current = register_raw_preview_request(&viewer);
        assert!(!previous.load(std::sync::atomic::Ordering::Relaxed));
        assert!(current.load(std::sync::atomic::Ordering::Relaxed));
        let dir = std::env::temp_dir().join(format!("lap-raw-cache-{}", uuid::Uuid::new_v4()));
        let path = dir.join("preview");
        let pixels = image::RgbImage::new(2, 2);
        let jpeg = crate::t_jpeg::encode_rgb8(&pixels, 85).unwrap();
        for source in ["embedded", "rendered", "brightened", "image"] {
            let result = (jpeg.clone(), source, source != "embedded");
            write_raw_preview_disk(&path, &result);
            assert_eq!(read_raw_preview_disk(&path), Some(result));
        }
        fs::write(&path, [2, 0, 0xff, 0xd8]).unwrap();
        assert!(read_raw_preview_disk(&path).is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn offline_preview_reads_existing_pixels_without_source_metadata_or_regeneration() {
        let path = format!("/lap-test-unmounted-volume/{}.raw", uuid::Uuid::new_v4());
        assert!(!std::path::Path::new(&path).exists());
        let options = RawDisplayOptions::default();
        assert!(get_cached_preview_bytes(&path, options).is_none());
        FILE_IMAGE_RESULT_CACHE.lock().unwrap().insert(
            path.clone(),
            (3, 123),
            options,
            vec![1, 2, 3],
        );
        assert_eq!(
            get_cached_preview_bytes(&path, options),
            Some(vec![1, 2, 3])
        );
        // Offline browsing may use an existing preview from a different RAW mode.
        assert_eq!(
            get_cached_preview_bytes(&path, RawDisplayOptions::rendered_bright()),
            Some(vec![1, 2, 3])
        );
        RAW_PREVIEW_CACHE.lock().unwrap().push_back((
            path.clone(),
            (3, 123),
            options,
            (vec![4, 5, 6], "embedded", false),
            false,
        ));
        assert_eq!(
            get_cached_preview_bytes(&path, options),
            Some(vec![4, 5, 6])
        );
        assert_eq!(
            get_cached_preview_bytes(&path, RawDisplayOptions::rendered_bright()),
            Some(vec![4, 5, 6])
        );
        let mut cache = FILE_IMAGE_RESULT_CACHE.lock().unwrap();
        cache.entries.remove(&path);
        cache.order.retain(|entry| entry != &path);
        RAW_PREVIEW_CACHE
            .lock()
            .unwrap()
            .retain(|entry| entry.0 != path);
    }
}

#[cfg(test)]
mod edit_metadata_tests {
    use super::*;

    fn encode_test_exif_tiff() -> Vec<u8> {
        encode_test_exif_tiff_with_endian(true)
    }

    fn encode_test_exif_tiff_with_endian(little_endian: bool) -> Vec<u8> {
        let make = exif::Field {
            tag: Tag::Make,
            ifd_num: In::PRIMARY,
            value: exif::Value::Ascii(vec![b"LapCam\0".to_vec()]),
        };
        let model = exif::Field {
            tag: Tag::Model,
            ifd_num: In::PRIMARY,
            value: exif::Value::Ascii(vec![b"Test1\0".to_vec()]),
        };
        let orientation = exif::Field {
            tag: Tag::Orientation,
            ifd_num: In::PRIMARY,
            value: exif::Value::Short(vec![6]),
        };
        let exposure = exif::Field {
            tag: Tag::ExposureTime,
            ifd_num: In::PRIMARY,
            value: exif::Value::Rational(vec![exif::Rational { num: 1, denom: 250 }]),
        };
        let f_number = exif::Field {
            tag: Tag::FNumber,
            ifd_num: In::PRIMARY,
            value: exif::Value::Rational(vec![exif::Rational { num: 28, denom: 10 }]),
        };
        let focal_length = exif::Field {
            tag: Tag::FocalLength,
            ifd_num: In::PRIMARY,
            value: exif::Value::Rational(vec![exif::Rational { num: 50, denom: 1 }]),
        };
        let iso = exif::Field {
            tag: Tag::PhotographicSensitivity,
            ifd_num: In::PRIMARY,
            value: exif::Value::Short(vec![400]),
        };
        let mut writer = exif::experimental::Writer::new();
        for field in [&make, &model, &orientation, &exposure, &f_number, &focal_length, &iso] {
            writer.push_field(field);
        }
        let mut cursor = Cursor::new(Vec::new());
        writer.write(&mut cursor, little_endian).unwrap();
        cursor.into_inner()
    }

    fn encode_fields_tiff(fields: &[exif::Field], little_endian: bool) -> Vec<u8> {
        let mut writer = exif::experimental::Writer::new();
        for field in fields {
            writer.push_field(field);
        }
        let mut cursor = Cursor::new(Vec::new());
        writer.write(&mut cursor, little_endian).unwrap();
        cursor.into_inner()
    }

    fn app1_exif_segment(tiff: &[u8]) -> Vec<u8> {
        let length = u16::try_from(2 + 6 + tiff.len()).unwrap();
        let mut segment = Vec::with_capacity(2 + 2 + 6 + tiff.len());
        segment.extend_from_slice(&[0xFF, 0xE1]);
        segment.extend_from_slice(&length.to_be_bytes());
        segment.extend_from_slice(b"Exif\0\0");
        segment.extend_from_slice(tiff);
        segment
    }

    fn insert_after_soi(jpeg: &[u8], segments: &[u8]) -> Vec<u8> {
        let mut output = Vec::with_capacity(jpeg.len() + segments.len());
        output.extend_from_slice(&jpeg[..2]);
        output.extend_from_slice(segments);
        output.extend_from_slice(&jpeg[2..]);
        output
    }

    fn count_jpeg_exif_segments(data: &[u8]) -> usize {
        data.windows(10)
            .filter(|window| window[0] == 0xFF && window[1] == 0xE1 && &window[4..10] == b"Exif\0\0")
            .count()
    }

    fn build_webp(chunks: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
        let mut output = Vec::new();
        output.extend_from_slice(b"RIFF");
        output.extend_from_slice(&[0u8; 4]);
        output.extend_from_slice(b"WEBP");
        for (fourcc, payload) in chunks {
            write_riff_chunk(&mut output, fourcc, payload).unwrap();
        }
        let size = u32::try_from(output.len() - 8).unwrap();
        output[4..8].copy_from_slice(&size.to_le_bytes());
        output
    }

    fn exif_text(exif: &exif::Exif, tag: Tag) -> Option<String> {
        match &exif.get_field(tag, In::PRIMARY)?.value {
            exif::Value::Ascii(values) => values
                .first()
                .map(|value| String::from_utf8_lossy(value).trim_end_matches('\0').to_string()),
            _ => None,
        }
    }

    fn read_exif_file(path: &Path) -> exif::Exif {
        let file = File::open(path).unwrap();
        let mut reader = BufReader::new(file);
        Reader::new().read_from_container(&mut reader).unwrap()
    }

    fn save_base(path: &Path, format: ImageFormat) {
        let pixels = image::RgbImage::from_pixel(8, 6, image::Rgb([60, 120, 180]));
        pixels.save_with_format(path, format).unwrap();
    }

    #[test]
    fn fallback_capture_settings_read_malformed_tolerant_tiff() {
        let dir = std::env::temp_dir().join(format!("lap-capture-fallback-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("sample.jpg");
        save_base(&source, ImageFormat::Jpeg);
        write_jpeg_exif_block(&source, &encode_test_exif_tiff()).unwrap();

        let settings = read_capture_settings_fallback(source.to_str().unwrap());
        assert_eq!(settings.exposure_time.as_deref(), Some("1/250 s"));
        assert_eq!(settings.f_number.as_deref(), Some("f/2.8"));
        assert_eq!(settings.focal_length.as_deref(), Some("50 mm"));
        assert_eq!(settings.iso_speed.as_deref(), Some("400"));

        // Truncated/invalid pointers must not panic.
        let malformed = parse_capture_settings_from_tiff(&[
            0x49, 0x49, 0x2A, 0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00,
        ]);
        assert!(malformed.exposure_time.is_none());
        assert!(malformed.f_number.is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn metadata_copy_round_trips_through_jpeg_and_webp() {
        let dir = std::env::temp_dir().join(format!("lap-edit-metadata-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let source_jpg = dir.join("source.jpg");
        save_base(&source_jpg, ImageFormat::Jpeg);
        write_jpeg_exif_block(&source_jpg, &encode_test_exif_tiff()).unwrap();

        let dest_jpg = dir.join("out.jpg");
        save_base(&dest_jpg, ImageFormat::Jpeg);
        copy_metadata_to_output(&source_jpg, &dest_jpg).unwrap();
        let jpeg_exif = read_exif_file(&dest_jpg);
        assert_eq!(exif_text(&jpeg_exif, Tag::Make).as_deref(), Some("LapCam"));
        assert_eq!(exif_text(&jpeg_exif, Tag::Model).as_deref(), Some("Test1"));
        assert!(jpeg_exif.get_field(Tag::Orientation, In::PRIMARY).is_none());

        // Copying twice must replace the existing APP1 Exif block instead of
        // stacking a duplicate segment.
        copy_metadata_to_output(&source_jpg, &dest_jpg).unwrap();
        let jpeg_exif = read_exif_file(&dest_jpg);
        assert_eq!(exif_text(&jpeg_exif, Tag::Make).as_deref(), Some("LapCam"));
        assert_eq!(count_jpeg_exif_segments(&fs::read(&dest_jpg).unwrap()), 1);

        let dest_webp = dir.join("out.webp");
        save_base(&dest_webp, ImageFormat::WebP);
        copy_metadata_to_output(&source_jpg, &dest_webp).unwrap();
        let decoded = image::open(&dest_webp).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (8, 6));
        let webp_exif = read_exif_file(&dest_webp);
        assert_eq!(exif_text(&webp_exif, Tag::Make).as_deref(), Some("LapCam"));
        assert_eq!(exif_text(&webp_exif, Tag::Model).as_deref(), Some("Test1"));
        assert!(webp_exif.get_field(Tag::Orientation, In::PRIMARY).is_none());

        // WebP as source must also be readable when saving edits as JPEG.
        let from_webp_jpg = dir.join("from-webp.jpg");
        save_base(&from_webp_jpg, ImageFormat::Jpeg);
        copy_metadata_to_output(&dest_webp, &from_webp_jpg).unwrap();
        let from_webp_exif = read_exif_file(&from_webp_jpg);
        assert_eq!(exif_text(&from_webp_exif, Tag::Make).as_deref(), Some("LapCam"));

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn capture_settings_fallback_handles_endianness_and_multiple_exif_segments() {
        let dir = std::env::temp_dir().join(format!("lap-capture-more-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        // Big-endian TIFF header.
        let big_endian = dir.join("big-endian.jpg");
        save_base(&big_endian, ImageFormat::Jpeg);
        let base = fs::read(&big_endian).unwrap();
        let with_big = insert_after_soi(
            &base,
            &app1_exif_segment(&encode_test_exif_tiff_with_endian(false)),
        );
        fs::write(&big_endian, with_big).unwrap();
        let settings = read_capture_settings_fallback(big_endian.to_str().unwrap());
        assert_eq!(settings.exposure_time.as_deref(), Some("1/250 s"));
        assert_eq!(settings.iso_speed.as_deref(), Some("400"));

        // First APP1 Exif segment is corrupt, second one is valid.
        let multi = dir.join("multi-segment.jpg");
        save_base(&multi, ImageFormat::Jpeg);
        let base = fs::read(&multi).unwrap();
        let mut segments = app1_exif_segment(b"BAD!");
        segments.extend_from_slice(&app1_exif_segment(&encode_test_exif_tiff()));
        fs::write(&multi, insert_after_soi(&base, &segments)).unwrap();
        assert_eq!(
            read_capture_settings_fallback(multi.to_str().unwrap())
                .f_number
                .as_deref(),
            Some("f/2.8")
        );

        // Broken marker chain: the 128 KB byte scan must skip a bad Exif
        // candidate and still find the following valid TIFF block.
        let raw_fallback = dir.join("raw-fallback.jpg");
        let mut raw_bytes = vec![0xFF, 0xD8, 0x00];
        raw_bytes.extend_from_slice(b"Exif\0\0BAD!");
        raw_bytes.extend_from_slice(b"Exif\0\0");
        raw_bytes.extend_from_slice(&encode_test_exif_tiff());
        fs::write(&raw_fallback, raw_bytes).unwrap();
        let settings = read_capture_settings_fallback(raw_fallback.to_str().unwrap());
        assert_eq!(settings.focal_length.as_deref(), Some("50 mm"));

        // A self-referencing ExifIFD pointer must terminate.
        let loop_tiff = [
            0x49, 0x49, 0x2A, 0x00, 0x08, 0x00, 0x00, 0x00, 0x01, 0x00, 0x69, 0x87, 0x04, 0x00,
            0x01, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        let looped = parse_capture_settings_from_tiff(&loop_tiff);
        assert!(looped.exposure_time.is_none());
        assert!(looped.iso_speed.is_none());

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn metadata_copy_uses_permissive_reader_for_malformed_jpeg_container() {
        let dir = std::env::temp_dir().join(format!("lap-malformed-meta-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("source.jpg");
        save_base(&source, ImageFormat::Jpeg);
        write_jpeg_exif_block(&source, &encode_test_exif_tiff()).unwrap();

        let malformed_path = dir.join("malformed.jpg");
        // Strict JPEG parsing stops at EOI before it sees the EXIF payload;
        // the permissive byte scanner must still recover it.
        let mut malformed = vec![0xFF, 0xD8, 0xFF, 0xD9];
        malformed.extend_from_slice(b"Exif\0\0");
        malformed.extend_from_slice(&encode_test_exif_tiff());
        fs::write(&malformed_path, malformed).unwrap();

        let strict = Reader::new().read_from_container(&mut BufReader::new(
            File::open(&malformed_path).unwrap(),
        ));
        assert!(strict.is_err(), "malformed JPEG must exercise fallback");

        let dest = dir.join("out.jpg");
        save_base(&dest, ImageFormat::Jpeg);
        copy_metadata_to_output(&malformed_path, &dest).unwrap();
        let exif = read_exif_file(&dest);
        assert_eq!(exif_text(&exif, Tag::Make).as_deref(), Some("LapCam"));
        assert_eq!(exif_text(&exif, Tag::Model).as_deref(), Some("Test1"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn metadata_copy_preserves_jpeg_app_segments() {
        let dir = std::env::temp_dir().join(format!("lap-jpeg-segments-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("source.jpg");
        save_base(&source, ImageFormat::Jpeg);
        write_jpeg_exif_block(&source, &encode_test_exif_tiff()).unwrap();

        let dest = dir.join("out.jpg");
        save_base(&dest, ImageFormat::Jpeg);
        let payload = b"LapKeepMe";
        let mut app2 = Vec::new();
        app2.extend_from_slice(&[0xFF, 0xE2]);
        let app2_len = u16::try_from(2 + payload.len()).unwrap();
        app2.extend_from_slice(&app2_len.to_be_bytes());
        app2.extend_from_slice(payload);
        let base = fs::read(&dest).unwrap();
        fs::write(&dest, insert_after_soi(&base, &app2)).unwrap();

        copy_metadata_to_output(&source, &dest).unwrap();
        copy_metadata_to_output(&source, &dest).unwrap();
        let result = fs::read(&dest).unwrap();
        assert!(result
            .windows(payload.len())
            .any(|window| window == payload));
        assert_eq!(count_jpeg_exif_segments(&result), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn metadata_copy_handles_webp_extended_chunks_and_alpha() {
        let dir = std::env::temp_dir().join(format!("lap-webp-chunks-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("source.jpg");
        save_base(&source, ImageFormat::Jpeg);
        write_jpeg_exif_block(&source, &encode_test_exif_tiff()).unwrap();

        // Extended WebP that already has VP8X flags, XMP, ICCP and an old EXIF.
        let extended = dir.join("extended.webp");
        save_base(&extended, ImageFormat::WebP);
        let base_chunks_data = fs::read(&extended).unwrap();
        let base_chunks = parse_webp_chunks(&base_chunks_data).unwrap();
        let mut chunks: Vec<([u8; 4], Vec<u8>)> = Vec::new();
        let mut vp8x = vec![0u8; 10];
        vp8x[0] = 0x24; // ICCP + XMP flags already set
        vp8x[4..7].copy_from_slice(&7u32.to_le_bytes()[..3]);
        vp8x[7..10].copy_from_slice(&5u32.to_le_bytes()[..3]);
        chunks.push((*b"VP8X", vp8x));
        for (fourcc, payload) in base_chunks {
            if fourcc == *b"VP8X" {
                continue;
            }
            chunks.push((fourcc, payload.to_vec()));
        }
        chunks.push((*b"XMP ", b"<xmp>keep</xmp>".to_vec()));
        chunks.push((*b"ICCP", b"icc-keep".to_vec()));
        chunks.push((*b"EXIF", b"old-exif".to_vec()));
        fs::write(&extended, build_webp(&chunks)).unwrap();

        copy_metadata_to_output(&source, &extended).unwrap();
        let after_data = fs::read(&extended).unwrap();
        let after = parse_webp_chunks(&after_data).unwrap();
        assert_eq!(
            after
                .iter()
                .filter(|(fourcc, _)| *fourcc == *b"VP8X")
                .count(),
            1
        );
        let vp8x_payload = after
            .iter()
            .find(|(fourcc, _)| *fourcc == *b"VP8X")
            .map(|(_, payload)| *payload)
            .unwrap();
        assert_eq!(vp8x_payload[0] & 0x08, 0x08);
        assert_eq!(vp8x_payload[0] & 0x24, 0x24);
        let xmp = after
            .iter()
            .find(|(fourcc, _)| *fourcc == *b"XMP ")
            .map(|(_, payload)| *payload)
            .unwrap();
        assert_eq!(xmp, b"<xmp>keep</xmp>");
        let iccp = after
            .iter()
            .find(|(fourcc, _)| *fourcc == *b"ICCP")
            .map(|(_, payload)| *payload)
            .unwrap();
        assert_eq!(iccp, b"icc-keep");
        let exif_chunks: Vec<&[u8]> = after
            .iter()
            .filter(|(fourcc, _)| *fourcc == *b"EXIF")
            .map(|(_, payload)| *payload)
            .collect();
        assert_eq!(exif_chunks.len(), 1);
        assert_ne!(exif_chunks[0], b"old-exif");
        let exif = read_exif_file(&extended);
        assert_eq!(exif_text(&exif, Tag::Make).as_deref(), Some("LapCam"));

        // RGBA simple WebP: converting to extended must keep alpha and its flag.
        let alpha_webp = dir.join("alpha.webp");
        let rgba = image::RgbaImage::from_pixel(8, 6, image::Rgba([60, 120, 180, 128]));
        rgba.save_with_format(&alpha_webp, ImageFormat::WebP).unwrap();
        let base_had_alpha = {
            let base_data = fs::read(&alpha_webp).unwrap();
            let base = parse_webp_chunks(&base_data).unwrap();
            base.iter().any(|(fourcc, payload)| {
                if *fourcc == *b"VP8L" && payload.len() >= 5 {
                    let info = u32::from_le_bytes([
                        payload[1], payload[2], payload[3], payload[4],
                    ]);
                    (info >> 28) & 1 != 0
                } else if *fourcc == *b"VP8X" && payload.len() >= 10 {
                    payload[0] & 0x10 != 0
                } else {
                    false
                }
            })
        };
        assert!(base_had_alpha, "RGBA WebP must advertise alpha");
        copy_metadata_to_output(&source, &alpha_webp).unwrap();
        let decoded = image::open(&alpha_webp).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (8, 6));
        assert_eq!(decoded.to_rgba8().get_pixel(0, 0).0[3], 128);
        let after_alpha_data = fs::read(&alpha_webp).unwrap();
        let after_alpha = parse_webp_chunks(&after_alpha_data).unwrap();
        let vp8x_payload = after_alpha
            .iter()
            .find(|(fourcc, _)| *fourcc == *b"VP8X")
            .map(|(_, payload)| *payload)
            .unwrap();
        assert_eq!(vp8x_payload[0] & 0x08, 0x08);
        assert_eq!(vp8x_payload[0] & 0x10, 0x10);

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn metadata_copy_reduces_large_exif_in_multiple_passes() {
        let dir = std::env::temp_dir().join(format!("lap-large-exif-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let make = exif::Field {
            tag: Tag::Make,
            ifd_num: In::PRIMARY,
            value: exif::Value::Ascii(vec![b"LapCam\0".to_vec()]),
        };
        let model = exif::Field {
            tag: Tag::Model,
            ifd_num: In::PRIMARY,
            value: exif::Value::Ascii(vec![b"Test1\0".to_vec()]),
        };
        let date_time = exif::Field {
            tag: Tag::DateTimeOriginal,
            ifd_num: In::PRIMARY,
            value: exif::Value::Ascii(vec![b"2026:12:16 10:00:00\0".to_vec()]),
        };

        // Pass 2: huge MakerNote is dropped, other tags remain.
        let huge_maker_note = exif::Field {
            tag: Tag::MakerNote,
            ifd_num: In::PRIMARY,
            value: exif::Value::Undefined(vec![b'M'; 70_000], 0),
        };
        let maker_tiff = encode_fields_tiff(&[make, model, huge_maker_note], true);
        assert!(maker_tiff.len() > 65_527);
        let source_webp = dir.join("maker-source.webp");
        save_base(&source_webp, ImageFormat::WebP);
        write_webp_exif_block(&source_webp, &maker_tiff).unwrap();
        let dest_jpg = dir.join("maker-out.jpg");
        save_base(&dest_jpg, ImageFormat::Jpeg);
        copy_metadata_to_output(&source_webp, &dest_jpg).unwrap();
        let exif = read_exif_file(&dest_jpg);
        assert_eq!(exif_text(&exif, Tag::Make).as_deref(), Some("LapCam"));
        assert_eq!(exif_text(&exif, Tag::Model).as_deref(), Some("Test1"));
        assert!(exif.get_field(Tag::MakerNote, In::PRIMARY).is_none());

        // Pass 3: huge ImageDescription forces the redundant pass, keeping only
        // the essential photography tags.
        let make = exif::Field {
            tag: Tag::Make,
            ifd_num: In::PRIMARY,
            value: exif::Value::Ascii(vec![b"LapCam\0".to_vec()]),
        };
        let model = exif::Field {
            tag: Tag::Model,
            ifd_num: In::PRIMARY,
            value: exif::Value::Ascii(vec![b"Test1\0".to_vec()]),
        };
        let huge_description = exif::Field {
            tag: Tag::ImageDescription,
            ifd_num: In::PRIMARY,
            value: exif::Value::Ascii(vec![vec![b'D'; 70_000]]),
        };
        let desc_tiff =
            encode_fields_tiff(&[make, model, date_time, huge_description], true);
        assert!(desc_tiff.len() > 65_527);
        let desc_source = dir.join("desc-source.webp");
        save_base(&desc_source, ImageFormat::WebP);
        write_webp_exif_block(&desc_source, &desc_tiff).unwrap();
        let desc_out = dir.join("desc-out.jpg");
        save_base(&desc_out, ImageFormat::Jpeg);
        copy_metadata_to_output(&desc_source, &desc_out).unwrap();
        let exif = read_exif_file(&desc_out);
        assert_eq!(exif_text(&exif, Tag::Make).as_deref(), Some("LapCam"));
        assert_eq!(exif_text(&exif, Tag::Model).as_deref(), Some("Test1"));
        assert!(exif.get_field(Tag::ImageDescription, In::PRIMARY).is_none());
        assert!(fs::read(&desc_out).unwrap().len() < 200_000);

        fs::remove_dir_all(dir).unwrap();
    }
}
