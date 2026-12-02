# tiff-kit

Conversor de TIFF multipágina para PNG, escrito em Rust, feito para **acervos digitalizados grandes**
(livros de cartório, arquivos de scanner com centenas de páginas).

- Lê **uma página por vez**: um TIFF de 367 MB e 554 páginas converte em ~11 s usando ~27 MB de memória.
- Entende o **JPEG "antigo"** (TIFF compressão 6, comum em scanners legados), que ImageMagick/libtiff recusam
  ou decodificam mal: o JPEG embutido em cada página é extraído e decodificado direto.
- Processa vários arquivos em paralelo.
- Saída em PNG de 8 bits em tons de cinza (pensado para OCR, visualização e arquivamento).

## Suporte

| Tipo de página | Situação |
|---|---|
| 1 bit (Group 4, Deflate, sem compressão) | ok (idêntico ao ImageMagick nos testes) |
| Cinza 8 bits e RGB 8 bits (RGB vira luma) | ok |
| JPEG (compressão 7) | ok |
| JPEG antigo (compressão 6, com `JPEGInterchangeFormat`) | ok |
| LZW / PackBits | delegado ao crate `tiff`, ainda sem teste próprio |
| TIFF em tiles, YCbCr em JPEG novo, 16 bits | não validado |

Páginas não suportadas falham com mensagem clara; o arquivo inteiro é interrompido nesse ponto.

## Uso

```bash
cargo install --path .        # ou baixe o binário em Releases

tiffkit info livro.tif                       # lista páginas, compressão, cor
tiffkit info livro.tif --json
tiffkit png livro.tif -s saida/              # saida/livro-0001.png, livro-0002.png...
tiffkit png a.tif b.tif c.tif -s saida/ -j 4 # 4 arquivos em paralelo
tiffkit png livro.tif -s saida/ --compressao fast|default|best --json
```

Como biblioteca: `tiff_kit::info(path)` e `tiff_kit::convert(path, saida, prefixo, compressao)`.

## Desenvolvimento

```bash
cargo test    # os testes geram seus próprios TIFFs; nenhum arquivo externo é necessário
```

## Roadmap

- Subcomando `pdf` (TIFF → PDF).
- Pacote Composer para Laravel que chama o binário.
- Binários para Linux aarch64.

## Licença

MIT.
