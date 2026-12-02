use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use rayon::prelude::*;
use tiff_kit::Compression;

#[derive(Parser)]
#[command(
    name = "tiffkit",
    version,
    about = "Converte TIFF multipágina em PNG usando pouca memória"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Clone, ValueEnum)]
enum Nivel {
    Fast,
    Default,
    Best,
}

#[derive(Subcommand)]
enum Cmd {
    /// Mostra páginas, dimensões, compressão e modo de cor (sem decodificar)
    Info {
        arquivo: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Converte cada página em PNG cinza de 8 bits
    Png {
        #[arg(required = true)]
        arquivos: Vec<PathBuf>,
        /// Pasta de saída (criada se não existir)
        #[arg(short, long)]
        saida: PathBuf,
        /// Quantos arquivos em paralelo
        #[arg(short, long, default_value_t = 1)]
        jobs: usize,
        #[arg(long, value_enum, default_value = "fast")]
        compressao: Nivel,
        /// Imprime o resultado em JSON (uma linha por arquivo)
        #[arg(long)]
        json: bool,
    },
    /// Converte cada TIFF em um PDF (uma página por página do TIFF)
    Pdf {
        #[arg(required = true)]
        arquivos: Vec<PathBuf>,
        /// Pasta de saída (criada se não existir); o PDF leva o nome do TIFF
        #[arg(short, long)]
        saida: PathBuf,
        #[arg(short, long, default_value_t = 1)]
        jobs: usize,
        /// Resolução assumida quando o TIFF não informa (define o tamanho da página)
        #[arg(long, default_value_t = 300.0)]
        dpi: f64,
        /// Parte do PDF/A (2 ou 3, conformance B, sobre PDF 1.7)
        #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u8).range(2..=3))]
        pdfa: u8,
        /// Gera PDF 1.7 comum, sem marcações PDF/A
        #[arg(long)]
        sem_pdfa: bool,
        #[arg(long)]
        json: bool,
    },
}

/// Recusa entradas que gerariam o mesmo nome de saída (ex.: `a.tif` e `a.TIF`), que se sobrescreveriam.
fn nomes_repetidos(arquivos: &[PathBuf]) -> Option<String> {
    let mut vistos = std::collections::HashMap::new();
    for a in arquivos {
        let nome = a
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if let Some(outro) = vistos.insert(nome.clone(), a) {
            return Some(format!(
                "{} e {} gerariam a mesma saída \"{nome}\"; converta separadamente ou renomeie",
                outro.display(),
                a.display()
            ));
        }
    }
    None
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Cmd::Pdf { arquivos, .. } | Cmd::Png { arquivos, .. } = &cli.cmd
        && let Some(msg) = nomes_repetidos(arquivos)
    {
        eprintln!("erro: {msg}");
        return ExitCode::from(2);
    }
    match cli.cmd {
        Cmd::Info { arquivo, json } => match tiff_kit::info(&arquivo) {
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
                eprintln!("erro: {e}");
                ExitCode::from(2)
            }
        },
        Cmd::Pdf {
            arquivos,
            saida,
            jobs,
            dpi,
            pdfa,
            sem_pdfa,
            json,
        } => {
            let opcoes = tiff_kit::pdf::Opcoes {
                dpi_padrao: dpi,
                pdfa: if sem_pdfa { None } else { Some(pdfa) },
            };
            rayon::ThreadPoolBuilder::new()
                .num_threads(jobs.max(1))
                .build_global()
                .ok();
            let resultados: Vec<_> = arquivos
                .par_iter()
                .map(|a| {
                    let nome = a
                        .file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                    (
                        a,
                        tiff_kit::pdf::convert(a, &saida.join(format!("{nome}.pdf")), &opcoes),
                    )
                })
                .collect();
            let mut falhas = 0;
            for (a, r) in resultados {
                match r {
                    Ok(s) if json => println!("{}", serde_json::to_string(&s).unwrap()),
                    Ok(s) => println!(
                        "{}: {} páginas -> {}",
                        a.display(),
                        s.pages,
                        s.output.display()
                    ),
                    Err(e) => {
                        falhas += 1;
                        eprintln!("{}: erro: {e}", a.display());
                    }
                }
            }
            if falhas > 0 {
                ExitCode::from(1)
            } else {
                ExitCode::SUCCESS
            }
        }
        Cmd::Png {
            arquivos,
            saida,
            jobs,
            compressao,
            json,
        } => {
            let nivel = match compressao {
                Nivel::Fast => Compression::Fast,
                Nivel::Default => Compression::Default,
                Nivel::Best => Compression::Best,
            };
            rayon::ThreadPoolBuilder::new()
                .num_threads(jobs.max(1))
                .build_global()
                .ok();
            let resultados: Vec<_> = arquivos
                .par_iter()
                .map(|a| (a, tiff_kit::convert(a, &saida, None, nivel)))
                .collect();
            let mut falhas = 0;
            for (a, r) in resultados {
                match r {
                    Ok(s) if json => println!("{}", serde_json::to_string(&s).unwrap()),
                    Ok(s) => println!("{}: {} páginas", a.display(), s.pages),
                    Err(e) => {
                        falhas += 1;
                        eprintln!("{}: erro: {e}", a.display());
                    }
                }
            }
            if falhas > 0 {
                ExitCode::from(1)
            } else {
                ExitCode::SUCCESS
            }
        }
    }
}
