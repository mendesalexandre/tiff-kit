//! Conversão de TIFF multipágina para PNG, página a página (streaming).
//!
//! A memória usada é a de uma página por vez, não a do arquivo inteiro.
//! Suporta 1 bit (Group4, Deflate, raw), cinza e RGB de 8 bits (inclusive JPEG "novo", compressão 7)
//! e JPEG "antigo" (compressão 6), em que cada página guarda um JPEG completo apontado
//! por `JPEGInterchangeFormat`.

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
    #[error("erro de E/S: {0}")]
    Io(#[from] std::io::Error),
    #[error("erro de TIFF: {0}")]
    Tiff(#[from] tiff::TiffError),
    #[error("erro de PNG: {0}")]
    Png(#[from] png::EncodingError),
    #[error("erro de JPEG: {0}")]
    Jpeg(String),
    #[error("não suportado: {0}")]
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

fn compression_name(valor: Option<u16>) -> String {
    match valor {
        Some(1) => "raw".into(),
        Some(4) => "group4".into(),
        Some(5) => "lzw".into(),
        Some(6) => "jpeg-antigo".into(),
        Some(7) => "jpeg".into(),
        Some(8) | Some(32946) => "deflate".into(),
        Some(32773) => "packbits".into(),
        Some(outro) => format!("desconhecida({outro})"),
        None => "?".into(),
    }
}

pub(crate) fn compression_of<R: Read + Seek>(d: &mut Decoder<R>) -> Option<u16> {
    d.find_tag_unsigned::<u16>(Tag::Compression).ok().flatten()
}

/// Lista as páginas de um TIFF sem decodificar nenhuma imagem.
pub fn info(path: &Path) -> Result<Vec<PageInfo>> {
    let mut d = Decoder::new(BufReader::new(File::open(path)?))?;
    let mut paginas = Vec::new();
    loop {
        let (w, h) = d.dimensions()?;
        let comp = compression_name(compression_of(&mut d));
        let cor = d
            .colortype()
            .map(|c| format!("{c:?}"))
            .unwrap_or_else(|_| "?".into());
        paginas.push(PageInfo {
            index: paginas.len(),
            width: w,
            height: h,
            compression: comp,
            color: cor,
        });
        if !d.more_images() {
            break;
        }
        d.next_image()?;
    }
    Ok(paginas)
}

/// Converte cada página para um PNG em tons de cinza de 8 bits em `saida`.
/// Os arquivos se chamam `{prefixo}-{0001}.png`; o prefixo padrão é o nome do arquivo sem extensão.
pub fn convert(
    path: &Path,
    saida: &Path,
    prefixo: Option<&str>,
    compressao: Compression,
) -> Result<Summary> {
    std::fs::create_dir_all(saida)?;
    let prefixo = prefixo.map(str::to_owned).unwrap_or_else(|| {
        path.file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "pagina".into())
    });

    let mut d = Decoder::new(BufReader::new(File::open(path)?))?;
    let mut bruto = File::open(path)?;
    let mut saidas = Vec::new();

    loop {
        let comp = compression_of(&mut d);
        let (w, h, cinza) = if comp == Some(6) {
            pagina_jpeg_antigo(&mut d, &mut bruto)?
        } else {
            let (w, h) = d.dimensions()?;
            let cor = d.colortype()?;
            let dados = d.read_image()?;
            (w, h, para_cinza8(dados, cor, w as usize, h as usize)?)
        };

        let destino = saida.join(format!("{prefixo}-{:04}.png", saidas.len() + 1));
        escrever_png(&destino, w, h, &cinza, compressao)?;
        saidas.push(destino);

        if !d.more_images() {
            break;
        }
        d.next_image()?;
    }

    let esperado = info(path)?.len();
    if saidas.len() != esperado {
        return Err(Error::Unsupported(format!(
            "convertidas {} páginas, mas o TIFF declara {esperado}",
            saidas.len()
        )));
    }
    Ok(Summary {
        file: path.to_path_buf(),
        pages: saidas.len(),
        outputs: saidas,
    })
}

pub(crate) fn jpeg_antigo_bytes<R: Read + Seek>(
    d: &mut Decoder<R>,
    bruto: &mut File,
) -> Result<Vec<u8>> {
    let off = d
        .find_tag_unsigned::<u64>(Tag::Unknown(TAG_JPEG_IF_OFFSET))?
        .ok_or_else(|| Error::Unsupported("JPEG antigo sem JPEGInterchangeFormat".into()))?;
    let len = d
        .find_tag_unsigned::<u64>(Tag::Unknown(TAG_JPEG_IF_LENGTH))?
        .ok_or_else(|| Error::Unsupported("JPEG antigo sem JPEGInterchangeFormatLength".into()))?;

    let mut dados = vec![0u8; len as usize];
    bruto.seek(SeekFrom::Start(off))?;
    bruto.read_exact(&mut dados)?;
    if dados.len() < 4 || dados[0] != 0xFF || dados[1] != 0xD8 {
        return Err(Error::Unsupported(
            "JPEG antigo sem cabeçalho JPEG completo (SOI)".into(),
        ));
    }
    Ok(dados)
}

fn pagina_jpeg_antigo<R: Read + Seek>(
    d: &mut Decoder<R>,
    bruto: &mut File,
) -> Result<(u32, u32, Vec<u8>)> {
    decodificar_jpeg_cinza(&jpeg_antigo_bytes(d, bruto)?)
}

fn decodificar_jpeg_cinza(dados: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    use zune_jpeg::JpegDecoder;
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;

    let opcoes = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::Luma);
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(dados), opcoes);
    let pixels = dec.decode().map_err(|e| Error::Jpeg(format!("{e:?}")))?;
    let (w, h) = dec
        .dimensions()
        .ok_or_else(|| Error::Jpeg("sem dimensões".into()))?;
    Ok((w as u32, h as u32, pixels))
}

fn escrever_png(
    destino: &Path,
    w: u32,
    h: u32,
    cinza: &[u8],
    compressao: Compression,
) -> Result<()> {
    let mut enc = png::Encoder::new(BufWriter::new(File::create(destino)?), w, h);
    enc.set_color(png::ColorType::Grayscale);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(match compressao {
        Compression::Fast => png::Compression::Fast,
        Compression::Default => png::Compression::Balanced,
        Compression::Best => png::Compression::High,
    });
    enc.write_header()?.write_image_data(cinza)?;
    Ok(())
}

#[allow(clippy::chunks_exact_to_as_chunks)]
fn para_cinza8(dados: DecodingResult, cor: ColorType, w: usize, h: usize) -> Result<Vec<u8>> {
    let DecodingResult::U8(bytes) = dados else {
        return Err(Error::Unsupported("amostras diferentes de 8 bits".into()));
    };
    match cor {
        ColorType::Gray(1) => {
            let linha = w.div_ceil(8);
            let mut saida = Vec::with_capacity(w * h);
            for y in 0..h {
                let l = &bytes[y * linha..(y + 1) * linha];
                for x in 0..w {
                    saida.push(if (l[x / 8] >> (7 - (x % 8))) & 1 == 1 {
                        255
                    } else {
                        0
                    });
                }
            }
            Ok(saida)
        }
        ColorType::Gray(8) => Ok(bytes),
        ColorType::RGB(8) => Ok(bytes
            .chunks_exact(3)
            .map(|p| ((p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114) / 1000) as u8)
            .collect()),
        outro => Err(Error::Unsupported(format!("modo de cor {outro:?}"))),
    }
}
