//! Format-suite comparisons of Akousma against other decoders and the ffmpeg CLI.
//!
//! ```text
//! cargo run --release -- --format wav
//! ```
//!
//! With neither `--dir` nor `--corpus`, the suite's pinned corpus is used (its
//! manifest is embedded from `tools/corpora/<suite>.txt`). `--dir` recursively
//! collects files with the suite's registered extensions; `--corpus` adds the
//! files of a manifest. Inputs with the same basename are deduplicated. Each
//! in-process library has one untimed decode to capture output for comparison;
//! timed decodes are interleaved, and
//! the starting library rotates between iterations to reduce bias from execution
//! order. The median time is reported. The `ffmpeg` CLI is timed end to end on a
//! temporary file, including process startup, file reading, decoding and output.
//! Those measurements are not directly comparable with the in-process timings.
//! `ffprobe` provides the channel count for ffmpeg's raw `f32le` output.
//!
//! The Markdown report lists the machine, coverage, per-file results, decoding
//! times, output differences and rejections. It is generated and written to
//! `docs/comparison/<format>.md` by default, overwriting the previous snapshot
//! (`--out PATH` overrides); do not edit it by hand. Reports live under
//! `docs/comparison/`, one file per suite.
//!
//! Corpus files are pinned by URL and SHA-256 in `tools/corpora/<suite>.txt`
//! (`wav.txt`, `flac.txt`). They are downloaded to a temporary directory,
//! verified, used for the run and deleted afterward. Results depend on the
//! machine and corpus and should not be compared directly across different
//! setups.

#![forbid(unsafe_code)]

use std::fs;
use std::hint::black_box;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::formats::TrackType;
use symphonia::core::formats::probe::Hint;

use crate::corpus;
use crate::formats::{self, Suite};
use crate::markdown::cell as esc;
use crate::measure as timing;
use crate::samples;

const USAGE: &str =
    "usage: akousma-comparison --format ID [--dir PATH]... [--corpus FILE]... [--ffmpeg PATH]
    [--runs N] [--out PATH]";

/// One decoded file.
struct Decode {
    frames: u64,
    ns_per_frame: f64,
    samples: Vec<f32>,
}

/// Everything the suite's libraries and ffmpeg did with one file.
struct FileReport {
    name: String,
    libraries: Vec<(&'static str, Result<Decode, String>)>,
    /// `None` when `ffmpeg` is not available on this machine.
    ffmpeg: Option<Result<Decode, String>>,
}

impl FileReport {
    fn library(&self, id: &str) -> Option<&Result<Decode, String>> {
        self.libraries
            .iter()
            .find(|(name, _)| *name == id)
            .map(|(_, result)| result)
    }
}

fn collect(dir: &Path, files: &mut Vec<PathBuf>, suite: &Suite) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            eprintln!("akousma-comparison: cannot read {}: {e}", dir.display());
            return;
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => collect(&path, files, suite),
            Ok(_) => {
                let extension = path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .unwrap_or_default();
                if formats::by_extension(extension)
                    .is_some_and(|candidate| candidate.id == suite.id)
                {
                    files.push(path);
                }
            }
            Err(_) => {}
        }
    }
}

pub(crate) fn akousma_once(bytes: &[u8]) -> Result<(u32, Vec<f32>), String> {
    let decoded = akousma::decode_bytes(bytes.to_vec()).map_err(|e| e.to_string())?;
    Ok((u32::from(decoded.params.channels), decoded.samples))
}

pub(crate) fn symphonia_once(bytes: &[u8]) -> Result<(u32, Vec<f32>), String> {
    let stream = symphonia::core::io::MediaSourceStream::new(
        Box::new(Cursor::new(bytes.to_vec())),
        Default::default(),
    );
    let probe = symphonia::default::get_probe();
    let mut format = probe
        .probe(&Hint::new(), stream, Default::default(), Default::default())
        .map_err(|e| e.to_string())?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| "no audio track".to_string())?;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or_else(|| "not audio".to_string())?;
    let track_id = track.id;
    // Akousma verifies the stream MD5 when the stream declares one and
    // verifies nothing otherwise; give Symphonia the same work on the same
    // streams, so the timed runs compare like with like.
    let verify_md5 = params.verification_check.is_some();
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default().verify(verify_md5))
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    let mut channels = None;
    while let Some(packet) = format.next_packet().map_err(|e| e.to_string())? {
        if packet.track_id != track_id {
            continue;
        }
        let decoded = decoder.decode(&packet).map_err(|e| e.to_string())?;
        if channels.is_none() {
            channels = Some(decoded.spec().channels().count() as u32);
        }
        let needed = decoded.samples_interleaved();
        let start = out.len();
        out.resize(start + needed, 0.0);
        decoded.copy_to_slice_interleaved::<f32, _>(&mut out[start..]);
    }
    let channels = channels.ok_or_else(|| "nothing decoded".to_string())?;
    // Akousma fails the decode when the stream checksum mismatches; mirror
    // that so a corrupt file is rejected by both sides instead of only
    // showing up as a sample difference.
    if decoder.finalize().verify_ok == Some(false) {
        return Err("stream verification failed".to_string());
    }
    Ok((channels, out))
}

