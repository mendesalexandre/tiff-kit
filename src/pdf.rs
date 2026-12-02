//! Multi-page TIFF to PDF (PDF/A by default), one page at a time, writing the file as a stream.
//!
//! - Old-style JPEG (compression 6): the embedded JPEG goes into the PDF **without re-encoding** (`DCTDecode`).
//! - 1-bit, 8-bit gray and 8-bit RGB: raw samples compressed with Flate, lossless.
//! - The physical page size comes from the TIFF resolution (tags 282/283/296); without it, `default_dpi` is used.

use std::fs::File;
use std::io::{BufReader, BufWriter, Seek, Write};
use std::path::{Path, PathBuf};

use flate2::write::ZlibEncoder;
use serde::Serialize;
use tiff::ColorType;
use tiff::decoder::{Decoder, DecodingResult};
use tiff::tags::Tag;

use crate::{Error, Result, compression_of, old_jpeg_bytes};

#[derive(Debug, Clone, Serialize)]
pub struct PdfSummary {
    pub file: PathBuf,
    pub pages: usize,
    pub output: PathBuf,
}

struct Image {
    w: u32,
    h: u32,
    dpi: f64,
    colorspace: &'static str, // DeviceGray | DeviceRGB
    bits: u8,
    filter: &'static str, // FlateDecode | DCTDecode | CCITTFaxDecode
    parms: String,        // "/DecodeParms << ... >>" or empty
    data: Vec<u8>,
}

struct Writer<W: Write> {
    w: W,
    pos: u64,
    offsets: Vec<u64>, // offsets[i] = position of object i+1
}

impl<W: Write> Writer<W> {
    fn raw(&mut self, b: &[u8]) -> Result<()> {
        self.w.write_all(b)?;
        self.pos += b.len() as u64;
        Ok(())
    }
    fn object(&mut self, id: usize, body: &[u8]) -> Result<()> {
        while self.offsets.len() < id {
            self.offsets.push(0);
        }
        self.offsets[id - 1] = self.pos;
        self.raw(format!("{id} 0 obj\n").as_bytes())?;
        self.raw(body)?;
        self.raw(b"\nendobj\n")
    }
    fn stream(&mut self, id: usize, dict: &str, data: &[u8]) -> Result<()> {
        while self.offsets.len() < id {
            self.offsets.push(0);
        }
        self.offsets[id - 1] = self.pos;
        self.raw(format!("{id} 0 obj\n<< {dict} /Length {} >>\nstream\n", data.len()).as_bytes())?;
        self.raw(data)?;
        self.raw(b"\nendstream\nendobj\n")
    }
}

fn flate(data: &[u8]) -> Result<Vec<u8>> {
    let mut e = ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(data)?;
    Ok(e.finish()?)
}

/// Reads width, height and component count from the first SOF marker.
fn sof(jpeg: &[u8]) -> Option<(u32, u32, u8)> {
    let mut i = 2;
    while i + 4 <= jpeg.len() {
        if jpeg[i] != 0xFF {
            i += 1;
            continue;
        }
        let m = jpeg[i + 1];
        if m == 0xFF || m == 0x00 || (0xD0..=0xD8).contains(&m) || m == 0x01 {
            i += if m == 0xFF { 1 } else { 2 };
            continue;
        }
        let len = u16::from_be_bytes([jpeg[i + 2], jpeg[i + 3]]) as usize;
        if matches!(m, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
            let b = jpeg.get(i + 4..i + 10)?;
            let h = u16::from_be_bytes([b[1], b[2]]) as u32;
            let w = u16::from_be_bytes([b[3], b[4]]) as u32;
            return Some((w, h, b[5]));
        }
        i += 2 + len;
    }
    None
}

fn resolution<R: std::io::Read + Seek>(d: &mut Decoder<R>, fallback: f64) -> f64 {
    use tiff::decoder::ifd::Value;
    let value = |d: &mut Decoder<R>, t: Tag| match d.find_tag(t) {
        Ok(Some(Value::Rational(n, den))) if den != 0 && n != 0 => Some(n as f64 / den as f64),
        _ => None,
    };
    let Some(r) = value(d, Tag::XResolution).or_else(|| value(d, Tag::YResolution)) else {
        return fallback;
    };
    let unit = d
        .find_tag_unsigned::<u16>(Tag::ResolutionUnit)
        .ok()
        .flatten()
        .unwrap_or(2);
    let dpi = if unit == 3 { r * 2.54 } else { r };
    if (30.0..=4800.0).contains(&dpi) {
        dpi
    } else {
        fallback
    }
}

