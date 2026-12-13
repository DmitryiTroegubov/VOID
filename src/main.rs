mod analysis;
mod cache;
mod galaxy;
mod library;
mod player;
mod ui;

use anyhow::{bail, Context, Result};
use std::{env, path::PathBuf, process::ExitCode, time::Instant};

const HELP: &str = "VOID v0.0.1\n\nUsage:\n  void <folder>\n  void index <folder>\n  void inspect <folder>\n";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => { eprintln!("VOID: {err:#}"); ExitCode::FAILURE }
    }
}

fn run() -> Result<()> {
    let start = Instant::now();
    let args: Vec<_> = env::args_os().skip(1).collect();
    let (command, path) = match args.as_slice() {
        [] => { print!("{HELP}"); return Ok(()); }
        [flag] if flag == "--help" || flag == "-h" => { print!("{HELP}"); return Ok(()); }
        [flag] if flag == "--version" || flag == "-V" => { println!("void {}", env!("CARGO_PKG_VERSION")); return Ok(()); }
        [path] => ("play", path),
        [command, path] if command == "index" => ("index", path),
        [command, path] if command == "inspect" => ("inspect", path),
        _ => bail!("{HELP}"),
    };
    let root = PathBuf::from(path);
    anyhow::ensure!(root.is_dir(), "Folder does not exist: {}", root.display());
    let root = root.canonicalize().context("Opening library folder")?;
    if command == "index" { return cache::index(&root); }
    let app = ui::App::load(&root);
    if command == "inspect" {
        println!("Library: {}\n{}\nLoad: {:.1} ms", root.display(), app.summary(), start.elapsed().as_secs_f64() * 1000.0);
        return Ok(());
    }
    ui::run(app, start)
}