/// The per-library result of one warm-up decode.
struct WarmUp {
    frames: u64,
    samples: Vec<f32>,
}

/// One untimed decode per suite library (kept for the sample comparison), then
/// `runs` timed decodes interleaved in a rotating order. Every failure is
/// independent: one library rejecting the file does not affect the others.
/// The median nanoseconds per frame is reported.
fn time_runs_interleaved(
    libraries: &[formats::Library],
    bytes: &[u8],
    runs: usize,
) -> Vec<Result<Decode, String>> {
    let count = libraries.len();
    let mut states: Vec<Result<WarmUp, String>> =
        std::iter::repeat_with(|| Err("not run".to_string()))
            .take(count)
            .collect();
    for (index, library) in libraries.iter().enumerate() {
        states[index] = match (library.decode)(bytes) {
            Ok((channels, samples)) if channels > 0 => {
                let frames = samples.len() as u64 / u64::from(channels);
                match frames {
                    0 => Err("no frames decoded".to_string()),
                    frames => Ok(WarmUp { frames, samples }),
                }
            }
            Ok(_) => Err("zero channels decoded".to_string()),
            Err(error) => Err(error),
        };
    }
    let mut timed: Vec<Vec<f64>> = (0..count).map(|_| Vec::with_capacity(runs)).collect();
    for iteration in 0..runs {
        for offset in 0..count {
            let index = (iteration + offset) % count;
            if states[index].is_err() {
                continue;
            }
            let (decoded, elapsed) = timing::time(|| (libraries[index].decode)(bytes));
            match decoded {
                Ok((channels, samples)) if channels > 0 => {
                    black_box(&samples);
                    let frames = samples.len() as u64 / u64::from(channels);
                    if frames == 0 {
                        states[index] = Err("no frames decoded".to_string());
                    } else {
                        timed[index].push(elapsed.as_nanos() as f64 / frames as f64);
                    }
                }
                Ok(_) => states[index] = Err("zero channels decoded".to_string()),
                Err(error) => states[index] = Err(error),
            }
        }
    }
    states
        .into_iter()
        .enumerate()
        .map(|(index, state)| match state {
            Ok(WarmUp { frames, samples }) => {
                let median = timing::median(&mut timed[index]).expect("positive run count");
                Ok(Decode {
                    frames,
                    ns_per_frame: median,
                    samples,
                })
            }
            Err(error) => Err(error),
        })
        .collect()
}

/// Executable names to try for `ffmpeg` and friends, per platform.
fn exe_names(name: &str) -> Vec<String> {
    match cfg!(windows) {
        true => vec![format!("{name}.exe"), name.to_string()],
        false => vec![name.to_string()],
    }
}

fn search_path(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .flat_map(|dir| exe_names(name).into_iter().map(move |exe| dir.join(exe)))
        .find(|candidate| candidate.is_file())
}

/// Finds `ffmpeg` beside this executable. The suite usually runs from
/// `target/release` (`cargo run --release`, `cargo flamegraph`), which is
/// where a hand-placed `ffmpeg.exe` ends up, while a bare name resolves
/// against the package directory the process starts in — never the
/// executable's own directory.
fn beside_current_exe(name: &str) -> Option<PathBuf> {
    let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    exe_names(name)
        .into_iter()
        .map(|exe| dir.join(exe))
        .find(|candidate| candidate.is_file())
}

fn first_line(program: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
}

/// The `ffmpeg` command line, located once for the whole run.
struct Ffmpeg {
    program: PathBuf,
    ffprobe: PathBuf,
    version: String,
}