/// Group 4 data goes into the PDF as-is (`CCITTFaxDecode`) when that is provably equivalent:
/// a single strip, WhiteIsZero, default bit order and no uncompressed mode.
/// Returns `None` (caller falls back to Flate) for anything else.
fn group4_passthrough<R: std::io::Read + Seek>(
    d: &mut Decoder<R>,
    raw_file: &mut File,
    dpi: f64,
) -> Result<Option<Image>> {
    use std::io::{Read as _, SeekFrom};
    let tag =
        |d: &mut Decoder<R>, t: u16| d.find_tag_unsigned::<u16>(Tag::Unknown(t)).ok().flatten();
    let (w, h) = d.dimensions()?;
    let photometric = d.find_tag_unsigned::<u16>(Tag::PhotometricInterpretation)?;
    let strips = d
        .find_tag_unsigned_vec::<u64>(Tag::StripOffsets)?
        .unwrap_or_default();
    let counts = d
        .find_tag_unsigned_vec::<u64>(Tag::StripByteCounts)?
        .unwrap_or_default();
    let simple = photometric == Some(0)
        && strips.len() == 1
        && counts.len() == 1
        && matches!(tag(d, 266), None | Some(1))
        && matches!(tag(d, 293), None | Some(0))
        && matches!(d.colortype()?, ColorType::Gray(1));
    if !simple {
        return Ok(None);
    }
    let mut data = vec![0u8; counts[0] as usize];
    raw_file.seek(SeekFrom::Start(strips[0]))?;
    raw_file.read_exact(&mut data)?;
    Ok(Some(Image {
        w,
        h,
        dpi,
        colorspace: "DeviceGray",
        bits: 1,
        filter: "CCITTFaxDecode",
        parms: format!("/DecodeParms << /K -1 /Columns {w} /Rows {h} >>"),
        data,
    }))
}

fn read_page<R: std::io::Read + Seek>(
    d: &mut Decoder<R>,
    raw_file: &mut File,
    fallback: f64,
) -> Result<Image> {
    let dpi = resolution(d, fallback);
    if compression_of(d) == Some(6) {
        let jpeg = old_jpeg_bytes(d, raw_file)?;
        let (w, h, n) = sof(&jpeg).ok_or_else(|| Error::Jpeg("JPEG without SOF marker".into()))?;
        let colorspace = match n {
            1 => "DeviceGray",
            3 => "DeviceRGB",
            other => return Err(Error::Unsupported(format!("JPEG with {other} components"))),
        };
        return Ok(Image {
            w,
            h,
            dpi,
            colorspace,
            bits: 8,
            filter: "DCTDecode",
            parms: String::new(),
            data: jpeg,
        });
    }
    if compression_of(d) == Some(4)
        && let Some(img) = group4_passthrough(d, raw_file, dpi)?
    {
        return Ok(img);
    }
    let (w, h) = d.dimensions()?;
    let color = d.colortype()?;
    let DecodingResult::U8(bytes) = d.read_image()? else {
        return Err(Error::Unsupported("samples other than 8 bits".into()));
    };
    let (colorspace, bits) = match color {
        ColorType::Gray(1) => ("DeviceGray", 1),
        ColorType::Gray(8) => ("DeviceGray", 8),
        ColorType::RGB(8) => ("DeviceRGB", 8),
        other => return Err(Error::Unsupported(format!("color mode {other:?}"))),
    };
    Ok(Image {
        w,
        h,
        dpi,
        colorspace,
        bits,
        filter: "FlateDecode",
        parms: String::new(),
        data: flate(&bytes)?,
    })
}

