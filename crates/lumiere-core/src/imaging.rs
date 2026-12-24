use fast_image_resize::{
    images::Image as FirImage, FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer,
};
use image::{imageops, ImageDecoder, ImageReader, RgbaImage};
use std::{
    fs,
    io::{BufReader, Cursor},
    path::Path,
};
pub const MAX_DECODE_PIXELS: u64 = 50_000_000;
/// A decoded image in raw RGBA8 form.
#[derive(Debug)]
pub struct Decoded {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// True when the RGB channels are already multiplied by alpha.
    pub premultiplied: bool,
    /// Original file dimensions when ImageIO decodes a reduced representation.
    pub original_size: Option<(u32, u32)>,
}

impl Decoded {
    pub fn from_rgba(rgba: RgbaImage) -> Self {
        let (width, height) = (rgba.width(), rgba.height());
        Self {
            width,
            height,
            rgba: rgba.into_raw(),
            premultiplied: false,
            original_size: None,
        }
    }

    /// Build from a `DynamicImage`, marking opaque formats (JPEG, RGB PNG,
    /// BMP, etc.) as already premultiplied: when every alpha byte is 255,
    /// straight and premultiplied RGBA are bit-identical, so the UI thread
    /// can upload without a per-pixel sRGB conversion pass.
    pub fn from_dynamic(img: image::DynamicImage) -> Self {
        let opaque = !img.color().has_alpha();
        let mut decoded = Self::from_rgba(img.to_rgba8());
        if opaque {
            decoded.premultiplied = true;
        }
        decoded
    }

    /// Convert straight-alpha RGBA to premultiplied RGBA in place on the
    /// worker thread so the UI thread never spends frame time premultiplying
    /// pixels before GPU upload.
    pub fn into_premultiplied(mut self) -> Self {
        if self.premultiplied {
            return self;
        }
        // Fast scan: if every pixel is fully opaque, no pixel changes.
        if self.rgba.chunks_exact(4).all(|p| p[3] == 255) {
            self.premultiplied = true;
            return self;
        }
        for px in self.rgba.chunks_exact_mut(4) {
            let a = px[3];
            if a == 255 {
                continue;
            }
            if a == 0 {
                px[0] = 0;
                px[1] = 0;
                px[2] = 0;
                continue;
            }
            let alpha = u16::from(a);
            px[0] = ((u16::from(px[0]) * alpha + 127) / 255) as u8;
            px[1] = ((u16::from(px[1]) * alpha + 127) / 255) as u8;
            px[2] = ((u16::from(px[2]) * alpha + 127) / 255) as u8;
        }
        self.premultiplied = true;
        self
    }

    /// Downscale to fit `max_w × max_h`, never upscaling. Uses SIMD-accelerated
    /// `fast_image_resize` and consumes the buffer without cloning it.
    pub fn scaled(self, max_w: u32, max_h: u32) -> Decoded {
        if self.width == 0 || self.height == 0 {
            return self;
        }
        let scale = (max_w as f64 / self.width as f64).min(max_h as f64 / self.height as f64);
        let scale = scale.min(1.0);
        let w = (self.width as f64 * scale).round().max(1.0) as u32;
        let h = (self.height as f64 * scale).round().max(1.0) as u32;
        if w == self.width && h == self.height {
            return self;
        }
        let premultiplied = self.premultiplied;
        let original_size = self.original_size;
        if let Ok(src) = FirImage::from_vec_u8(self.width, self.height, self.rgba, PixelType::U8x4)
        {
            let mut dst = FirImage::new(w, h, PixelType::U8x4);
            let mut resizer = Resizer::new();
            let options =
                ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Bilinear));
            if resizer.resize(&src, &mut dst, Some(&options)).is_ok() {
                return Decoded {
                    width: w,
                    height: h,
                    rgba: dst.into_vec(),
                    premultiplied,
                    original_size,
                };
            }
            // Fallback: recover buffer if resize failed unexpectedly.
            let img = RgbaImage::from_raw(self.width, self.height, src.into_vec())
                .expect("rgba buffer size mismatch");
            let out = imageops::thumbnail(&img, w, h);
            let mut scaled = Decoded::from_rgba(out);
            scaled.premultiplied = premultiplied;
            scaled.original_size = original_size;
            return scaled;
        }
        Decoded {
            width: 0,
            height: 0,
            rgba: Vec::new(),
            premultiplied,
            original_size,
        }
    }
}

