use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use rayon::prelude::*;
use tiff_kit::Compression;

#[derive(Parser)]
#[command(
    name = "tiffkit",
    version,
    about = "Convert multi-page TIFF to PNG or PDF/A with low memory use"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Clone, ValueEnum)]
enum Level {
    Fast,
    Default,
    Best,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show pages, dimensions, compression and color mode (no decoding)
    Info {
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Convert each page to an 8-bit grayscale PNG
    Png {
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// Output directory (created if missing)
        #[arg(short, long)]
        output: PathBuf,
        /// How many files to process in parallel
        #[arg(short, long, default_value_t = 1)]
        jobs: usize,
        #[arg(long, value_enum, default_value = "fast")]
        compression: Level,
        /// Print the result as JSON (one line per file)
        #[arg(long)]
        json: bool,
    },
    /// Convert each TIFF to a PDF (one PDF page per TIFF page); PDF/A-3b on PDF 1.7 by default
    Pdf {
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// Output directory (created if missing); the PDF takes the TIFF's base name
        #[arg(short, long)]
        output: PathBuf,
        #[arg(short, long, default_value_t = 1)]
        jobs: usize,
        /// Resolution assumed when the TIFF has none (sets the page size)
        #[arg(long, default_value_t = 300.0)]
        dpi: f64,
        /// PDF/A part (2 or 3, conformance B, on top of PDF 1.7)
        #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u8).range(2..=3))]
        pdfa_mode: u8,
        /// Plain PDF 1.7, without PDF/A markers
        #[arg(long)]
        no_pdfa: bool,
        #[arg(long)]
        json: bool,
    },
}

/// Rejects inputs that would produce the same output name (e.g. `a.tif` and `a.TIF`), which would overwrite each other.
fn duplicate_names(files: &[PathBuf]) -> Option<String> {
    let mut seen = std::collections::HashMap::new();
    for f in files {
        let name = f
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if let Some(other) = seen.insert(name.clone(), f) {
            return Some(format!(
                "{} and {} would produce the same output \"{name}\"; convert them separately or rename one",
                other.display(),
                f.display()
            ));
        }
    }
    None
}

fn set_jobs(jobs: usize) {
    rayon::ThreadPoolBuilder::new()
        .num_threads(jobs.max(1))
        .build_global()
        .ok();
}

/// Prints per-file results and returns the exit code (1 if any file failed).
fn report<T: serde::Serialize>(
    results: Vec<(&PathBuf, tiff_kit::Result<T>)>,
    json: bool,
    describe: impl Fn(&PathBuf, &T) -> String,
) -> ExitCode {
    let mut failures = 0;
    for (f, r) in results {
        match r {
            Ok(s) if json => println!("{}", serde_json::to_string(&s).unwrap()),
            Ok(s) => println!("{}", describe(f, &s)),
            Err(e) => {
                failures += 1;
                eprintln!("{}: error: {e}", f.display());
            }
        }
    }
    if failures > 0 {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Cmd::Pdf { files, .. } | Cmd::Png { files, .. } = &cli.cmd
        && let Some(msg) = duplicate_names(files)
    {
        eprintln!("error: {msg}");
        return ExitCode::from(2);
    }
    match cli.cmd {
        Cmd::Info { file, json } => match tiff_kit::info(&file) {
            Ok(p) if json => {
                println!("{}", serde_json::to_string(&p).unwrap());
                ExitCode::SUCCESS
            }
            Ok(p) => {
                for x in &p {
                    println!(
                        "{:>4}  {}x{}  {}  {}",
                        x.index + 1,
                        x.width,
                        x.height,
                        x.compression,
                        x.color
                    );
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::from(2)
            }
        },
        Cmd::Png {
            files,
            output,
            jobs,
            compression,
            json,
        } => {
            let level = match compression {
                Level::Fast => Compression::Fast,
                Level::Default => Compression::Default,
                Level::Best => Compression::Best,
            };
            set_jobs(jobs);
            let results: Vec<_> = files
                .par_iter()
                .map(|f| (f, tiff_kit::convert(f, &output, None, level)))
                .collect();
            report(results, json, |f, s| {
                format!("{}: {} pages", f.display(), s.pages)
            })
        }
        Cmd::Pdf {
            files,
            output,
            jobs,
            dpi,
            pdfa_mode,
            no_pdfa,
            json,
        } => {
            let options = tiff_kit::pdf::Options {
                default_dpi: dpi,
                pdfa: if no_pdfa { None } else { Some(pdfa_mode) },
            };
            set_jobs(jobs);
            let results: Vec<_> = files
                .par_iter()
                .map(|f| {
                    let name = f
                        .file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                    (
                        f,
                        tiff_kit::pdf::convert(f, &output.join(format!("{name}.pdf")), &options),
                    )
                })
                .collect();
            report(results, json, |f, s| {
                format!(
                    "{}: {} pages -> {}",
                    f.display(),
                    s.pages,
                    s.output.display()
                )
            })
        }
    }
}
