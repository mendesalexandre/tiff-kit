# tiff-kit

Multi-page TIFF to PNG or **PDF/A** converter written in Rust, built for **large scanned archives**
(registry books, scanner output with hundreds of pages).

- Reads **one page at a time**: a 367 MB, 554-page TIFF converts to PDF in under a second and to PNG in ~11 s, using ~7 MB (PDF) / ~27 MB (PNG) of memory.
- Understands **old-style JPEG** (TIFF compression 6, common in legacy scanners), which ImageMagick/libtiff reject or decode poorly: the JPEG embedded in each page is extracted and used directly.
- Processes several files in parallel.
- PDF output is **PDF/A-3b** (or 2b) on PDF 1.7 by default, validated with [veraPDF](https://verapdf.org).

## Support

| Page type | Status |
|---|---|
| 1-bit (Group 4, Deflate, uncompressed) | OK (identical to ImageMagick in tests) |
| 8-bit gray and 8-bit RGB (RGB becomes luma in PNG) | OK |
| JPEG (compression 7) | OK |
| Old-style JPEG (compression 6, with `JPEGInterchangeFormat`) | OK |
| LZW / PackBits | delegated to the `tiff` crate, not tested here yet |
| Tiled TIFF, YCbCr in new-style JPEG, 16-bit | not validated |

Unsupported pages fail with a clear message and stop that file.

## Usage

```bash
cargo install --path .        # or download the binary from Releases

tiffkit info book.tif                         # pages, compression, color
tiffkit info book.tif --json

tiffkit png book.tif -o out/                  # out/book-0001.png, book-0002.png...
tiffkit png a.tif b.tif c.tif -o out/ -j 4    # 4 files in parallel
tiffkit png book.tif -o out/ --compression fast|default|best --json

tiffkit pdf book.tif -o out/                  # out/book.pdf (PDF/A-3b), one page per TIFF page
tiffkit pdf *.tif -o out/ -j 4 --dpi 300      # --dpi only applies when the TIFF has no resolution
tiffkit pdf book.tif -o out/ --pdfa-mode 2    # PDF/A-2b instead of the default 3b
tiffkit pdf book.tif -o out/ --no-pdfa        # plain PDF 1.7 (NOT PDF/A)
```

Library: `tiff_kit::info(path)`, `tiff_kit::convert(path, out_dir, prefix, compression)` and
`tiff_kit::pdf::convert(path, out_file, &Options)`.

## PDF

- **Old-style JPEG (compression 6):** the embedded JPEG goes into the PDF **without re-encoding** (`DCTDecode`), so there is no extra loss. Color is kept.
- **Group 4 (1-bit):** single-strip pages go into the PDF **as-is** (`CCITTFaxDecode`, no decoding, smaller file; ~25% smaller on a real sample, pixel-identical). Multi-strip or unusual pages fall back to Flate.
- **1-bit (other compressions), 8-bit gray, 8-bit RGB:** raw samples with Flate, lossless. 1-bit stays 1-bit (small PDFs).
- Page size comes from the TIFF resolution (tags 282/283/296); without it `--dpi` is used (default 300).
- The PDF is streamed page by page into `file.pdf.partial` and only receives its final name if **all** pages were converted and the count matches the TIFF. On error nothing is left under the final name.
- `info` only reads headers; the "no page lost" guarantee comes from the conversion itself (error and non-zero exit code).
- **PDF/A:** PDF 1.7 with XMP metadata, an sRGB `OutputIntent` and a trailer `/ID`. 0 failed rules in veraPDF, in CI and in manual tests with old-style JPEG, gray, RGB and 1-bit. With `--no-pdfa` the file is **not** PDF/A.
- Signing (e.g. ICP-Brasil/digital certificates) is out of scope: sign the produced PDF with your own tool.
- No text layer (OCR).
- Two inputs with the same base name (`a.tif` and `a.TIF`) are rejected, so one never overwrites the other.
- Exit codes: 0 = everything converted, 1 = some file failed, 2 = invalid usage or unreadable file.

## Development

```bash
cargo test    # tests generate their own TIFFs; no external file is needed
```

## Roadmap

- PDF/A-1b and 2u/3u (searchable text via OCR).
- Group 4 passthrough for multi-strip pages (one image per strip).
- Composer (Laravel) package that calls the binary.
- Linux aarch64 binaries.

## License

MIT.
