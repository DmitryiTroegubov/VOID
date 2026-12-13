mod analysis;
mod artwork;
mod cache;
mod camera;
mod galaxy;
mod library;
mod player;
mod playlists;
mod spotify;
mod storage;
mod ui;
#[cfg(windows)]
mod wave;

use anyhow::{bail, Context, Result};
use std::{env, path::PathBuf, process::ExitCode, time::Instant};

const HELP: &str = "VOID v0.0.8\n\nUsage:\n  void <folder>\n  void galaxy <folder>\n  void import <folder> <playlist>\n  void spotify <folder> [playlist-url-or-id]\n  void playlists <folder>\n  void index <folder>\n  void inspect <folder>\n  void analyze <file>\n  void compare <file-a> <file-b>\n";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("VOID: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let start = Instant::now();
    let args: Vec<_> = env::args_os().skip(1).collect();
    let (command, path) = match args.as_slice() {
        [] => {
            print!("{HELP}");
            return Ok(());
        }
        [flag] if flag == "--help" || flag == "-h" => {
            print!("{HELP}");
            return Ok(());
        }
        [flag] if flag == "--version" || flag == "-V" => {
            println!("void {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        [command, path] if command == "analyze" => {
            let (features, seconds) = profile(path)?;
            println!("{} ({seconds:.2} s)", PathBuf::from(path).display());
            println!("{}", serde_json::to_string_pretty(&features)?);
            return Ok(());
        }
        [command, a, b] if command == "compare" => {
            let (first, _) = profile(a)?;
            let (second, _) = profile(b)?;
            println!(
                "A  {}\nB  {}",
                PathBuf::from(a).display(),
                PathBuf::from(b).display()
            );
            for line in galaxy::compare(&first, &second).lines(&first, &second) {
                println!("{line}");
            }
            return Ok(());
        }
        [command, path] | [command, path, _] if command == "spotify" => ("spotify", path),
        [command, path, _] if command == "import" => ("import", path),
        [command, path] if command == "playlists" => ("playlists", path),
        [command, path] if command == "galaxy" => ("galaxy", path),
        [path] => ("play", path),
        [command, path] if command == "index" => ("index", path),
        [command, path] if command == "inspect" => ("inspect", path),
        _ => bail!("{HELP}"),
    };
    let root = PathBuf::from(path);
    anyhow::ensure!(root.is_dir(), "Folder does not exist: {}", root.display());
    let root = root.canonicalize().context("Opening library folder")?;
    if command == "index" {
        return cache::index(&root);
    }
    let app = ui::App::load(&root);
    match command {
        "spotify" => {
            return spotify::import(
                &root,
                args.get(2)
                    .map(|s| s.to_str().context("Invalid URL"))
                    .transpose()?,
                &app,
            )
        }
        "import"
            if args[2].to_str().is_some_and(|s| {
                s.starts_with("https://open.spotify.com/") || s.starts_with("spotify:playlist:")
            }) =>
        {
            return spotify::import(&root, args[2].to_str(), &app)
        }
        "import" => return playlists::import(&root, std::path::Path::new(&args[2]), &app),
        "playlists" => return playlists::report(&root, &app),

        _ => {}
    }
    if command == "inspect" {
        println!(
            "Library: {}\n{}\nLoad: {:.1} ms",
            root.display(),
            app.summary(),
            start.elapsed().as_secs_f64() * 1000.0
        );
        return Ok(());
    }
    ui::run(app, start)
}

fn profile(path: &std::ffi::OsStr) -> Result<(analysis::Features, f64)> {
    let file = std::path::Path::new(path);
    let (_, tags) = library::open(file).with_context(|| format!("Opening {}", file.display()))?;
    analysis::analyze(file, tags.seconds).with_context(|| format!("Analyzing {}", file.display()))
}