impl Ffmpeg {
    /// Find `ffmpeg` beside this executable or in `PATH` (and `ffprobe`
    /// beside `ffmpeg` or in `PATH`); `None` when not found.
    fn find(explicit: Option<PathBuf>) -> Option<Ffmpeg> {
        let program = explicit
            .or_else(|| beside_current_exe("ffmpeg"))
            .or_else(|| search_path("ffmpeg"))?;
        let beside = program
            .parent()
            .map(|dir| {
                dir.join(if cfg!(windows) {
                    "ffprobe.exe"
                } else {
                    "ffprobe"
                })
            })
            .filter(|candidate| candidate.is_file());
        let ffprobe = beside.or_else(|| search_path("ffprobe"))?;
        let version = first_line(&program, &["-version"])
            .map(|line| {
                line.split_whitespace()
                    .take(3)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_else(|| "ffmpeg (version unknown)".to_string());
        Some(Ffmpeg {
            program,
            ffprobe,
            version,
        })
    }

    /// The channel count of the first audio stream, from `ffprobe`.
    fn channels(&self, file: &Path) -> Result<u32, String> {
        let output = Command::new(&self.ffprobe)
            .args([
                "-v",
                "error",
                "-select_streams",
                "a:0",
                "-show_entries",
                "stream=channels",
                "-of",
                "csv=p=0",
            ])
            .arg(file)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("cannot run {}: {e}", self.ffprobe.display()))?;
        if !output.status.success() {
            return Err(format!("ffprobe exited with {}", output.status));
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let text = text.trim();
        text.parse::<u32>()
            .ok()
            .filter(|channels| *channels > 0)
            .ok_or_else(|| format!("ffprobe: unexpected output `{text}`"))
    }

    /// Decode one file end to end; `channels` comes from `ffprobe`.
    fn decode(&self, file: &Path, channels: u32) -> Result<(u32, Vec<f32>), String> {
        let output = Command::new(&self.program)
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-threads",
                "1",
                "-i",
            ])
            .arg(file)
            .args(["-f", "f32le", "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| format!("cannot run {}: {e}", self.program.display()))?;
        if !output.status.success() {
            let first = String::from_utf8_lossy(&output.stderr)
                .lines()
                .next()
                .unwrap_or_default()
                .trim()
                .to_string();
            return Err(if first.is_empty() {
                format!("ffmpeg exited with {}", output.status)
            } else {
                first
            });
        }
        let (raw_samples, remainder) = output.stdout.as_chunks::<4>();
        if !remainder.is_empty() {
            return Err("ffmpeg returned an incomplete f32 sample".into());
        }
        let samples = raw_samples
            .iter()
            .map(|sample| f32::from_le_bytes(*sample))
            .collect();
        Ok((channels, samples))
    }

    /// One warm-up decode (kept for the sample comparison), then `runs` timed end-to-end decodes.
    fn time_runs(&self, file: &Path, runs: usize) -> Result<Decode, String> {
        let channels = self.channels(file)?;
        let (_, samples) = self.decode(file, channels)?;
        let frames = samples.len() as u64 / u64::from(channels);
        if frames == 0 {
            return Err("no frames decoded".into());
        }
        let mut ns = Vec::with_capacity(runs);
        for _ in 0..runs {
            let (decoded, elapsed) = timing::time(|| self.decode(file, channels));
            let decoded = decoded?;
            black_box(&decoded.1);
            ns.push(elapsed.as_nanos() as f64 / frames as f64);
        }
        let median = timing::median(&mut ns).ok_or("no timed runs")?;
        Ok(Decode {
            frames,
            ns_per_frame: median,
            samples,
        })
    }
}

/// Parses a manifest's text and fetches its pinned files into `dir`, verifying
/// each SHA-256. The shared corpus module owns parsing and the verified download.
fn fetch_manifest(text: &str, dir: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = corpus::parse(text)?;
    corpus::fetch(&entries, dir, false)
}

/// `(OS, CPU)`: the Linux distribution and the CPU model where the system tells them.
fn machine() -> (String, String) {
    let read = |path| std::fs::read_to_string(path).unwrap_or_default();
    let (release, cpuinfo) = (read("/etc/os-release"), read("/proc/cpuinfo"));
    let distribution = release
        .lines()
        .find_map(|l| l.strip_prefix("PRETTY_NAME="))
        .unwrap_or_default();
    let model = cpuinfo
        .lines()
        .find_map(|l| l.strip_prefix("model name")?.split(':').nth(1));
    let cpu = (model.map(|m| m.trim().to_string()))
        .or_else(|| first_line(Path::new("sysctl"), &["-n", "machdep.cpu.brand_string"]))
        .or_else(|| std::env::var("PROCESSOR_IDENTIFIER").ok())
        .unwrap_or_else(|| "unknown".into());
    let threads = std::thread::available_parallelism().map_or(0, |n| n.get());
    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
    (
        // No distribution name outside Linux: no trailing space either.
        format!("{os} {arch} {}", distribution.trim_matches('"'))
            .trim_end()
            .to_string(),
        format!("{cpu}, {threads} logical CPUs"),
    )
}

/// `YYYY-MM-DD` in UTC.
fn utc_today() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let z = days + 719_468;
    let era_numerator = if z >= 0 { z } else { z - 146_096 };
    let era = era_numerator / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

/// One line of an error, for the rejections sections.
fn trim_err(error: &str) -> String {
    let first = error.lines().next().unwrap_or_default().trim();
    let mut out: String = esc(first);
    if out.chars().count() > 140 {
        out = out.chars().take(140).collect::<String>() + "...";
    }
    out
}

fn fmt_ns(value: f64) -> String {
    match value >= 1000.0 {
        true => format!("{value:.0}"),
        false => format!("{value:.2}"),
    }
}

/// The largest absolute difference of two outputs, or why it is not shown.
fn diff_cell(ak: &Result<Decode, String>, other: &Result<Decode, String>) -> String {
    match (ak, other) {
        (Ok(a), Ok(s)) => {
            if a.frames == s.frames && a.samples.len() == s.samples.len() {
                if samples::bit_identical(&a.samples, &s.samples) {
                    "identical".to_string()
                } else {
                    let difference =
                        samples::max_abs_diff(&a.samples, &s.samples).unwrap_or_default();
                    format!("{difference:.3e}")
                }
            } else {
                format!("frames differ ({} vs {})", a.frames, s.frames)
            }
        }
        _ => "—".to_string(),
    }
}

fn ns_cell(decode: &Result<Decode, String>) -> Option<f64> {
    decode.as_ref().ok().map(|d| d.ns_per_frame)
}

/// How many files decoded to bit-identical samples, `identical/total`.
fn bit_identical(files: &[FileReport], reference: &str, other: &str) -> String {
    let mut total = 0usize;
    let mut identical = 0usize;
    for file in files {
        let (Some(Ok(reference)), Some(Ok(other))) =
            (file.library(reference), result_for(file, other))
        else {
            continue;
        };
        total += 1;
        if reference.frames == other.frames
            && samples::bit_identical(&reference.samples, &other.samples)
        {
            identical += 1;
        }
    }
    format!("{identical}/{total}")
}

/// The summary of one file row of the capability table.
fn capability_cell(decode: &Result<Decode, String>) -> &'static str {
    match decode {
        Ok(_) => "✔️",
        Err(_) => "❌",
    }
}

/// One library result, including the optional command-line decoder.
fn result_for<'a>(file: &'a FileReport, library: &str) -> Option<&'a Result<Decode, String>> {
    match library {
        "ffmpeg" => file.ffmpeg.as_ref(),
        _ => file.library(library),
    }
}

