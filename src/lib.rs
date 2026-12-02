//! Multi-page TIFF to PNG/PDF conversion, one page at a time (streaming).
//!
//! Memory use is that of a single page, not of the whole file.
//! Supports 1-bit (Group 4, Deflate, raw), 8-bit gray and RGB (including "new" JPEG, compression 7)
//! and "old-style" JPEG (compression 6), where each page holds a complete JPEG pointed to
//! by `JPEGInterchangeFormat`.

pub mod pdf;

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::Serialize;
use thiserror::Error;
use tiff::ColorType;
use tiff::decoder::{Decoder, DecodingResult};
use tiff::tags::Tag;

const TAG_JPEG_IF_OFFSET: u16 = 513;
const TAG_JPEG_IF_LENGTH: u16 = 514;

#[derive(Debug, Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("TIFF error: {0}")]
    Tiff(#[from] tiff::TiffError),
    #[error("PNG error: {0}")]
    Png(#[from] png::EncodingError),
    #[error("JPEG error: {0}")]
    Jpeg(String),
    #[error("unsupported: {0}")]
    Unsupported(String),
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    Fast,
    Default,
    Best,
}

#[derive(Debug, Clone, Serialize)]
pub struct PageInfo {
    pub index: usize,
    pub width: u32,
    pub height: u32,
    pub compression: String,
    pub color: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Summary {
    pub file: PathBuf,
    pub pages: usize,
    pub outputs: Vec<PathBuf>,
}

fn compression_name(value: Option<u16>) -> String {
    match value {
        Some(1) => "raw".into(),
        Some(4) => "group4".into(),
        Some(5) => "lzw".into(),
        Some(6) => "old-jpeg".into(),
        Some(7) => "jpeg".into(),
        Some(8) | Some(32946) => "deflate".into(),
        Some(32773) => "packbits".into(),
        Some(other) => format!("unknown({other})"),
        None => "?".into(),
    }
}

pub(crate) fn compression_of<R: Read + Seek>(d: &mut Decoder<R>) -> Option<u16> {
    d.find_tag_unsigned::<u16>(Tag::Compression).ok().flatten()
}

/// Lists the pages of a TIFF without decoding any image.
pub fn info(path: &Path) -> Result<Vec<PageInfo>> {
    let mut d = Decoder::new(BufReader::new(File::open(path)?))?;
    let mut page_ids = Vec::new();
    loop {
        let (w, h) = d.dimensions()?;
        let comp = compression_name(compression_of(&mut d));
        let color = d
            .colortype()
            .map(|c| format!("{c:?}"))
            .unwrap_or_else(|_| "?".into());
        page_ids.push(PageInfo {
            index: page_ids.len(),
            width: w,
            height: h,
            compression: comp,
            color,
        });
        if !d.more_images() {
            break;
        }
        d.next_image()?;
    }
    Ok(page_ids)
}

/// Converts each page to an 8-bit grayscale PNG inside `out`.
/// Files are named `{prefix}-{0001}.png`; the default prefix is the input file name without extension.
pub fn convert(
    path: &Path,
    out: &Path,
    prefix: Option<&str>,
    compression: Compression,
) -> Result<Summary> {
    std::fs::create_dir_all(out)?;
    let prefix = prefix.map(str::to_owned).unwrap_or_else(|| {
        path.file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "page".into())
    });

    let mut d = Decoder::new(BufReader::new(File::open(path)?))?;
    let mut raw_file = File::open(path)?;
    let mut written = Vec::new();

    loop {
        let comp = compression_of(&mut d);
        let (w, h, gray) = if comp == Some(6) {
            old_jpeg_page(&mut d, &mut raw_file)?
        } else {
            let (w, h) = d.dimensions()?;
            let color = d.colortype()?;
            let data = d.read_image()?;
            (w, h, to_gray8(data, color, w as usize, h as usize)?)
        };

        let dest = out.join(format!("{prefix}-{:04}.png", written.len() + 1));
        write_png(&dest, w, h, &gray, compression)?;
        written.push(dest);

        if !d.more_images() {
            break;
        }
        d.next_image()?;
    }

    let expected = info(path)?.len();
    if written.len() != expected {
        return Err(Error::Unsupported(format!(
            "converted {} pages, but the TIFF declares {expected}",
            written.len()
        )));
    }
    Ok(Summary {
        file: path.to_path_buf(),
        pages: written.len(),
        outputs: written,
    })
}

pub(crate) fn old_jpeg_bytes<R: Read + Seek>(
    d: &mut Decoder<R>,
    raw_file: &mut File,
) -> Result<Vec<u8>> {
    let off = d
        .find_tag_unsigned::<u64>(Tag::Unknown(TAG_JPEG_IF_OFFSET))?
        .ok_or_else(|| Error::Unsupported("old-style JPEG without JPEGInterchangeFormat".into()))?;
    let len = d
        .find_tag_unsigned::<u64>(Tag::Unknown(TAG_JPEG_IF_LENGTH))?
        .ok_or_else(|| {
            Error::Unsupported("old-style JPEG without JPEGInterchangeFormatLength".into())
        })?;

    let mut data = vec![0u8; len as usize];
    raw_file.seek(SeekFrom::Start(off))?;
    raw_file.read_exact(&mut data)?;
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return Err(Error::Unsupported(
            "old-style JPEG without a complete JPEG header (SOI)".into(),
        ));
    }
    Ok(data)
}

fn old_jpeg_page<R: Read + Seek>(
    d: &mut Decoder<R>,
    raw_file: &mut File,
) -> Result<(u32, u32, Vec<u8>)> {
    decode_jpeg_gray(&old_jpeg_bytes(d, raw_file)?)
}

fn decode_jpeg_gray(data: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    use zune_jpeg::JpegDecoder;
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;

    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::Luma);
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(data), options);
    let pixels = dec.decode().map_err(|e| Error::Jpeg(format!("{e:?}")))?;
    let (w, h) = dec
        .dimensions()
        .ok_or_else(|| Error::Jpeg("no dimensions".into()))?;
    Ok((w as u32, h as u32, pixels))
}

fn write_png(dest: &Path, w: u32, h: u32, gray: &[u8], compression: Compression) -> Result<()> {
    let mut enc = png::Encoder::new(BufWriter::new(File::create(dest)?), w, h);
    enc.set_color(png::ColorType::Grayscale);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(match compression {
        Compression::Fast => png::Compression::Fast,
        Compression::Default => png::Compression::Balanced,
        Compression::Best => png::Compression::High,
    });
    enc.write_header()?.write_image_data(gray)?;
    Ok(())
}

#[allow(clippy::chunks_exact_to_as_chunks)]
fn to_gray8(data: DecodingResult, color: ColorType, w: usize, h: usize) -> Result<Vec<u8>> {
    let DecodingResult::U8(bytes) = data else {
        return Err(Error::Unsupported("samples other than 8 bits".into()));
    };
    match color {
        ColorType::Gray(1) => {
            let row = w.div_ceil(8);
            let mut out = Vec::with_capacity(w * h);
            for y in 0..h {
                let l = &bytes[y * row..(y + 1) * row];
                for x in 0..w {
                    out.push(if (l[x / 8] >> (7 - (x % 8))) & 1 == 1 {
                        255
                    } else {
                        0
                    });
                }
            }
            Ok(out)
        }
        ColorType::Gray(8) => Ok(bytes),
        ColorType::RGB(8) => Ok(bytes
            .chunks_exact(3)
            .map(|p| ((p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114) / 1000) as u8)
            .collect()),
        other => Err(Error::Unsupported(format!("color mode {other:?}"))),
    }
}