pub fn decode_with_image(path: &Path) -> Result<Decoded, String> {
    let mut reader = ImageReader::open(path)
        .map_err(|e| format!("open failed: {e}"))?
        .with_guessed_format()
        .map_err(|e| format!("format failed: {e}"))?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_DECODE_PIXELS * 8);
    reader.limits(limits);
    let decoder = reader.into_decoder().map_err(decode_error)?;
    let (width, height) = decoder.dimensions();
    check_decode_dimensions(width, height).map_err(|error| format!("resource limit: {error}"))?;
    let img = image::DynamicImage::from_decoder(decoder).map_err(decode_error)?;
    Ok(Decoded::from_dynamic(img))
}

/// Decode from an in-memory buffer without EXIF orientation applied.
fn decode_from_bytes(bytes: &[u8]) -> Result<Decoded, String> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("format failed: {e}"))?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_DECODE_PIXELS * 8);
    reader.limits(limits);
    let decoder = reader.into_decoder().map_err(decode_error)?;
    let (width, height) = decoder.dimensions();
    check_decode_dimensions(width, height).map_err(|error| format!("resource limit: {error}"))?;
    let img = image::DynamicImage::from_decoder(decoder).map_err(decode_error)?;
    Ok(Decoded::from_dynamic(img))
}

/// Downscale to fit `max_side` on the longest side, never upscaling, and
/// record the pre-downscale dimensions in `original_size` so callers can
/// still report the true size. A no-op when already within the cap.
pub fn downscale_to(mut img: Decoded, max_side: u32) -> Decoded {
    if max_side == 0 || img.width.max(img.height) <= max_side {
        return img;
    }
    if img.original_size.is_none() {
        img.original_size = Some((img.width, img.height));
    }
    img.scaled(max_side, max_side)
}

/// Decode a JPEG at (or near) `max_side` using the decoder's own 1/2, 1/4
/// and 1/8 scale factors, so a 48 MP photo never materialises a full-size
/// RGBA buffer just to be thrown away by a later resize. Returns `None`
/// for formats/colour spaces the scaled path cannot serve (CMYK, 16-bit
/// grey), letting the caller fall back to the generic decoder.
fn decode_jpeg_at(bytes: &[u8], max_side: u32) -> Option<Result<Decoded, String>> {
    if bytes.len() < 2 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(bytes));
    decoder.read_info().ok()?;
    let info = decoder.info()?;
    let (width, height) = (u32::from(info.width), u32::from(info.height));
    if let Err(error) = check_decode_dimensions(width, height) {
        return Some(Err(format!("resource limit: {error}")));
    }
    if width.max(height) <= max_side {
        // Already small enough: decode at full scale and skip the rescale.
        decoder.scale(info.width, info.height).ok()?;
    } else {
        decoder
            .scale(max_side.min(u16::MAX as u32) as u16, max_side.min(u16::MAX as u32) as u16)
            .ok()?;
    }
    let pixels = decoder.decode().ok()?;
    let info = decoder.info()?;
    let (w, h) = (u32::from(info.width), u32::from(info.height));
    let mut decoded = match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => {
            if pixels.len() != w as usize * h as usize * 3 {
                return None;
            }
            let mut rgba = Vec::with_capacity(pixels.len() / 3 * 4);
            for px in pixels.chunks_exact(3) {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            Decoded {
                width: w,
                height: h,
                rgba,
                premultiplied: true,
                original_size: ((w, h) != (width, height)).then_some((width, height)),
            }
        }
        jpeg_decoder::PixelFormat::L8 => {
            if pixels.len() != w as usize * h as usize {
                return None;
            }
            let mut rgba = Vec::with_capacity(pixels.len() * 4);
            for &grey in &pixels {
                rgba.extend_from_slice(&[grey, grey, grey, 255]);
            }
            Decoded {
                width: w,
                height: h,
                rgba,
                premultiplied: true,
                original_size: ((w, h) != (width, height)).then_some((width, height)),
            }
        }
        jpeg_decoder::PixelFormat::L16 | jpeg_decoder::PixelFormat::CMYK32 => return None,
    };
    // `scale` may still overshoot `max_side` (it keeps at least one axis at
    // or above the request); trim the remainder on the small buffer.
    decoded = downscale_to(decoded, max_side);
    Some(Ok(orient_preserving_original(
        decoded,
        read_orientation_from_bytes(bytes).unwrap_or(1),
    )))
}