fn build_report(
    suite: &Suite,
    files: &[FileReport],
    runs: usize,
    machine: &(String, String),
    ffmpeg: &Option<Ffmpeg>,
) -> String {
    let n = files.len();
    let (os, cpu) = machine;
    let mut out = String::new();
    out.push_str(&format!("# {} decoding comparison\n\n", suite.title));
    out.push_str("Generated by `tools/comparison` with `--out`; do not edit by hand.\n\n");
    out.push_str(concat!(
        "Results depend on the machine, compiler, library versions and corpus. Compare\n",
        "timings within this report and column. Bold marks the lowest in-process time.\n",
        "The `ffmpeg` column includes process overhead and is not directly comparable.\n",
        "`—` means no result.\n\n",
    ));
    out.push_str(suite.notes);

    out.push_str("## Environment\n\n");
    out.push_str("| Field | Value |\n|---|---|\n");
    out.push_str(&format!("| OS | {} |\n", esc(os)));
    out.push_str(&format!("| CPU | {} |\n", esc(cpu)));
    out.push_str(&format!("| rustc | {} |\n", esc(env!("BENCH_RUSTC"))));
    let mut library_versions: Vec<String> = env!("BENCH_LIBRARIES")
        .split(", ")
        .filter(|version| {
            version
                .split_once(' ')
                .is_some_and(|(name, _)| suite.libraries.iter().any(|library| library.id == name))
        })
        .map(str::to_string)
        .collect();
    match ffmpeg {
        Some(ffmpeg) => library_versions.push(esc(&ffmpeg.version)),
        None => library_versions.push("ffmpeg not in PATH".to_string()),
    }
    out.push_str(&format!(
        "| Libraries | {} |\n\n",
        library_versions.join(", ")
    ));

    let mut library_ids: Vec<&str> = suite.libraries.iter().map(|library| library.id).collect();
    library_ids.push("ffmpeg");
    let decoded = |name: &str| -> usize {
        files
            .iter()
            .filter(|file| result_for(file, name).is_some_and(|result| result.is_ok()))
            .count()
    };
    out.push_str("## Coverage\n\n");
    out.push_str("| Library | Decoded |\n|---|---:|\n");
    for name in &library_ids {
        if *name == "ffmpeg" && ffmpeg.is_none() {
            out.push_str("| ffmpeg | not in PATH |\n");
        } else {
            out.push_str(&format!("| {name} | {} / {n} |\n", decoded(name)));
        }
    }
    out.push('\n');

    let table_header = |align: &str| {
        format!(
            "| File | {} |\n|---|{}\n",
            library_ids.join(" | "),
            format!("{align}|").repeat(library_ids.len())
        )
    };
    out.push_str("## Capability by file\n\n");
    out.push_str("✔️ decoded · ❌ rejected.\n\n");
    out.push_str(&table_header(":-:"));
    for file in files {
        let cells: Vec<String> = library_ids
            .iter()
            .map(|library| match result_for(file, library) {
                Some(result) => capability_cell(result).to_string(),
                None => "—".to_string(),
            })
            .collect();
        out.push_str(&format!(
            "| {} | {} |\n",
            esc(&file.name),
            cells.join(" | ")
        ));
    }
    out.push('\n');

    out.push_str("## Decoding speed\n\n");
    out.push_str(
        "nanoseconds per frame, lower is better. The `ffmpeg` column is end to end (process start-up, reading a temporary file, decoding and the pipe) and is not comparable with the in-process rows. `—` means the library did not decode the file.\n\n",
    );
    out.push_str(&table_header("---:"));
    for file in files {
        let values: Vec<Option<f64>> = suite
            .libraries
            .iter()
            .map(|library| result_for(file, library.id).and_then(ns_cell))
            .collect();
        let best = values.iter().flatten().copied().reduce(f64::min);
        let mut cells: Vec<String> = values
            .into_iter()
            .map(|value| match value {
                Some(value) if best == Some(value) => format!("**{}**", fmt_ns(value)),
                Some(value) => fmt_ns(value),
                None => "—".to_string(),
            })
            .collect();
        cells.push(
            result_for(file, "ffmpeg")
                .and_then(ns_cell)
                .map_or_else(|| "—".to_string(), fmt_ns),
        );
        out.push_str(&format!(
            "| {} | {} |\n",
            esc(&file.name),
            cells.join(" | ")
        ));
    }
    out.push('\n');

    for library in suite
        .libraries
        .iter()
        .filter(|library| library.id != "akousma")
    {
        let mut ratios: Vec<f64> = files
            .iter()
            .filter_map(|file| {
                let akousma = file.library("akousma")?.as_ref().ok()?;
                let other = file.library(library.id)?.as_ref().ok()?;
                Some(other.ns_per_frame / akousma.ns_per_frame)
            })
            .collect();
        match timing::median(&mut ratios) {
            Some(median) => out.push_str(&format!(
                "- `{}`: median `{}` / akousma ratio (ns per frame) {median:.2}, on {} file(s) both decoded.\n",
                library.id,
                library.id,
                ratios.len()
            )),
            None => out.push_str(&format!("- `{}`: no file both decoded.\n", library.id)),
        }
    }
    out.push('\n');

    let difference_libraries: Vec<&str> = suite
        .libraries
        .iter()
        .filter(|library| library.id != "akousma")
        .map(|library| library.id)
        .chain(std::iter::once("ffmpeg"))
        .collect();
    out.push_str("## Sample difference\n\n");
    out.push_str(
        "The largest absolute difference of the interleaved `f32` outputs against akousma. `identical` means bit-equal samples; `frames differ (a vs b)` means the libraries disagreed on how many frames the file holds; `—` means a decoder did not decode the file.\n\n",
    );
    out.push_str(&format!(
        "| File | {} |\n|---|{}\n",
        difference_libraries.join(" | "),
        "---|".repeat(difference_libraries.len())
    ));
    for file in files {
        let akousma = file
            .library("akousma")
            .expect("every suite includes the Akousma reference");
        let cells: Vec<String> = difference_libraries
            .iter()
            .map(|library| {
                result_for(file, library)
                    .map_or_else(|| "—".to_string(), |other| diff_cell(akousma, other))
            })
            .collect();
        out.push_str(&format!(
            "| {} | {} |\n",
            esc(&file.name),
            cells.join(" | ")
        ));
    }
    out.push('\n');
    let mut identical = Vec::new();
    for library in suite
        .libraries
        .iter()
        .filter(|library| library.id != "akousma")
    {
        identical.push(format!(
            "`{}` {}",
            library.id,
            bit_identical(files, "akousma", library.id)
        ));
    }
    if ffmpeg.is_some() {
        identical.push(format!(
            "`ffmpeg` {}",
            bit_identical(files, "akousma", "ffmpeg")
        ));
    }
    out.push_str(&format!(
        "Bit-identical outputs: {}.\n\n",
        identical.join(", ")
    ));

    let mut rejections: Vec<(&str, Vec<(String, String)>)> = Vec::new();
    for library in &library_ids {
        let mut rows = Vec::new();
        for file in files {
            let error = result_for(file, library).and_then(|result| result.as_ref().err());
            if let Some(error) = error {
                rows.push((file.name.clone(), error.clone()));
            }
        }
        if !rows.is_empty() {
            rejections.push((library, rows));
        }
    }
    if !rejections.is_empty() {
        out.push_str("## Rejections\n\n");
        for (name, rows) in &rejections {
            out.push_str(&format!("### `{name}`\n\n"));
            for (name, error) in rows {
                out.push_str(&format!("- `{}`: {}\n", esc(name), trim_err(error)));
            }
            out.push('\n');
        }
    }

    out.push_str("## How to read\n\n");
    out.push_str(&format!(
        "- nanoseconds per frame is the time of a whole file divided by the number of frames the decoder produced; every value is the median of {runs} timed decodes after one warm-up decode; the in-process libraries are timed one after another within each iteration and the starting library rotates every iteration, except the `ffmpeg` column, whose `--runs` are end to end. A difference of a tenth or less on a single row is within machine noise and should be read as a tie.\n"
    ));
    out.push_str("- Ratios are other / akousma nanoseconds per frame, computed only over files both libraries decoded; a ratio below 1 means the other library took less time. Bold compares the in-process values within each column.\n");
    out.push_str("- The `ffmpeg` numbers include the process start-up, the reading of a temporary file, the decoding, the conversion and the pipe, so they are not comparable with the in-process rows and are excluded from the ratios.\n");
    out.push_str(suite.frame_difference_note);
    out.push_str(&format!(
        "- Generated on {} from {n} file(s); pass the same `--format {}`, `--dir`, `--runs` and `--out` to reproduce.\n",
        utc_today(),
        suite.id
    ));
    out.push_str("\n*Machine-specific snapshot. Do not edit.*\n");
    out
}

