//! Testes com TIFFs gerados em memória: nenhum arquivo externo é necessário.

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use tiff::encoder::{TiffEncoder, colortype, compression::DeflateLevel};
use tiff_kit::{Compression, convert, info};

fn ler_png(p: &Path) -> (u32, u32, Vec<u8>) {
    let dec = png::Decoder::new(std::io::BufReader::new(File::open(p).unwrap()));
    let mut r = dec.read_info().unwrap();
    let mut buf = vec![0; r.output_buffer_size().unwrap()];
    let i = r.next_frame(&mut buf).unwrap();
    buf.truncate(i.buffer_size());
    (i.width, i.height, buf)
}

fn gradiente(w: u32, h: u32) -> Vec<u8> {
    (0..w * h).map(|i| ((i % w) * 255 / w) as u8).collect()
}

#[test]
fn cinza8_varias_paginas_deflate() {
    let dir = tempfile::tempdir().unwrap();
    let tif = dir.path().join("a.tif");
    let (w, h) = (64, 48);
    {
        let mut enc = TiffEncoder::new(BufWriter::new(File::create(&tif).unwrap()))
            .unwrap()
            .with_compression(tiff::encoder::Compression::Deflate(DeflateLevel::default()));
        for _ in 0..3 {
            enc.write_image::<colortype::Gray8>(w, h, &gradiente(w, h))
                .unwrap();
        }
    }
    let paginas = info(&tif).unwrap();
    assert_eq!(paginas.len(), 3);
    assert_eq!(paginas[0].compression, "deflate");

    let saida = dir.path().join("out");
    let r = convert(&tif, &saida, None, Compression::Fast).unwrap();
    assert_eq!(r.pages, 3);
    assert!(r.outputs[2].ends_with("a-0003.png"));
    let (pw, ph, px) = ler_png(&r.outputs[0]);
    assert_eq!((pw, ph), (w, h));
    assert_eq!(px, gradiente(w, h));
}

#[test]
fn rgb8_vira_luma() {
    let dir = tempfile::tempdir().unwrap();
    let tif = dir.path().join("c.tif");
    let mut rgb = Vec::new();
    for _ in 0..(8 * 8) {
        rgb.extend_from_slice(&[255, 0, 0]);
    }
    {
        let mut enc = TiffEncoder::new(BufWriter::new(File::create(&tif).unwrap())).unwrap();
        enc.write_image::<colortype::RGB8>(8, 8, &rgb).unwrap();
    }
    let r = convert(&tif, &dir.path().join("o"), Some("x"), Compression::Default).unwrap();
    let (_, _, px) = ler_png(&r.outputs[0]);
    assert!(
        px.iter().all(|&v| v == 76),
        "vermelho puro -> luma 299*255/1000 = 76"
    );
}

/// Monta um TIFF "à mão" com compressão 6 (JPEG antigo): um JPEG completo apontado pelas tags 513/514.
fn tiff_jpeg_antigo(w: u16, h: u16, jpeg: &[u8]) -> Vec<u8> {
    let mut t = vec![b'I', b'I', 42, 0, 0, 0, 0, 0];
    t.extend_from_slice(jpeg);
    if t.len() % 2 == 1 {
        t.push(0);
    }
    let ifd = t.len() as u32;
    t[4..8].copy_from_slice(&ifd.to_le_bytes());
    let len = jpeg.len() as u32;
    let entradas: [(u16, u16, u32, u32); 12] = [
        (256, 3, 1, w as u32),
        (257, 3, 1, h as u32),
        (258, 3, 1, 8),
        (259, 3, 1, 6),
        (262, 3, 1, 1),
        (273, 4, 1, 8),
        (277, 3, 1, 1),
        (278, 3, 1, h as u32),
        (279, 4, 1, len),
        (513, 4, 1, 8),
        (514, 4, 1, len),
        (284, 3, 1, 1),
    ];
    let mut e = entradas.to_vec();
    e.sort_by_key(|x| x.0);
    t.extend_from_slice(&(e.len() as u16).to_le_bytes());
    for (tag, tipo, n, v) in e {
        t.extend_from_slice(&tag.to_le_bytes());
        t.extend_from_slice(&tipo.to_le_bytes());
        t.extend_from_slice(&n.to_le_bytes());
        t.extend_from_slice(&v.to_le_bytes());
    }
    t.extend_from_slice(&0u32.to_le_bytes());
    t
}