/// Read the file once and decode pixels + apply EXIF orientation from the
/// same in-memory buffer, avoiding repeated `open()` / header sniff syscalls.
pub fn decode_with_image_oriented(path: &Path) -> Result<Decoded, String> {
    let bytes = fs::read(path).map_err(|e| format!("open failed: {e}"))?;
    let decoded = decode_from_bytes(&bytes)?;
    Ok(apply_orientation_value(
        read_orientation_from_bytes(&bytes).unwrap_or(1),
        decoded,
    ))
}

/// Like [`decode_with_image_oriented`], but capped at `max_side` on the
/// longest side (`0` = no cap). JPEGs use scaled decoding; every other
/// format decodes once, downscales, and only then bakes in EXIF
/// orientation, so the pixel rotation runs on the small buffer instead of
/// the full-resolution one.
pub fn decode_with_image_at(path: &Path, max_side: u32) -> Result<Decoded, String> {
    let bytes = fs::read(path).map_err(|e| format!("open failed: {e}"))?;
    if max_side > 0 {
        if let Some(result) = decode_jpeg_at(&bytes, max_side) {
            return result;
        }
    }
    let decoded = decode_from_bytes(&bytes)?;
    let decoded = downscale_to(decoded, max_side);
    Ok(orient_preserving_original(
        decoded,
        read_orientation_from_bytes(&bytes).unwrap_or(1),
    ))
}

/// Apply EXIF orientation even when `original_size` was set by our own
/// downscale (unlike an ImageIO reduced representation, which is already
/// oriented and must not be rotated twice).
fn orient_preserving_original(mut img: Decoded, orientation: u32) -> Decoded {
    let original_size = img.original_size.take();
    let oriented = apply_orientation_value(orientation, img);
    if oriented.original_size.is_none() {
        return Decoded {
            original_size,
            ..oriented
        };
    }
    oriented
}

fn decode_error(error: image::ImageError) -> String {
    if matches!(error, image::ImageError::Limits(_)) {
        format!("resource limit: {error}")
    } else {
        format!("decode failed: {error}")
    }
}

pub fn check_decode_dimensions(width: u32, height: u32) -> Result<(), String> {
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    if width == 0 || height == 0 || pixels > MAX_DECODE_PIXELS {
        return Err(format!(
            "image is too large to decode safely ({width} × {height}; limit is {MAX_DECODE_PIXELS} pixels)"
        ));
    }
    Ok(())
}

pub fn decode_pcx(path: &Path) -> Result<Decoded, String> {
    let mut reader = pcx::Reader::from_file(path).map_err(|e| format!("pcx: {e}"))?;
    let (w, h) = reader.dimensions();
    let (w, h) = (w as u32, h as u32);
    check_decode_dimensions(w, h)?;
    let mut rgb = vec![0u8; (w as usize) * (h as usize) * 3];
    reader
        .read_rgb_pixels(&mut rgb)
        .map_err(|e| format!("pcx: {e}"))?;
    let mut rgba = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for &[red, green, blue] in rgb.as_chunks::<3>().0 {
        rgba.extend_from_slice(&[red, green, blue, 255]);
    }
    Ok(Decoded {
        width: w,
        height: h,
        rgba,
        premultiplied: true,
        original_size: None,
    })
}