struct Args {
    format: String,
    dirs: Vec<PathBuf>,
    corpus: Vec<PathBuf>,
    ffmpeg: Option<PathBuf>,
    runs: usize,
    out: Option<PathBuf>,
}

fn parse_args() -> Result<Args, String> {
    let mut format = None;
    let mut dirs = Vec::new();
    let mut corpus = Vec::new();
    let mut ffmpeg = None;
    let mut runs = 100usize;
    let mut out = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--format" => {
                if format.is_some() {
                    return Err("--format given twice".into());
                }
                format = Some(args.next().ok_or("--format needs a value")?);
            }
            "--dir" => dirs.push(PathBuf::from(args.next().ok_or("--dir needs a value")?)),
            "--corpus" => corpus.push(PathBuf::from(args.next().ok_or("--corpus needs a value")?)),
            "--ffmpeg" => {
                if ffmpeg.is_some() {
                    return Err("--ffmpeg given twice".into());
                }
                ffmpeg = Some(PathBuf::from(args.next().ok_or("--ffmpeg needs a value")?));
            }
            "--runs" => {
                let value = args.next().ok_or("--runs needs a value")?;
                runs = value
                    .parse::<usize>()
                    .ok()
                    .filter(|runs| *runs > 0)
                    .ok_or_else(|| format!("--runs: not a positive integer: {value}"))?;
            }
            "--out" => {
                if out.is_some() {
                    return Err("--out given twice".into());
                }
                out = Some(PathBuf::from(args.next().ok_or("--out needs a value")?));
            }
            other => return Err(format!("unknown argument {other}\n{USAGE}")),
        }
    }
    let format = format.ok_or_else(|| format!("--format is required\n{USAGE}"))?;
    if formats::by_id(&format).is_none() {
        return Err(format!(
            "unknown format `{format}`; choose a registered suite"
        ));
    }
    // With neither --dir nor --corpus the suite's pinned corpus is used.
    Ok(Args {
        format,
        dirs,
        corpus,
        ffmpeg,
        runs,
        out,
    })
}