/// PDF output options.
#[derive(Debug, Clone)]
pub struct Options {
    /// Resolution assumed when the TIFF does not provide one.
    pub default_dpi: f64,
    /// `Some(2)` or `Some(3)`: PDF/A-2b or PDF/A-3b (on top of PDF 1.7). `None`: plain PDF 1.7.
    pub pdfa: Option<u8>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            default_dpi: 300.0,
            pdfa: Some(3),
        }
    }
}

const SRGB_PROFILE: &[u8] = include_bytes!("../assets/sRGB-lcms.icc");
const TOOL: &str = concat!("tiff-kit ", env!("CARGO_PKG_VERSION"));

/// Current UTC date/time: (YYYY, MM, DD, hh, mm, ss).
fn now_utc() -> (i64, u32, u32, u32, u32, u32) {
    let s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (dias, resto) = (s.div_euclid(86400), s.rem_euclid(86400));
    // Howard Hinnant algorithm (days since 1970-01-01 -> civil date).
    let z = dias + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let a = yoe + era * 400 + i64::from(m <= 2);
    (
        a,
        m,
        d,
        (resto / 3600) as u32,
        (resto % 3600 / 60) as u32,
        (resto % 60) as u32,
    )
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// PDF text string in UTF-16BE (hex), safe for any character.
fn pdf_text(s: &str) -> String {
    let mut h = String::from("<FEFF");
    for u in s.encode_utf16() {
        h.push_str(&format!("{u:04X}"));
    }
    h.push('>');
    h
}

fn file_id(path: &Path) -> String {
    use std::hash::{Hash, Hasher};
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut hex = String::new();
    for sal in 0..2u8 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (nanos, path, sal).hash(&mut h);
        hex.push_str(&format!("{:016X}", h.finish()));
    }
    hex
}

/// Converts the TIFF into a PDF with one PDF page per TIFF page (PDF/A-3b by default).
///
/// The PDF is written to `{out}.partial` and only gets its final name if **all** pages
/// were converted; on any error the partial file is removed and nothing is left under the final name.
pub fn convert(path: &Path, out: &Path, options: &Options) -> Result<PdfSummary> {
    if let Some(p) = options.pdfa
        && !(2..=3).contains(&p)
    {
        return Err(Error::Unsupported(format!(
            "PDF/A-{p} not supported (use 2 or 3)"
        )));
    }
    let mut partial = out.as_os_str().to_owned();
    partial.push(".partial");
    let partial = PathBuf::from(partial);
    let expected = crate::info(path)?.len();
    let r = convert_inner(path, &partial, options).and_then(|n| {
        if n != expected {
            return Err(Error::Unsupported(format!(
                "converted {n} pages, but the TIFF declares {expected}"
            )));
        }
        std::fs::rename(&partial, out)?;
        Ok(n)
    });
    match r {
        Ok(pages) => Ok(PdfSummary {
            file: path.to_path_buf(),
            pages,
            output: out.to_path_buf(),
        }),
        Err(e) => {
            let _ = std::fs::remove_file(&partial);
            Err(e)
        }
    }
}

// Fixed objects: 1 catalog, 2 page tree, 3 Info, 4 XMP, 5 ICC profile, 6 OutputIntent.
const FIRST_PAGE_OBJ: usize = 7;

