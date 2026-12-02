//! TIFF multipágina → PDF, página a página, escrevendo o arquivo em streaming.
//!
//! - JPEG antigo (compressão 6): o JPEG embutido vai para o PDF **sem recodificar** (`DCTDecode`).
//! - 1 bit, cinza 8 bits e RGB 8 bits: dados brutos comprimidos com Flate, sem perda.
//! - O tamanho físico da página vem da resolução do TIFF (tags 282/283/296); sem ela, usa `dpi_padrao`.

use std::fs::File;
use std::io::{BufReader, BufWriter, Seek, Write};
use std::path::{Path, PathBuf};

use flate2::write::ZlibEncoder;
use serde::Serialize;
use tiff::ColorType;
use tiff::decoder::{Decoder, DecodingResult};
use tiff::tags::Tag;

use crate::{Error, Result, compression_of, jpeg_antigo_bytes};

#[derive(Debug, Clone, Serialize)]
pub struct PdfSummary {
    pub file: PathBuf,
    pub pages: usize,
    pub output: PathBuf,
}

struct Imagem {
    w: u32,
    h: u32,
    dpi: f64,
    espaco: &'static str, // DeviceGray | DeviceRGB
    bits: u8,
    filtro: &'static str, // FlateDecode | DCTDecode
    dados: Vec<u8>,
}

struct Escritor<W: Write> {
    w: W,
    pos: u64,
    offsets: Vec<u64>, // offsets[i] = posição do objeto i+1
}

impl<W: Write> Escritor<W> {
    fn raw(&mut self, b: &[u8]) -> Result<()> {
        self.w.write_all(b)?;
        self.pos += b.len() as u64;
        Ok(())
    }
    fn objeto(&mut self, id: usize, corpo: &[u8]) -> Result<()> {
        while self.offsets.len() < id {
            self.offsets.push(0);
        }
        self.offsets[id - 1] = self.pos;
        self.raw(format!("{id} 0 obj\n").as_bytes())?;
        self.raw(corpo)?;
        self.raw(b"\nendobj\n")
    }
    fn stream(&mut self, id: usize, dict: &str, dados: &[u8]) -> Result<()> {
        while self.offsets.len() < id {
            self.offsets.push(0);
        }
        self.offsets[id - 1] = self.pos;
        self.raw(format!("{id} 0 obj\n<< {dict} /Length {} >>\nstream\n", dados.len()).as_bytes())?;
        self.raw(dados)?;
        self.raw(b"\nendstream\nendobj\n")
    }
}

fn flate(dados: &[u8]) -> Result<Vec<u8>> {
    let mut e = ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(dados)?;
    Ok(e.finish()?)
}

/// Lê largura, altura e nº de componentes do primeiro marcador SOF.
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

fn resolucao<R: std::io::Read + Seek>(d: &mut Decoder<R>, padrao: f64) -> f64 {
    use tiff::decoder::ifd::Value;
    let valor = |d: &mut Decoder<R>, t: Tag| match d.find_tag(t) {
        Ok(Some(Value::Rational(n, den))) if den != 0 && n != 0 => Some(n as f64 / den as f64),
        _ => None,
    };
    let Some(r) = valor(d, Tag::XResolution).or_else(|| valor(d, Tag::YResolution)) else {
        return padrao;
    };
    let unidade = d
        .find_tag_unsigned::<u16>(Tag::ResolutionUnit)
        .ok()
        .flatten()
        .unwrap_or(2);
    let dpi = if unidade == 3 { r * 2.54 } else { r };
    if (30.0..=4800.0).contains(&dpi) {
        dpi
    } else {
        padrao
    }
}

fn pagina<R: std::io::Read + Seek>(
    d: &mut Decoder<R>,
    bruto: &mut File,
    padrao: f64,
) -> Result<Imagem> {
    let dpi = resolucao(d, padrao);
    if compression_of(d) == Some(6) {
        let jpeg = jpeg_antigo_bytes(d, bruto)?;
        let (w, h, n) = sof(&jpeg).ok_or_else(|| Error::Jpeg("JPEG sem marcador SOF".into()))?;
        let espaco = match n {
            1 => "DeviceGray",
            3 => "DeviceRGB",
            outro => return Err(Error::Unsupported(format!("JPEG com {outro} componentes"))),
        };
        return Ok(Imagem {
            w,
            h,
            dpi,
            espaco,
            bits: 8,
            filtro: "DCTDecode",
            dados: jpeg,
        });
    }
    let (w, h) = d.dimensions()?;
    let cor = d.colortype()?;
    let DecodingResult::U8(bytes) = d.read_image()? else {
        return Err(Error::Unsupported("amostras diferentes de 8 bits".into()));
    };
    let (espaco, bits) = match cor {
        ColorType::Gray(1) => ("DeviceGray", 1),
        ColorType::Gray(8) => ("DeviceGray", 8),
        ColorType::RGB(8) => ("DeviceRGB", 8),
        outro => return Err(Error::Unsupported(format!("modo de cor {outro:?}"))),
    };
    Ok(Imagem {
        w,
        h,
        dpi,
        espaco,
        bits,
        filtro: "FlateDecode",
        dados: flate(&bytes)?,
    })
}