fn run() -> Result<(), String> {
    let args = parse_args()?;
    let temp_root = std::env::temp_dir().join(format!("akousma-comparison-{}", std::process::id()));
    let outcome = work(&args, &temp_root);
    if temp_root.exists() {
        let _ = fs::remove_dir_all(&temp_root);
    }
    outcome
}

fn work(args: &Args, temp_root: &Path) -> Result<(), String> {
    let suite =
        formats::by_id(&args.format).ok_or_else(|| format!("unknown format `{}`", args.format))?;
    let mut files = Vec::new();
    for dir in &args.dirs {
        collect(dir, &mut files, suite);
    }
    let corpus_dir = temp_root.join("corpus");
    if args.dirs.is_empty() && args.corpus.is_empty() {
        // No explicit input: the suite's pinned corpus (its embedded manifest).
        files.extend(fetch_manifest(suite.manifest, &corpus_dir)?);
    } else {
        for list in &args.corpus {
            let text = fs::read_to_string(list)
                .map_err(|e| format!("cannot read {}: {e}", list.display()))?;
            files.extend(fetch_manifest(&text, &corpus_dir)?);
        }
    }
    files.retain(|path| {
        let extension = path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default();
        formats::by_extension(extension).is_some_and(|candidate| candidate.id == suite.id)
    });
    if files.is_empty() {
        return Err(format!("no `{}` inputs found", suite.id));
    }
    // Inputs with the same basename are deduplicated, including across directories and manifests.
    let mut seen = std::collections::HashSet::new();
    files.retain(|path| {
        let key = path
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_default();
        seen.insert(key)
    });
    files.sort();

    let ffmpeg = Ffmpeg::find(args.ffmpeg.clone());
    if ffmpeg.is_none() {
        eprintln!("akousma-comparison: ffmpeg not found; the ffmpeg rows are `—`");
    }

    let mut temp_made = temp_root.exists();
    let mut reports = Vec::with_capacity(files.len());
    for (index, path) in files.iter().enumerate() {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) => {
                eprintln!("akousma-comparison: cannot read {}: {e}", path.display());
                continue;
            }
        };
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        let measured = time_runs_interleaved(suite.libraries, &bytes, args.runs);
        let libraries = suite
            .libraries
            .iter()
            .zip(measured)
            .map(|(library, result)| (library.id, result))
            .collect();
        let ffmpeg_result = ffmpeg.as_ref().map(|ff| {
            if !temp_made {
                if let Err(e) = fs::create_dir_all(temp_root) {
                    return Err(format!("cannot create {}: {e}", temp_root.display()));
                }
                temp_made = true;
            }
            let tmp = temp_root.join(format!("input-{index}.{}", suite.temporary_extension));
            match fs::write(&tmp, &bytes) {
                Ok(()) => ff.time_runs(&tmp, args.runs),
                Err(e) => Err(format!("cannot write {}: {e}", tmp.display())),
            }
        });
        reports.push(FileReport {
            name,
            libraries,
            ffmpeg: ffmpeg_result,
        });
    }
    let machine = machine();
    let report = build_report(suite, &reports, args.runs, &machine, &ffmpeg);
    let path = args
        .out
        .clone()
        .unwrap_or_else(|| default_report_path(suite.id));
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    fs::write(&path, report).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    eprintln!("wrote {} comparison report to {}", suite.id, path.display());
    Ok(())
}

