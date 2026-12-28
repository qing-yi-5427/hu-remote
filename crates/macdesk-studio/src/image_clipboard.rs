use std::io::{self, Cursor, Write};
use std::sync::OnceLock;

use arboard::{Clipboard, ImageData};
use clipboard_win::{
    Clipboard as WindowsClipboard,
    formats::{CF_BITMAP, CF_DIB, CF_DIBV5},
    raw,
};
use http::StatusCode;
use image::{ImageEncoder, ImageReader, Limits, codecs::png::PngEncoder};
use windows_sys::Win32::{
    Foundation::{GlobalFree, HGLOBAL},
    System::{
        DataExchange::{GetClipboardSequenceNumber, RegisterClipboardFormatW, SetClipboardData},
        Memory::{GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalUnlock},
    },
};

const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_PIXELS: usize = 16 * 1024 * 1024;
const PNG_NAME: [u16; 4] = [b'P' as u16, b'N' as u16, b'G' as u16, 0];
static PNG_FORMAT: OnceLock<u32> = OnceLock::new();
const DIBV5_HEADER_BYTES: usize = 124;

fn sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

fn png_format() -> u32 {
    *PNG_FORMAT.get_or_init(|| unsafe { RegisterClipboardFormatW(PNG_NAME.as_ptr()) })
}

pub fn image_sequence() -> Option<u32> {
    [png_format(), CF_BITMAP, CF_DIB, CF_DIBV5]
        .into_iter()
        .any(|format| format != 0 && raw::is_format_avail(format))
        .then(sequence)
        .filter(|&number| number != 0)
}

pub struct Images {
    owner: isize,
    initial: u32,
    remote: Option<u32>,
}

impl Images {
    pub fn new(owner: isize) -> Self {
        Self {
            owner,
            initial: sequence(),
            remote: None,
        }
    }

    pub fn read(&self, expected: u32, explicit: bool) -> Result<Option<Vec<u8>>, StatusCode> {
        if !explicit && (self.remote == Some(expected) || expected == self.initial) {
            return Ok(None);
        }
        if image_sequence() != Some(expected) {
            return Err(StatusCode::CONFLICT);
        }
        let mut board = Clipboard::new().map_err(clipboard_status)?;
        let pixels = windows_image(&mut board, expected)?;
        let encoded = encode_bitmap(&pixels)?;
        if sequence() != expected {
            return Err(StatusCode::CONFLICT);
        }
        Ok(Some(encoded))
    }

    pub fn write(&mut self, bytes: &[u8], expected: u32) -> Result<(), StatusCode> {
        self.write_if(bytes, expected, || true).map(drop)
    }

    /// Recheck the owner after decoding, and again under the clipboard
    /// lock immediately before publishing. The guard must not access the
    /// clipboard itself. Return the exact published sequence for echo control.
    pub fn write_if(
        &mut self,
        bytes: &[u8],
        expected: u32,
        allowed: impl Fn() -> bool,
    ) -> Result<u32, StatusCode> {
        ensure_allowed(&allowed)?;
        require_sequence(expected)?;
        let pixels = decode_bitmap(bytes)?;
        ensure_allowed(&allowed)?;
        let mut board = Clipboard::new().map_err(clipboard_status)?;
        let unchanged = if image_sequence() == Some(expected) {
            match windows_image(&mut board, expected) {
                Ok(current) => {
                    current.width == pixels.width
                        && current.height == pixels.height
                        && current.bytes == pixels.bytes
                }
                Err(error @ (StatusCode::SERVICE_UNAVAILABLE | StatusCode::CONFLICT)) => {
                    return Err(error);
                }
                Err(_) => false,
            }
        } else {
            false
        };
        // Stage both representations before any destructive clipboard operation.
        let prepared = (!unchanged)
            .then(|| PreparedImage::new(&pixels))
            .transpose()?;
        let _clipboard = WindowsClipboard::new_for(self.owner as _)
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        require_sequence(expected)?;
        ensure_allowed(&allowed)?;
        let result = if let Some(prepared) = prepared {
            raw::empty().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
            prepared.publish()
        } else {
            Ok(())
        };
        let published = sequence();
        self.remote = Some(published);
        result.map(|()| published)
    }
}

struct PreparedImage {
    png_format: u32,
    png: ClipboardMemory,
    dib: ClipboardMemory,
}

