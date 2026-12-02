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

tiffkit pdf livro.tif -s saida/              # saida/livro.pdf, uma página por página do TIFF
tiffkit pdf *.tif -s saida/ -j 4 --dpi 300   # --dpi só vale se o TIFF não informar resolução
```

Como biblioteca: `tiff_kit::info(path)` e `tiff_kit::convert(path, saida, prefixo, compressao)`.

## PDF

- **JPEG antigo (compressão 6):** o JPEG embutido vai para o PDF **sem recodificar** (`DCTDecode`), então não há perda adicional.
- **1 bit, cinza 8 bits, RGB 8 bits:** dados brutos com Flate, sem perda. 1 bit continua 1 bit (PDF pequeno).
- O tamanho da página sai da resolução do TIFF (tags 282/283/296); sem ela usa `--dpi` (padrão 300).
- O PDF é escrito em streaming, página a página, em `arquivo.pdf.parcial`, e só recebe o nome final se **todas** as páginas forem convertidas e a contagem bater com a do TIFF. Em erro, nada fica com o nome final.
- `info` só lê os cabeçalhos; a garantia de "nenhuma página perdida" vem da própria conversão (erro e código de saída ≠ 0).
- Não gera camada de texto (OCR) nem PDF/A.
- Diferente do `png`, o PDF mantém cor quando a página é colorida.

## Desenvolvimento

```bash
cargo test    # os testes geram seus próprios TIFFs; nenhum arquivo externo é necessário
```

## Roadmap

- `pdf` com Group 4 passando direto (`CCITTFaxDecode`), para PDFs ainda menores.
- Pacote Composer para Laravel que chama o binário.
- Binários para Linux aarch64.

## Licença

MIT.