/// The canonical report path `docs/comparison/<format>.md`, relative to the
/// repository root (derived from the package directory, not the current dir).
/// Without `--out` a run overwrites this snapshot, exactly like the benchmark
/// tool overwrites `docs/benchmarks/<format>.md`.
fn default_report_path(format: &str) -> PathBuf {
    let package = Path::new(env!("CARGO_MANIFEST_DIR"));
    let repository = package.parent().and_then(Path::parent).unwrap_or(package);
    repository
        .join("docs")
        .join("comparison")
        .join(format!("{format}.md"))
}

pub(crate) fn entrypoint() {
    if let Err(error) = run() {
        eprintln!("akousma-comparison: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decoded(ns_per_frame: f64, samples: &[f32]) -> Result<Decode, String> {
        Ok(Decode {
            frames: 1,
            ns_per_frame,
            samples: samples.to_vec(),
        })
    }

    #[test]
    fn report_columns_follow_the_selected_suite_and_optional_ffmpeg() {
        let files = [FileReport {
            name: "tone.wav".into(),
            libraries: vec![
                ("akousma", decoded(2.0, &[0.25, -0.25])),
                ("symphonia", decoded(3.0, &[0.25, -0.25])),
                ("hound", decoded(4.0, &[0.25, -0.25])),
            ],
            ffmpeg: None,
        }];
        let report = build_report(
            &formats::wav::SUITE,
            &files,
            1,
            &("test OS".into(), "test CPU".into()),
            &None,
        );

        assert!(report.contains("| File | akousma | symphonia | hound | ffmpeg |"));
        // Separator rows carry one column per library, with no trailing empty `||`.
        assert!(report.contains("|---|:-:|:-:|:-:|:-:|\n"));
        assert!(report.contains("|---|---:|---:|---:|---:|\n"));
        assert!(report.contains("|---|---|---|---|\n"));
        assert!(!report.contains("||"));
        assert!(report.contains("| ffmpeg | not in PATH |"));
        assert!(report.contains("| tone.wav | ✔️ | ✔️ | ✔️ | — |"));
        assert!(report.contains("Bit-identical outputs: `symphonia` 1/1, `hound` 1/1."));
        assert!(!report.contains("| claxon |"));
    }

    #[test]
    fn flac_report_uses_claxon_and_drops_hound() {
        let files = [FileReport {
            name: "tone.flac".into(),
            libraries: vec![
                ("akousma", decoded(2.0, &[0.25, -0.25])),
                ("symphonia", decoded(3.0, &[0.25, -0.25])),
                ("claxon", decoded(4.0, &[0.25, -0.25])),
            ],
            ffmpeg: None,
        }];
        let report = build_report(
            &formats::flac::SUITE,
            &files,
            1,
            &("test OS".into(), "test CPU".into()),
            &None,
        );

        assert!(report.contains("# FLAC decoding comparison"));
        assert!(report.contains("| File | akousma | symphonia | claxon | ffmpeg |"));
        assert!(report.contains("|---|:-:|:-:|:-:|:-:|\n"));
        assert!(!report.contains("||"));
        assert!(!report.contains("| hound |"));
        assert!(report.contains("| tone.flac | ✔️ | ✔️ | ✔️ | — |"));
        assert!(report.contains("Bit-identical outputs: `symphonia` 1/1, `claxon` 1/1."));
    }

    #[test]
    fn suites_are_registered_by_id_and_extension() {
        assert_eq!(formats::by_id("wav").map(|s| s.id), Some("wav"));
        assert_eq!(formats::by_id("flac").map(|s| s.id), Some("flac"));
        assert_eq!(formats::by_extension("flac").map(|s| s.id), Some("flac"));
        assert_eq!(formats::by_extension("FLA").map(|s| s.id), Some("flac"));
        assert_eq!(formats::by_extension("wav").map(|s| s.id), Some("wav"));
        assert!(formats::by_id("mp3").is_none());
    }

    #[test]
    fn suite_manifests_are_embedded_and_parse() {
        for suite in formats::ALL {
            let entries = corpus::parse(suite.manifest).expect("embedded manifest parses");
            assert!(!entries.is_empty(), "{} manifest is empty", suite.id);
        }
    }
}