impl PreparedImage {
    fn new(pixels: &ImageData<'_>) -> Result<Self, StatusCode> {
        let png_format = png_format();
        if png_format == 0 {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        // The network limit applies to input and readback, not to a locally
        // published PNG re-encoded from a bounded JPEG or TIFF payload.
        let mut png = Vec::new();
        encode_png(pixels, &mut png)?;
        Ok(Self {
            png_format,
            png: ClipboardMemory::from_bytes(png)?,
            dib: ClipboardMemory::from_bytes(encode_dibv5(pixels))?,
        })
    }

    fn publish(self) -> Result<(), StatusCode> {
        // Publish PNG first so consumers that pick the first applicable format
        // get the lossless image. Both writes retain all already placed formats.
        let png = self.png.publish(self.png_format);
        let dib = self.dib.publish(CF_DIBV5);
        png.and(dib)
    }
}

struct ClipboardMemory(HGLOBAL);

impl ClipboardMemory {
    fn from_bytes(bytes: Vec<u8>) -> Result<Self, StatusCode> {
        let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len()) };
        if handle.is_null() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let memory = Self(handle);
        let destination = unsafe { GlobalLock(handle) };
        if destination.is_null() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        // SAFETY: GlobalLock exposes the movable allocation of bytes.len()
        // bytes. The source Vec is independent and the block stays locked
        // until the copy is complete.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), destination.cast(), bytes.len());
            GlobalUnlock(handle);
        }
        Ok(memory)
    }

    fn publish(mut self, format: u32) -> Result<(), StatusCode> {
        if unsafe { SetClipboardData(format, self.0) }.is_null() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        // Windows owns the HGLOBAL after SetClipboardData succeeds.
        self.0 = std::ptr::null_mut();
        Ok(())
    }
}

impl Drop for ClipboardMemory {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { GlobalFree(self.0) };
        }
    }
}

fn ensure_allowed(allowed: &impl Fn() -> bool) -> Result<(), StatusCode> {
    if allowed() {
        Ok(())
    } else {
        Err(StatusCode::CONFLICT)
    }
}

fn require_sequence(expected: u32) -> Result<(), StatusCode> {
    let current = sequence();
    if current == 0 {
        Err(StatusCode::SERVICE_UNAVAILABLE)
    } else if current != expected {
        Err(StatusCode::CONFLICT)
    } else {
        Ok(())
    }
}