#[test]
fn jpeg_antigo_compressao_6() {
    let (w, h) = (32u16, 32u16);
    let cinza = gradiente(w as u32, h as u32);
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 95)
        .encode(&cinza, w, h, jpeg_encoder::ColorType::Luma)
        .unwrap();

    let dir = tempfile::tempdir().unwrap();
    let tif = dir.path().join("o.tif");
    std::fs::write(&tif, tiff_jpeg_antigo(w, h, &jpeg)).unwrap();

    let r = convert(&tif, &dir.path().join("o"), None, Compression::Fast).unwrap();
    assert_eq!(r.pages, 1);
    let (pw, ph, px) = ler_png(&r.outputs[0]);
    assert_eq!((pw, ph), (w as u32, h as u32));
    let erro: u32 = px
        .iter()
        .zip(&cinza)
        .map(|(a, b)| (*a as i32 - *b as i32).unsigned_abs())
        .max()
        .unwrap();
    assert!(
        erro <= 6,
        "diferença máxima {erro} acima do esperado para JPEG q95"
    );
}

#[test]
fn jpeg_antigo_sem_soi_da_erro_claro() {
    let dir = tempfile::tempdir().unwrap();
    let tif = dir.path().join("x.tif");
    std::fs::write(&tif, tiff_jpeg_antigo(8, 8, &[1, 2, 3, 4, 5, 6])).unwrap();
    let e = convert(&tif, &dir.path().join("o"), None, Compression::Fast).unwrap_err();
    assert!(e.to_string().contains("SOI"), "{e}");
}

/// Confere que cada entrada da tabela xref aponta para "N 0 obj".
fn confere_xref(pdf: &[u8]) {
    let chave = b"startxref\n";
    let pos = pdf.windows(chave.len()).rposition(|w| w == chave).unwrap() + chave.len();
    let resto = std::str::from_utf8(&pdf[pos..]).unwrap();
    let ini: usize = resto.lines().next().unwrap().parse().unwrap();
    let tabela = std::str::from_utf8(&pdf[ini..pos]).unwrap();
    let mut linhas = tabela.lines();
    assert_eq!(linhas.next().unwrap(), "xref");
    let n: usize = linhas
        .next()
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    linhas.next(); // objeto 0
    for id in 1..n {
        let off: usize = linhas.next().unwrap()[..10].parse().unwrap();
        assert!(
            pdf[off..].starts_with(format!("{id} 0 obj").as_bytes()),
            "xref do objeto {id}"
        );
    }
}

#[test]
fn pdf_multipagina_gray() {
    let dir = tempfile::tempdir().unwrap();
    let tif = dir.path().join("a.tif");
    {
        let mut enc = TiffEncoder::new(BufWriter::new(File::create(&tif).unwrap())).unwrap();
        for _ in 0..3 {
            enc.write_image::<colortype::Gray8>(64, 48, &gradiente(64, 48))
                .unwrap();
        }
    }
    let saida = dir.path().join("a.pdf");
    let r = tiff_kit::pdf::convert(&tif, &saida, &Default::default()).unwrap();
    assert_eq!(r.pages, 3);
    let pdf = std::fs::read(&saida).unwrap();
    assert!(pdf.starts_with(b"%PDF-1.7"));
    assert!(String::from_utf8_lossy(&pdf).contains("/Count 3"));
    confere_xref(&pdf);
}

#[test]
fn pdf_jpeg_antigo_nao_recodifica() {
    let (w, h) = (32u16, 32u16);
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 90)
        .encode(
            &gradiente(w as u32, h as u32),
            w,
            h,
            jpeg_encoder::ColorType::Luma,
        )
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let tif = dir.path().join("o.tif");
    std::fs::write(&tif, tiff_jpeg_antigo(w, h, &jpeg)).unwrap();
    let saida = dir.path().join("o.pdf");
    tiff_kit::pdf::convert(&tif, &saida, &Default::default()).unwrap();
    let pdf = std::fs::read(&saida).unwrap();
    assert!(String::from_utf8_lossy(&pdf).contains("/Filter /DCTDecode"));
    assert!(
        pdf.windows(jpeg.len()).any(|j| j == jpeg.as_slice()),
        "bytes do JPEG preservados"
    );
    confere_xref(&pdf);
}

#[test]
fn pdf_com_falha_nao_deixa_arquivo() {
    let dir = tempfile::tempdir().unwrap();
    let tif = dir.path().join("x.tif");
    std::fs::write(&tif, tiff_jpeg_antigo(8, 8, &[1, 2, 3, 4, 5, 6])).unwrap();
    let saida = dir.path().join("x.pdf");
    assert!(tiff_kit::pdf::convert(&tif, &saida, &Default::default()).is_err());
    assert!(!saida.exists(), "PDF final não pode existir");
    assert!(
        !dir.path().join("x.pdf.parcial").exists(),
        "parcial removido"
    );
}