fn convert_inner(path: &Path, out: &Path, options: &Options) -> Result<usize> {
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut d = Decoder::new(BufReader::new(File::open(path)?))?;
    let mut raw_file = File::open(path)?;
    let mut e = Writer {
        w: BufWriter::new(File::create(out)?),
        pos: 0,
        offsets: vec![0; FIRST_PAGE_OBJ - 1],
    };
    e.raw(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n")?;

    let mut page_ids: Vec<usize> = Vec::new();
    let mut next_id = FIRST_PAGE_OBJ;
    loop {
        let img = read_page(&mut d, &mut raw_file, options.default_dpi)?;
        let (id_img, id_cont, id_pag) = (next_id, next_id + 1, next_id + 2);
        next_id += 3;
        let (pw, ph) = (img.w as f64 * 72.0 / img.dpi, img.h as f64 * 72.0 / img.dpi);
        let dict = format!(
            "/Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /{} /BitsPerComponent {} /Filter /{} {}",
            img.w, img.h, img.colorspace, img.bits, img.filter, img.parms
        );
        e.stream(id_img, &dict, &img.data)?;
        e.stream(
            id_cont,
            "",
            format!("q {pw:.3} 0 0 {ph:.3} 0 0 cm /Im0 Do Q").as_bytes(),
        )?;
        e.object(
            id_pag,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {pw:.3} {ph:.3}] /Contents {id_cont} 0 R /Resources << /XObject << /Im0 {id_img} 0 R >> >> >>"
            )
            .as_bytes(),
        )?;
        page_ids.push(id_pag);
        if !d.more_images() {
            break;
        }
        d.next_image()?;
    }

    let title = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (a, m, dia, hh, mm, ss) = now_utc();
    let data_pdf = format!("D:{a:04}{m:02}{dia:02}{hh:02}{mm:02}{ss:02}Z");
    let data_xmp = format!("{a:04}-{m:02}-{dia:02}T{hh:02}:{mm:02}:{ss:02}Z");

    let kids: Vec<String> = page_ids.iter().map(|p| format!("{p} 0 R")).collect();
    let mut catalog = String::from("<< /Type /Catalog /Pages 2 0 R /Metadata 4 0 R");
    if options.pdfa.is_some() {
        catalog.push_str(" /OutputIntents [6 0 R]");
    }
    catalog.push_str(" >>");
    e.object(1, catalog.as_bytes())?;
    e.object(
        2,
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            page_ids.len()
        )
        .as_bytes(),
    )?;
    e.object(
        3,
        format!(
            "<< /Title {} /Producer {} /Creator {} /CreationDate ({data_pdf}) /ModDate ({data_pdf}) >>",
            pdf_text(&title),
            pdf_text(TOOL),
            pdf_text(TOOL)
        )
        .as_bytes(),
    )?;

    let pdfaid = match options.pdfa {
        Some(p) => format!(
            "<rdf:Description rdf:about=\"\" xmlns:pdfaid=\"http://www.aiim.org/pdfa/ns/id/\"><pdfaid:part>{p}</pdfaid:part><pdfaid:conformance>B</pdfaid:conformance></rdf:Description>\n"
        ),
        None => String::new(),
    };
    let xmp = format!(
        "<?xpacket begin=\"\u{FEFF}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
{pdfaid}\
<rdf:Description rdf:about=\"\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\"><dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">{t}</rdf:li></rdf:Alt></dc:title></rdf:Description>\n\
<rdf:Description rdf:about=\"\" xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\"><xmp:CreatorTool>{f}</xmp:CreatorTool><xmp:CreateDate>{dx}</xmp:CreateDate><xmp:ModifyDate>{dx}</xmp:ModifyDate></rdf:Description>\n\
<rdf:Description rdf:about=\"\" xmlns:pdf=\"http://ns.adobe.com/pdf/1.3/\"><pdf:Producer>{f}</pdf:Producer></rdf:Description>\n\
</rdf:RDF>\n</x:xmpmeta>\n<?xpacket end=\"w\"?>",
        t = xml_escape(&title),
        f = TOOL,
        dx = data_xmp
    );
    e.stream(4, "/Type /Metadata /Subtype /XML", xmp.as_bytes())?;
    e.stream(5, "/N 3 /Alternate /DeviceRGB", SRGB_PROFILE)?;
    e.object(
        6,
        b"<< /Type /OutputIntent /S /GTS_PDFA1 /OutputConditionIdentifier (sRGB IEC61966-2.1) /Info (sRGB IEC61966-2.1) /RegistryName (http://www.color.org) /DestOutputProfile 5 0 R >>",
    )?;

    let xref = e.pos;
    let n = e.offsets.len() + 1;
    let mut table = format!("xref\n0 {n}\n0000000000 65535 f \n");
    for off in &e.offsets {
        table.push_str(&format!("{off:010} 00000 n \n"));
    }
    let id = file_id(path);
    table.push_str(&format!(
        "trailer\n<< /Size {n} /Root 1 0 R /Info 3 0 R /ID [<{id}> <{id}>] >>\nstartxref\n{xref}\n%%EOF\n"
    ));
    e.raw(table.as_bytes())?;
    e.w.flush()?;
    Ok(page_ids.len())
}