fn clipboard_status(error: arboard::Error) -> StatusCode {
    match error {
        arboard::Error::ContentNotAvailable => StatusCode::CONFLICT,
        arboard::Error::ConversionFailure => StatusCode::UNPROCESSABLE_ENTITY,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}

// The BMP reader used by arboard can skip twelve extra mask bytes after
// a packed V5 header. Windows stores the masks *inside* this header.
fn packed_v5(data: &[u8]) -> Result<ImageData<'static>, StatusCode> {
    let invalid = StatusCode::UNPROCESSABLE_ENTITY;
    let header = data.get(..DIBV5_HEADER_BYTES).ok_or(invalid)?;
    let field = |offset: usize| u32::from_le_bytes(header[offset..offset + 4].try_into().unwrap());
    // BI_RGB has an implicit BGR layout. PixPin leaves all three color
    // masks zero, but still supplies an explicit alpha mask. BI_BITFIELDS
    // always needs the actual masks.
    let rgb = [field(40), field(44), field(48)];
    let implicit_bgr = field(16) == 0 && rgb == [0; 3];
    if field(0) != DIBV5_HEADER_BYTES as u32
        || field(12) != (32 << 16 | 1)
        || !matches!(field(16), 0 | 3)
        || field(32) != 0
        || field(116) != 0
        || (!implicit_bgr && rgb != [0xff0000, 0xff00, 0xff])
        || !matches!(field(52), 0 | 0xff000000)
    {
        return Err(invalid);
    }
    let width = field(4) as i32;
    let signed_height = field(8) as i32;
    if width <= 0 || signed_height == 0 {
        return Err(invalid);
    }
    let (width, height) = (width as usize, signed_height.unsigned_abs() as usize);
    let area = width.saturating_mul(height);
    if area > MAX_PIXELS {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let size = area * 4;
    if field(20) != 0 && field(20) as usize != size {
        return Err(invalid);
    }
    let src = data[DIBV5_HEADER_BYTES..].get(..size).ok_or(invalid)?;
    let alpha = field(52) != 0;
    let mut bytes = Vec::with_capacity(size);
    for y in 0..height {
        let row = if signed_height > 0 { height - 1 - y } else { y };
        let start = row * width * 4;
        for &[b, g, r, a] in src[start..start + width * 4].as_chunks::<4>().0 {
            bytes.extend_from_slice(&[r, g, b, if alpha { a } else { 255 }]);
        }
    }
    Ok(ImageData {
        width,
        height,
        bytes: bytes.into(),
    })
}

fn windows_image(board: &mut Clipboard, expected: u32) -> Result<ImageData<'static>, StatusCode> {
    match board.get_image() {
        Ok(image) => return Ok(image),
        Err(arboard::Error::ConversionFailure) if raw::is_format_avail(CF_DIBV5) => (),
        Err(error) => return Err(clipboard_status(error)),
    }
    let mut data = Vec::new();
    {
        let _guard = WindowsClipboard::new().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        require_sequence(expected)?;
        let size = raw::size(CF_DIBV5).ok_or(StatusCode::CONFLICT)?.get();
        if size > MAX_PIXELS * 4 + DIBV5_HEADER_BYTES + 16 {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        raw::get_vec(CF_DIBV5, &mut data).map_err(|_| StatusCode::CONFLICT)?;
    }
    packed_v5(&data)
}

fn encode_bitmap(pixels: &ImageData<'_>) -> Result<Vec<u8>, StatusCode> {
    let mut encoded = LimitedPng(Vec::new());
    encode_png(pixels, &mut encoded)?;
    Ok(encoded.0)
}

fn encode_png(pixels: &ImageData<'_>, writer: impl Write) -> Result<(), StatusCode> {
    let area = pixels.width.saturating_mul(pixels.height);
    if area > MAX_PIXELS {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    if area == 0 || pixels.bytes.len() != area * 4 {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    PngEncoder::new(writer)
        .write_image(
            &pixels.bytes,
            pixels.width as u32,
            pixels.height as u32,
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|error| match error {
            image::ImageError::IoError(error) if error.kind() == io::ErrorKind::FileTooLarge => {
                StatusCode::PAYLOAD_TOO_LARGE
            }
            _ => StatusCode::UNPROCESSABLE_ENTITY,
        })
}

fn encode_dibv5(pixels: &ImageData<'_>) -> Vec<u8> {
    let mut data = Vec::with_capacity(DIBV5_HEADER_BYTES + pixels.bytes.len());
    data.extend_from_slice(&(DIBV5_HEADER_BYTES as u32).to_le_bytes()); // bV5Size
    data.extend_from_slice(&(pixels.width as i32).to_le_bytes());
    data.extend_from_slice(&(pixels.height as i32).to_le_bytes());
    data.extend_from_slice(&1u16.to_le_bytes()); // bV5Planes
    data.extend_from_slice(&32u16.to_le_bytes());
    for field in [
        3, // BI_BITFIELDS
        pixels.bytes.len() as u32,
        0,
        0, // pixel density
        0,
        0, // color table
        0x00ff_0000,
        0x0000_ff00,
        0x0000_00ff,
        0xff00_0000, // RGBA masks
        0x7352_4742, // LCS_sRGB
    ] {
        data.extend_from_slice(&field.to_le_bytes());
    }
    data.resize(108, 0); // unused endpoints and gamma in sRGB
    data.extend_from_slice(&4u32.to_le_bytes()); // LCS_GM_IMAGES
    data.resize(DIBV5_HEADER_BYTES, 0); // no color profile

    // A positive height gives the bottom-up format accepted by older apps.
    // The masks describe BGRA bytes in each little-endian 32-bit pixel.
    for row in pixels.bytes.chunks_exact(pixels.width * 4).rev() {
        for &[red, green, blue, alpha] in row.as_chunks::<4>().0 {
            data.extend_from_slice(&[blue, green, red, alpha]);
        }
    }
    data
}

fn decode_bitmap(bytes: &[u8]) -> Result<ImageData<'static>, StatusCode> {
    if bytes.len() > MAX_BYTES {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let reader = || {
        ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|_| StatusCode::UNSUPPORTED_MEDIA_TYPE)
    };
    let (width, height) = reader()?
        .into_dimensions()
        .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
    if width as u64 * height as u64 > MAX_PIXELS as u64 {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let mut decoder = reader()?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(128 * 1024 * 1024);
    decoder.limits(limits);
    let rgba = decoder
        .decode()
        .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?
        .into_rgba8();
    Ok(ImageData {
        width: rgba.width() as usize,
        height: rgba.height() as usize,
        bytes: rgba.into_raw().into(),
    })
}

struct LimitedPng(Vec<u8>);

impl Write for LimitedPng {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > MAX_BYTES - self.0.len() {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.0.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revoked_lease_rejects_publication_before_accessing_the_clipboard() {
        // No HWND, clipboard read, or live write in this test.
        let mut backend = Images {
            owner: 0,
            initial: 0,
            remote: Some(42),
        };
        assert_eq!(
            backend.write_if(b"invalid", 0, || false),
            Err(StatusCode::CONFLICT)
        );
        assert_eq!(backend.remote, Some(42));
        let active = std::cell::Cell::new(true);
        let lease = || active.get();
        assert!(ensure_allowed(&lease).is_ok());
        active.set(false);
        assert_eq!(ensure_allowed(&lease), Err(StatusCode::CONFLICT));
    }

    #[test]
    fn packed_screenshot_keeps_pixels_and_rejects_incomplete_rows() {
        let rgba = [1, 2, 3, 255, 4, 5, 6, 0, 7, 8, 9, 128, 10, 11, 12, 254];
        let mut dib = encode_dibv5(&ImageData {
            width: 2,
            height: 2,
            bytes: rgba.as_slice().into(),
        });
        let image = packed_v5(&dib).unwrap();
        assert_eq!(image.bytes.as_ref(), rgba);
        assert!(packed_v5(&dib[..dib.len() - 1]).is_err());
        dib[8..12].copy_from_slice(&(-2i32).to_le_bytes());
        let image = packed_v5(&dib).unwrap();
        assert_eq!(&image.bytes[..8], &rgba[8..]);
        dib[52..56].fill(0);
        assert!(
            packed_v5(&dib)
                .unwrap()
                .bytes
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[3] == 255)
        );
        dib[40..44].fill(0);
        assert!(packed_v5(&dib).is_err());
    }

    #[test]
    fn pixpin_rgb_screenshot_uses_implicit_color_masks_and_preserves_alpha() {
        let rgba = [1, 2, 3, 255, 4, 5, 6, 0, 7, 8, 9, 128, 10, 11, 12, 254];
        let mut dib = encode_dibv5(&ImageData {
            width: 2,
            height: 2,
            bytes: rgba.as_slice().into(),
        });
        dib[16..24].fill(0); // BI_RGB, bV5SizeImage = 0
        dib[40..52].fill(0);
        dib[56..60].copy_from_slice(&0x5769_6e20u32.to_le_bytes());
        assert_eq!(packed_v5(&dib).unwrap().bytes.as_ref(), rgba);
        assert!(packed_v5(&dib[..dib.len() - 1]).is_err());
        dib[40..44].copy_from_slice(&0xff0000u32.to_le_bytes());
        assert!(packed_v5(&dib).is_err());
        dib[40..44].fill(0);
        dib[16..20].copy_from_slice(&3u32.to_le_bytes());
        assert!(packed_v5(&dib).is_err());
    }

    #[test]
    fn png_roundtrip_keeps_alpha_rows_and_channels() {
        let rgba = [1, 2, 3, 255, 4, 5, 6, 0, 7, 8, 9, 128, 10, 11, 12, 254];
        let bitmap = ImageData {
            width: 2,
            height: 2,
            bytes: rgba.as_slice().into(),
        };
        let restored = decode_bitmap(&encode_bitmap(&bitmap).unwrap()).unwrap();
        assert_eq!((restored.width, restored.height), (2, 2));
        assert_eq!(restored.bytes.as_ref(), rgba);
    }

    #[test]
    fn dibv5_is_a_packed_bottom_up_bitmap_and_keeps_straight_alpha() {
        let rgba = [1, 2, 3, 255, 4, 5, 6, 0, 7, 8, 9, 128, 10, 11, 12, 254];
        let bitmap = ImageData {
            width: 2,
            height: 2,
            bytes: rgba.as_slice().into(),
        };
        let dib = encode_dibv5(&bitmap);
        let dword = |offset| u32::from_le_bytes(dib[offset..offset + 4].try_into().unwrap());
        assert_eq!(dword(0), 124);
        assert_eq!(dword(8), 2);
        assert_eq!(dword(16), 3);
        assert_eq!(dword(20), 16);
        assert_eq!(dword(52), 0xff00_0000);
        assert_eq!(
            &dib[DIBV5_HEADER_BYTES..],
            &[9, 8, 7, 128, 12, 11, 10, 254, 3, 2, 1, 255, 6, 5, 4, 0],
        );

        // The BMP decoder's headerless mode assumes extra RGB masks outside
        // a V5 header. Give it a BMP file header with the packed pixel offset.
        let mut bmp = b"BM".to_vec();
        bmp.extend_from_slice(&((14 + dib.len()) as u32).to_le_bytes());
        bmp.extend_from_slice(&0u32.to_le_bytes());
        bmp.extend_from_slice(&((14 + DIBV5_HEADER_BYTES) as u32).to_le_bytes());
        bmp.extend_from_slice(&dib);
        let decoder = image::codecs::bmp::BmpDecoder::new(Cursor::new(bmp)).unwrap();
        let decoded = image::DynamicImage::from_decoder(decoder)
            .unwrap()
            .into_rgba8();
        assert_eq!(decoded.dimensions(), (2, 2));
        assert_eq!(decoded.into_raw(), rgba);
    }

    #[test]
    fn clipboard_read_and_write_error_classification_retains_transient_failures() {
        assert_eq!(
            clipboard_status(arboard::Error::ClipboardOccupied),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            clipboard_status(arboard::Error::ContentNotAvailable),
            StatusCode::CONFLICT
        );
        assert_eq!(
            clipboard_status(arboard::Error::ConversionFailure),
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
}
