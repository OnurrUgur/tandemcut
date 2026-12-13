//! `tandemcut models list|download`: the speech models transcribe uses (#15).

use std::io::Write;
use std::process::ExitCode;

use anyhow::{Result, anyhow};
use clap::Subcommand;
use serde_json::json;
use tandemcut_whisper::models::{self, Curl, Model, Purpose};

#[derive(Debug, Subcommand)]
pub enum ModelsCmd {
    /// List the models, their size and whether they are downloaded.
    List {
        /// Print the list as JSON.
        #[arg(long)]
        json: bool,
        /// Re-hash each downloaded file against its pinned SHA-256 (reads every file).
        #[arg(long)]
        check: bool,
    },
    /// Download a model into the cache folder, checking its SHA-256.
    Download {
        /// The model's name, from `tandemcut models list`.
        name: String,
        /// Download again even if the file is already there.
        #[arg(long)]
        force: bool,
    },
}

pub fn run(cmd: ModelsCmd) -> Result<ExitCode> {
    let dir = models::models_dir().ok_or(models::Error::NoCacheFolder)?;
    match cmd {
        ModelsCmd::List { json, check } => {
            let rows: Vec<_> = models::MODELS
                .iter()
                .map(|m| {
                    let path = models::path_in(&dir, m);
                    let checked = match (&path, check) {
                        (Some(p), true) => Some(models::verify(p, m)?),
                        _ => None,
                    };
                    Ok((m, path, checked))
                })
                .collect::<Result<_>>()?;
            if json {
                let list: Vec<_> = rows
                    .iter()
                    .map(|(m, path, checked)| {
                        let mut row = json!({
                            "name": m.name,
                            "purpose": purpose(m),
                            "file": m.file,
                            "megabytes": m.megabytes,
                            "sha256": m.sha256,
                            "url": m.url(),
                            "downloaded": path.is_some(),
                            "default": m.name == models::DEFAULT,
                        });
                        if let Some(ok) = checked {
                            row["hash_ok"] = json!(ok);
                        }
                        row
                    })
                    .collect();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({"folder": dir, "models": list}))?
                );
            } else {
                println!("Models in {}:", dir.display());
                for (m, path, checked) in &rows {
                    let state = match (path, checked) {
                        (None, _) => "not downloaded",
                        (Some(_), Some(false)) => "downloaded, HASH DOES NOT MATCH",
                        (Some(_), _) => "downloaded",
                    };
                    let default = if m.name == models::DEFAULT {
                        ", default"
                    } else {
                        ""
                    };
                    println!(
                        "  {:<14} {:>4} MB  {:<6} {state}{default}",
                        m.name,
                        m.megabytes,
                        purpose(m)
                    );
                }
            }
            let bad = rows.iter().any(|(_, _, c)| *c == Some(false));
            Ok(if bad {
                ExitCode::from(2)
            } else {
                ExitCode::SUCCESS
            })
        }
        ModelsCmd::Download { name, force } => {
            let model = models::find(&name)?;
            if !force && let Some(path) = models::path_in(&dir, model) {
                println!("{} is already downloaded: {}", model.name, path.display());
                return Ok(ExitCode::SUCCESS);
            }
            eprintln!(
                "Downloading {} (about {} MB) from {}",
                model.name,
                model.megabytes,
                model.url()
            );
            let mut shown = 0;
            let path = models::download(&dir, model, &Curl, &mut |bytes| {
                shown = report(model, bytes, shown);
            })
            .map_err(|e| anyhow!(e))?;
            eprintln!();
            println!("{} downloaded and checked: {}", model.name, path.display());
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn purpose(m: &Model) -> &'static str {
    match m.purpose {
        Purpose::Speech => "speech",
        Purpose::Vad => "vad",
    }
}

/// Prints the percentage on one stderr line when it moves by a whole percent, and returns it.
fn report(model: &Model, bytes: u64, shown: u64) -> u64 {
    let total = u64::from(model.megabytes.max(1)) * 1_000_000;
    let percent = (bytes * 100 / total).min(99);
    if percent > shown {
        eprint!("\r  {percent:>2}%  {:.1} MB", bytes as f64 / 1e6);
        let _ = std::io::stderr().flush();
    }
    percent.max(shown)
}