/// Converte o TIFF em um PDF com uma página por página do TIFF.
///
/// O PDF é escrito em `{saida}.parcial` e só recebe o nome final se **todas** as páginas
/// forem convertidas; em qualquer erro o arquivo parcial é apagado e nada fica com o nome final.
pub fn convert(path: &Path, saida: &Path, dpi_padrao: f64) -> Result<PdfSummary> {
    let mut parcial = saida.as_os_str().to_owned();
    parcial.push(".parcial");
    let parcial = PathBuf::from(parcial);
    let esperado = crate::info(path)?.len();
    let r = converter(path, &parcial, dpi_padrao).and_then(|n| {
        if n != esperado {
            return Err(Error::Unsupported(format!(
                "convertidas {n} páginas, mas o TIFF declara {esperado}"
            )));
        }
        std::fs::rename(&parcial, saida)?;
        Ok(n)
    });
    match r {
        Ok(pages) => Ok(PdfSummary {
            file: path.to_path_buf(),
            pages,
            output: saida.to_path_buf(),
        }),
        Err(e) => {
            let _ = std::fs::remove_file(&parcial);
            Err(e)
        }
    }
}

fn converter(path: &Path, saida: &Path, dpi_padrao: f64) -> Result<usize> {
    if let Some(pai) = saida.parent() {
        std::fs::create_dir_all(pai)?;
    }
    let mut d = Decoder::new(BufReader::new(File::open(path)?))?;
    let mut bruto = File::open(path)?;
    let mut e = Escritor {
        w: BufWriter::new(File::create(saida)?),
        pos: 0,
        offsets: vec![0, 0],
    };
    e.raw(b"%PDF-1.5\n%\xE2\xE3\xCF\xD3\n")?;

    let mut paginas: Vec<usize> = Vec::new();
    let mut proximo = 3;
    loop {
        let img = pagina(&mut d, &mut bruto, dpi_padrao)?;
        let (id_img, id_cont, id_pag) = (proximo, proximo + 1, proximo + 2);
        proximo += 3;
        let (pw, ph) = (img.w as f64 * 72.0 / img.dpi, img.h as f64 * 72.0 / img.dpi);
        let dict = format!(
            "/Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /{} /BitsPerComponent {} /Filter /{}",
            img.w, img.h, img.espaco, img.bits, img.filtro
        );
        e.stream(id_img, &dict, &img.dados)?;
        e.stream(
            id_cont,
            "",
            format!("q {pw:.3} 0 0 {ph:.3} 0 0 cm /Im0 Do Q").as_bytes(),
        )?;
        e.objeto(
            id_pag,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {pw:.3} {ph:.3}] /Contents {id_cont} 0 R /Resources << /XObject << /Im0 {id_img} 0 R >> >> >>"
            )
            .as_bytes(),
        )?;
        paginas.push(id_pag);
        if !d.more_images() {
            break;
        }
        d.next_image()?;
    }

    let kids: Vec<String> = paginas.iter().map(|p| format!("{p} 0 R")).collect();
    e.objeto(1, b"<< /Type /Catalog /Pages 2 0 R >>")?;
    e.objeto(
        2,
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            paginas.len()
        )
        .as_bytes(),
    )?;

    let xref = e.pos;
    let n = e.offsets.len() + 1;
    let mut tabela = format!("xref\n0 {n}\n0000000000 65535 f \n");
    for off in &e.offsets {
        tabela.push_str(&format!("{off:010} 00000 n \n"));
    }
    tabela.push_str(&format!(
        "trailer\n<< /Size {n} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
    ));
    e.raw(tabela.as_bytes())?;
    e.w.flush()?;
    Ok(paginas.len())
}