/// Rotate / flip so that the stored EXIF orientation is baked into the pixels.
pub fn apply_orientation(path: &Path, img: Decoded) -> Decoded {
    // Reduced ImageIO thumbnails already include the EXIF transform.
    if img.original_size.is_some() {
        return img;
    }
    let orientation = read_orientation(path).unwrap_or(1);
    apply_orientation_value(orientation, img)
}

fn apply_orientation_value(orientation: u32, img: Decoded) -> Decoded {
    if img.original_size.is_some() || !(2..=8).contains(&orientation) {
        return img;
    }
    // `from_raw` fails exactly when the buffer length disagrees with the
    // dimensions; check that first so the early return can keep `img`.
    if img.rgba.len() != (img.width as usize) * (img.height as usize) * 4 {
        return img;
    }
    let premultiplied = img.premultiplied;
    let image =
        RgbaImage::from_raw(img.width, img.height, img.rgba).expect("rgba buffer length verified");
    // Corrections per the EXIF 2.3 spec ("where the 0th row / column of the
    // stored image appears in the displayed one"), matching PIL's
    // exif_transpose table: 5 is the main-diagonal transpose, 7 the
    // anti-diagonal one.
    let image = match orientation {
        2 => imageops::flip_horizontal(&image),
        3 => imageops::rotate180(&image),
        4 => imageops::flip_vertical(&image),
        5 => imageops::rotate90(&imageops::flip_vertical(&image)),
        6 => imageops::rotate90(&image),
        7 => imageops::rotate90(&imageops::flip_horizontal(&image)),
        8 => imageops::rotate270(&image),
        _ => image,
    };
    let mut out = Decoded::from_rgba(image);
    out.premultiplied = premultiplied;
    out
}

fn read_orientation(path: &Path) -> Option<u32> {
    let file = fs::File::open(path).ok()?;
    let mut reader = BufReader::new(file);
    read_orientation_from_reader(&mut reader)
}

fn read_orientation_from_bytes(bytes: &[u8]) -> Option<u32> {
    let mut cursor = Cursor::new(bytes);
    read_orientation_from_reader(&mut cursor)
}

