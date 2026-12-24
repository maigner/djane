//! `analyze`: measure tempo, beat grid and key of files or whole folders,
//! and write the results to their sidecar files.

use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Result, bail};
use clap::Args;
use djane_analysis::analyse::{analyse_file, fill_in};
use djane_analysis::decode::decode_file;
use djane_analysis::sidecar::{Sidecar, Source, Store};
use djane_library::meta::{file_stem, tagged_tempo_and_key};
use djane_library::scan::find_audio_files;
use djane_library::settings::Paths;

#[derive(Args)]
pub struct AnalyzeArgs {
    /// Audio files, or folders to go through
    #[arg(required = true)]
    paths: Vec<PathBuf>,

    /// Measure and print, but write no sidecar files (existing ones are not
    /// read either)
    #[arg(long)]
    dry_run: bool,

    /// Measure again even where a sidecar exists. Corrections made by hand
    /// are kept
    #[arg(long)]
    afresh: bool,

    /// Stop after this many files
    #[arg(long)]
    limit: Option<usize>,

    /// The app's data folder, if it is run with one (its --data-dir):
    /// sidecars of tracks in read-only folders are kept there
    #[arg(long, value_name = "FOLDER")]
    data_dir: Option<PathBuf>,
}

pub fn run(args: AnalyzeArgs) -> Result<()> {
    let mut files = Vec::new();
    for path in &args.paths {
        if path.is_dir() {
            files.extend(find_audio_files(path));
        } else if path.is_file() {
            files.push(path.clone());
        } else {
            bail!("{} does not exist", path.display());
        }
    }
    if let Some(limit) = args.limit {
        files.truncate(limit);
    }
    if files.is_empty() {
        bail!("no audio files found");
    }

    // The same places the app keeps sidecars in: next to the track, or,
    // for a folder that cannot be written to, its own folder for them.
    // (Without that the tool would not see what the app has measured and
    // corrected there, and have nowhere to put its own results.)
    let paths = match &args.data_dir {
        Some(dir) => Some(Paths::all_in(dir)),
        None => Paths::standard().ok(),
    };
    let store = Store { fallback_dir: paths.map(|p| p.sidecar_fallback_dir()) };
    println!(
        "{:>7} {:>4} {:>7}  {:<4} {:<9} {:>4}  {:>6} {:>5}  {:<12} track",
        "BPM", "sure", "ONE at", "key", "", "sure", "gain", "took", "tags say"
    );
    let started = Instant::now();
    let (mut done, mut failed) = (0usize, 0usize);
    for file in &files {
        let clock = Instant::now();
        let result = if args.dry_run {
            decode_file(file).and_then(|decoded| {
                let mut sidecar = Sidecar::new(Source::of(file, decoded.duration_s())?);
                fill_in(&mut sidecar, &decoded.samples, decoded.sample_rate);
                Ok(sidecar)
            })
        } else {
            analyse_file(&store, file, args.afresh)
        };
        let took = clock.elapsed().as_secs_f64();
        match result {
            Ok(sidecar) => {
                done += 1;
                println!("{}  {}", row(&sidecar, took, file), file_stem(file));
            }
            Err(e) => {
                failed += 1;
                println!("{:>60}  {}: {e:#}", "failed", file_stem(file));
            }
        }
    }

    let total = started.elapsed().as_secs_f64();
    println!(
        "\n{done} analysed{} in {total:.1} s ({:.2} s per track){}",
        if failed > 0 { format!(", {failed} failed") } else { String::new() },
        total / files.len() as f64,
        if args.dry_run { "; nothing written" } else { "" }
    );
    Ok(())
}

fn row(sidecar: &Sidecar, took_s: f64, file: &std::path::Path) -> String {
    let (tempo, one) = match (&sidecar.tempo, &sidecar.grid) {
        (Some(tempo), Some(grid)) => {
            let parts = tempo.map.segments.len();
            let bpm = if parts > 1 { format!("{:.1}×{parts}", tempo.bpm) } else { format!("{:.2}", tempo.bpm) };
            (bpm, format!("{:.3}", grid.one_s))
        }
        _ => ("-".into(), "-".into()),
    };
    let (camelot, name, key_sure) = match &sidecar.key {
        Some(key) => (key.camelot.clone(), key.name.clone(), format!("{:.0}%", key.confidence * 100.0)),
        None => ("-".into(), String::new(), "-".into()),
    };
    let (tag_bpm, tag_key) = tagged_tempo_and_key(file);
    let tags = match (tag_bpm, tag_key) {
        (None, None) => String::new(),
        (bpm, key) => format!(
            "{} {}",
            bpm.map_or("-".into(), |b| format!("{b:.1}")),
            key.unwrap_or_else(|| "-".into())
        ),
    };
    format!(
        "{tempo:>7} {:>4} {one:>7}  {camelot:<4} {name:<9} {key_sure:>4}  {:>+6.1} {took_s:>4.1}s  {tags:<12}",
        format!("{:.0}%", sidecar.analysis.confidence * 100.0),
        sidecar.gain_db.unwrap_or(0.0),
    )
}