fn read_orientation_from_reader<R: std::io::BufRead + std::io::Seek>(
    reader: &mut R,
) -> Option<u32> {
    use exif::{In, Reader, Tag, Value};
    let exif = Reader::new().read_from_container(reader).ok()?;
    let field = exif.get_field(Tag::Orientation, In::PRIMARY)?;
    match &field.value {
        Value::Short(values) => values.first().map(|v| u32::from(*v)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_a_decode_bomb_before_allocating_pixels() {
        assert!(check_decode_dimensions(5_001, 10_000).is_err());
        assert!(check_decode_dimensions(5_000, 10_000).is_ok());
    }

    #[test]
    fn rejects_zero_dimensions_and_saturating_overflows() {
        assert!(check_decode_dimensions(0, 100).is_err());
        assert!(check_decode_dimensions(100, 0).is_err());
        assert!(check_decode_dimensions(u32::MAX, u32::MAX).is_err());
    }

    fn solid(width: u32, height: u32) -> Decoded {
        Decoded::from_rgba(image::RgbaImage::from_pixel(
            width,
            height,
            image::Rgba([1, 2, 3, 4]),
        ))
    }

    #[test]
    fn from_rgba_copies_pixels_and_defaults_flags() {
        let decoded = solid(2, 1);
        assert_eq!((decoded.width, decoded.height), (2, 1));
        assert_eq!(decoded.rgba, vec![1, 2, 3, 4, 1, 2, 3, 4]);
        assert!(!decoded.premultiplied);
        assert_eq!(decoded.original_size, None);
    }

    #[test]
    fn scaled_never_upscales() {
        let scaled = solid(10, 10).scaled(100, 100);
        assert_eq!((scaled.width, scaled.height), (10, 10));
    }

    #[test]
    fn scaled_downscales_preserving_aspect() {
        let scaled = solid(200, 100).scaled(50, 50);
        assert_eq!((scaled.width, scaled.height), (50, 25));
    }

    #[test]
    fn scaled_zero_size_passthrough_preserves_flags() {
        let decoded = Decoded {
            width: 0,
            height: 0,
            rgba: Vec::new(),
            premultiplied: true,
            original_size: Some((9, 9)),
        };
        let scaled = decoded.scaled(10, 10);
        assert_eq!((scaled.width, scaled.height), (0, 0));
        assert!(scaled.premultiplied);
        assert_eq!(scaled.original_size, Some((9, 9)));
    }

    #[test]
    fn scaled_preserves_original_size() {
        let mut decoded = solid(200, 100);
        decoded.original_size = Some((4000, 2000));
        assert_eq!(decoded.scaled(50, 50).original_size, Some((4000, 2000)));
    }

    fn test_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("lumiere-core-{}-{name}", std::process::id()))
    }

    #[test]
    fn decodes_png_pixels() {
        let path = test_path("png.png");
        image::RgbaImage::from_pixel(2, 1, image::Rgba([255, 0, 0, 255]))
            .save(&path)
            .expect("write png");
        let decoded = decode_with_image(&path).expect("decode");
        assert_eq!((decoded.width, decoded.height), (2, 1));
        assert_eq!(decoded.rgba, vec![255, 0, 0, 255, 255, 0, 0, 255]);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn decode_reports_missing_file() {
        let err = decode_with_image(&test_path("missing.png")).unwrap_err();
        assert!(err.contains("open failed"), "{err}");
    }

    #[test]
    fn rejects_oversized_png_before_decoding() {
        let path = test_path("bomb.png");
        image::RgbaImage::from_pixel(10_000, 5_001, image::Rgba([0; 4]))
            .save(&path)
            .expect("write png");
        let err = decode_with_image(&path).unwrap_err();
        assert!(err.contains("resource limit"), "{err}");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn decodes_pcx_with_opaque_alpha() {
        let path = test_path("img.pcx");
        let mut writer = pcx::WriterRgb::create_file(&path, (2, 1), (72, 72)).expect("create pcx");
        writer
            .write_row(&[255, 0, 0, 0, 255, 255])
            .expect("write row");
        writer.finish().expect("finish pcx");
        let decoded = decode_pcx(&path).expect("decode");
        assert_eq!((decoded.width, decoded.height), (2, 1));
        assert_eq!(decoded.rgba, vec![255, 0, 0, 255, 0, 255, 255, 255]);
        let _ = fs::remove_file(&path);
    }

    /// Writes a real JPEG with an APP1/EXIF block whose only tag is the
    /// requested Orientation value.
    fn write_orientation_jpeg(path: &Path, img: &image::RgbImage, orientation: u16) {
        img.save(path).expect("write jpeg");
        let jpeg = fs::read(path).expect("read jpeg");

        // Minimal TIFF: one IFD holding only the Orientation tag (0x0112).
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II");
        tiff.extend_from_slice(&42u16.to_le_bytes());
        tiff.extend_from_slice(&8u32.to_le_bytes());
        tiff.extend_from_slice(&1u16.to_le_bytes());
        let mut entry = [0u8; 12];
        entry[0..2].copy_from_slice(&0x0112u16.to_le_bytes());
        entry[2..4].copy_from_slice(&3u16.to_le_bytes());
        entry[4..8].copy_from_slice(&1u32.to_le_bytes());
        entry[8..10].copy_from_slice(&orientation.to_le_bytes());
        tiff.extend_from_slice(&entry);
        tiff.extend_from_slice(&0u32.to_le_bytes());

        let payload = [b"Exif\0\0".to_vec(), tiff].concat();
        let mut segment = vec![0xFF, 0xE1];
        segment.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        segment.extend_from_slice(&payload);

        let mut out = vec![0xFF, 0xD8];
        out.extend_from_slice(&segment);
        out.extend_from_slice(&jpeg[2..]);
        fs::write(path, out).expect("write jpeg with exif");
    }

    #[test]
    fn orientation_is_baked_into_pixels() {
        let path = test_path("orient6.jpg");
        write_orientation_jpeg(
            &path,
            &image::RgbImage::from_pixel(4, 2, image::Rgb([9, 99, 199])),
            6,
        );
        let decoded = decode_with_image(&path).expect("decode");
        assert_eq!((decoded.width, decoded.height), (4, 2));
        let oriented = apply_orientation(&path, decoded);
        assert_eq!((oriented.width, oriented.height), (2, 4));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn orientation_two_flips_horizontally() {
        // JPEG is lossy and chroma is subsampled 2x, so give each color a pair
        // of pixels (its own chroma sample) and check which side is reddish /
        // bluish rather than exact bytes.
        let mut img = image::RgbImage::new(4, 1);
        for x in 0..4u32 {
            let color = if x < 2 { [255, 0, 0] } else { [0, 0, 255] };
            img.put_pixel(x, 0, image::Rgb(color));
        }
        let path = test_path("orient2.jpg");
        write_orientation_jpeg(&path, &img, 2);
        let decoded = decode_with_image(&path).expect("decode");
        assert_eq!((decoded.width, decoded.height), (4, 1));
        let oriented = apply_orientation(&path, decoded);
        assert_eq!((oriented.width, oriented.height), (4, 1));
        let (r0, g0, b0) = channels(&oriented.rgba, 0);
        let (r3, g3, b3) = channels(&oriented.rgba, 3);
        assert!(
            b0 > r0 && b0 > g0,
            "first pixel should be bluish after the flip"
        );
        assert!(
            r3 > b3 && r3 > g3,
            "last pixel should be reddish after the flip"
        );
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn jpeg_at_scales_down_and_bakes_orientation() {
        let path = test_path("orient6-at.jpg");
        write_orientation_jpeg(
            &path,
            &image::RgbImage::from_pixel(8, 4, image::Rgb([9, 99, 199])),
            6,
        );
        let decoded = decode_with_image_at(&path, 2).expect("scaled decode");
        // Orientation 6 swaps the axes, so a capped 8x4 decodes to 1x2,
        // and the original size is still reported.
        assert_eq!((decoded.width, decoded.height), (1, 2));
        assert_eq!(decoded.original_size, Some((8, 4)));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn png_at_downscales_then_orients() {
        let path = test_path("orient6-at.png");
        let mut img = image::RgbaImage::new(4, 2);
        for px in img.iter_mut() {
            *px = 128;
        }
        img.save(&path).expect("write png");
        let decoded = decode_with_image_at(&path, 2).expect("scaled decode");
        assert_eq!((decoded.width, decoded.height), (2, 1));
        assert_eq!(decoded.original_size, Some((4, 2)));
        let _ = fs::remove_file(&path);
    }

    fn channels(rgba: &[u8], index: usize) -> (u8, u8, u8) {
        let p = &rgba[index * 4..index * 4 + 3];
        (p[0], p[1], p[2])
    }

    /// A 4x2 image built from 2x2 color blocks so JPEG chroma subsampling
    /// keeps each block's color intact: `[R R | G G]` over `[B B | W W]`.
    fn block_image() -> image::RgbImage {
        let colors = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 255]];
        let mut img = image::RgbImage::new(4, 2);
        for y in 0..2u32 {
            for x in 0..4u32 {
                let block = (y as usize) * 2 + (x / 2) as usize;
                img.put_pixel(x, y, image::Rgb(colors[block]));
            }
        }
        img
    }

    #[test]
    fn orientation_four_flips_vertically() {
        let mut img = image::RgbImage::new(2, 4);
        for y in 0..4u32 {
            let color = if y < 2 { [255, 0, 0] } else { [0, 0, 255] };
            for x in 0..2u32 {
                img.put_pixel(x, y, image::Rgb(color));
            }
        }
        let path = test_path("orient4.jpg");
        write_orientation_jpeg(&path, &img, 4);
        let decoded = decode_with_image(&path).expect("decode");
        assert_eq!((decoded.width, decoded.height), (2, 4));
        let oriented = apply_orientation(&path, decoded);
        assert_eq!((oriented.width, oriented.height), (2, 4));
        let (r0, g0, b0) = channels(&oriented.rgba, 0);
        let (r6, g6, b6) = channels(&oriented.rgba, 6);
        assert!(
            b0 > r0 && b0 > g0,
            "top pixel should be bluish after the flip"
        );
        assert!(
            r6 > b6 && r6 > g6,
            "bottom pixel should be reddish after the flip"
        );
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn orientation_five_is_main_diagonal_transpose() {
        let img = block_image();
        let path = test_path("orient5.jpg");
        write_orientation_jpeg(&path, &img, 5);
        let decoded = decode_with_image(&path).expect("decode");
        assert_eq!((decoded.width, decoded.height), (4, 2));
        let oriented = apply_orientation(&path, decoded);
        assert_eq!((oriented.width, oriented.height), (2, 4));
        // V(r, c) = S(c, r): [R B] [R B] [G W] [G W].
        let (r, g, b) = channels(&oriented.rgba, 0);
        assert!(r > g && r > b, "top-left should be reddish");
        let (r, g, b) = channels(&oriented.rgba, 1);
        assert!(b > r && b > g, "top-right should be bluish");
        let (r, g, b) = channels(&oriented.rgba, 4);
        assert!(g > r && g > b, "row 2 left should be greenish");
        let (r, g, b) = channels(&oriented.rgba, 7);
        assert!(
            r > 200 && g > 200 && b > 200,
            "row 3 right should be whitish"
        );
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn orientation_seven_is_anti_diagonal_transpose() {
        let img = block_image();
        let path = test_path("orient7.jpg");
        write_orientation_jpeg(&path, &img, 7);
        let decoded = decode_with_image(&path).expect("decode");
        assert_eq!((decoded.width, decoded.height), (4, 2));
        let oriented = apply_orientation(&path, decoded);
        assert_eq!((oriented.width, oriented.height), (2, 4));
        // Anti-diagonal transpose: [W G] [W G] [B R] [B R].
        let (r, g, b) = channels(&oriented.rgba, 0);
        assert!(r > 200 && g > 200 && b > 200, "top-left should be whitish");
        let (r, g, b) = channels(&oriented.rgba, 4);
        assert!(b > r && b > g, "row 2 left should be bluish");
        let (r, g, b) = channels(&oriented.rgba, 7);
        assert!(r > g && r > b, "row 3 right should be reddish");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn images_without_exif_orientation_are_unchanged() {
        let mut img = image::RgbaImage::new(4, 2);
        for (x, y) in (0..4u32).flat_map(|x| (0..2u32).map(move |y| (x, y))) {
            img.put_pixel(x, y, image::Rgba([(x * 60) as u8, (y * 120) as u8, 5, 255]));
        }
        let path = test_path("noexif.png");
        img.save(&path).expect("write png");
        let decoded = decode_with_image(&path).expect("decode");
        let oriented = apply_orientation(&path, decoded);
        assert_eq!(oriented.rgba, img.into_raw());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn reduced_representations_skip_orientation() {
        let path = test_path("orient6-reduced.jpg");
        write_orientation_jpeg(
            &path,
            &image::RgbImage::from_pixel(4, 2, image::Rgb([9, 99, 199])),
            6,
        );
        let mut decoded = decode_with_image(&path).expect("decode");
        // ImageIO downsampled representations already include the EXIF
        // transform, so apply_orientation must leave them alone.
        decoded.original_size = Some((8000, 4000));
        let oriented = apply_orientation(&path, decoded);
        assert_eq!((oriented.width, oriented.height), (4, 2));
        let _ = fs::remove_file(&path);
    }
}
