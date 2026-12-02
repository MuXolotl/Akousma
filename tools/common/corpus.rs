//! Pinned-corpus manifests and verified downloads, shared by the tools.
//!
//! A manifest is a text list of `URL SHA-256` lines; blank lines and `#`
//! comments are skipped. [`parse`] validates every digest and file name and
//! rejects duplicate names. [`fetch`] downloads each entry with `curl`,
//! verifies its SHA-256 and saves it atomically (a `.part` file renamed into
//! place only after the hash matches). The caller owns the directory's
//! lifecycle: the check and comparison tools fetch into a temporary directory
//! and delete it afterward; the benchmark tool fetches into a persistent cache
//! with `reuse = true`, keeping files whose hash already matches.
//!
//! The audio is never committed or redistributed; it is downloaded, verified,
//! used and (for the temporary callers) deleted. Licence is not a selection
//! criterion. See `tools/corpora/PROVENANCE.md`.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::sha256;

/// One pinned corpus file: its source URL, expected SHA-256 and local name.
pub struct Entry {
    pub url: String,
    pub sha256: String,
    pub filename: String,
}

/// Parses `URL SHA-256` lines, skipping blanks and `#` comments. Every digest
/// must be 64 lowercase hex digits; every URL must end in a usable file name
/// (no path separators or control characters); duplicate file names are
/// rejected. An empty list is an error.
pub fn parse(text: &str) -> Result<Vec<Entry>, String> {
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [url, digest] = fields[..] else {
            return Err(format!("line {}: expected `URL SHA-256`", number + 1));
        };
        let hex = digest.len() == 64
            && digest
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if !hex {
            return Err(format!(
                "line {}: the SHA-256 is not 64 lowercase hex digits",
                number + 1
            ));
        }
        let filename = url
            .rsplit('/')
            .next()
            .filter(|name| {
                !name.is_empty()
                    && !name.contains('/')
                    && !name.contains('\\')
                    && !name.chars().any(char::is_control)
            })
            .ok_or_else(|| format!("line {}: {url}: no usable file name", number + 1))?;
        if !seen.insert(filename.to_string()) {
            return Err(format!(
                "line {}: duplicate file name `{filename}`",
                number + 1
            ));
        }
        entries.push(Entry {
            url: url.to_string(),
            sha256: digest.to_string(),
            filename: filename.to_string(),
        });
    }
    if entries.is_empty() {
        return Err("the corpus list is empty".into());
    }
    Ok(entries)
}

#[cfg(windows)]
const CURL: &str = "curl.exe";
#[cfg(not(windows))]
const CURL: &str = "curl";

/// Downloads `url` with curl, verifies its SHA-256 against `expected` and saves
/// it to `path` atomically: a `.part` sibling is written first and renamed into
/// place only after the hash matches, so a failed or corrupt download never
/// leaves a half-written file at `path`.
pub fn download(url: &str, expected: &str, path: &Path) -> Result<(), String> {
    let filename = path
        .file_name()
        .ok_or_else(|| format!("{}: no file name", path.display()))?
        .to_string_lossy();
    let partial = path.with_file_name(format!("{filename}.part"));
    let _ = fs::remove_file(&partial);

    let status = Command::new(CURL)
        .args([
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--retry",
            "3",
            "--retry-delay",
            "1",
            "--output",
        ])
        .arg(&partial)
        .arg(url)
        .stdin(Stdio::null())
        .status()
        .map_err(|e| format!("cannot run {CURL}: {e}"))?;
    if !status.success() {
        let _ = fs::remove_file(&partial);
        return Err(format!("{url}: curl failed ({status})"));
    }

    let bytes = match fs::read(&partial) {
        Ok(bytes) => bytes,
        Err(e) => {
            let _ = fs::remove_file(&partial);
            return Err(format!("cannot read downloaded {}: {e}", partial.display()));
        }
    };
    let actual = sha256::hex(&bytes);
    if actual != expected {
        let _ = fs::remove_file(&partial);
        return Err(format!("{url}: SHA-256 {actual}, expected {expected}"));
    }

    if path.exists() {
        fs::remove_file(path).map_err(|e| format!("cannot replace {}: {e}", path.display()))?;
    }
    fs::rename(&partial, path).map_err(|e| format!("cannot save verified {}: {e}", path.display()))
}

/// Fetches every entry into `dir`, returning the paths in manifest order. With
/// `reuse = true` a file already present whose SHA-256 matches is kept without
/// re-downloading (the persistent benchmark cache); otherwise every file is
/// downloaded fresh. `dir` is created if missing.
pub fn fetch(entries: &[Entry], dir: &Path, reuse: bool) -> Result<Vec<PathBuf>, String> {
    fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let mut files = Vec::with_capacity(entries.len());
    for entry in entries {
        let path = dir.join(&entry.filename);
        if reuse && path.is_file() {
            let bytes =
                fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            if sha256::hex(&bytes) == entry.sha256 {
                files.push(path);
                continue;
            }
        }
        download(&entry.url, &entry.sha256, &path)?;
        files.push(path);
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST: &str = "3bbb7f3578d61f2df514b40667a930d00efd1ab9ec11eaef608d0ab0dd586a17";

    #[test]
    fn parses_pins_and_skips_comments_and_blanks() {
        let list = format!("# comment\n\nhttps://example.org/a.wav  {DIGEST}\n");
        let entries = parse(&list).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].url, "https://example.org/a.wav");
        assert_eq!(entries[0].sha256, DIGEST);
        assert_eq!(entries[0].filename, "a.wav");
    }

    #[test]
    fn rejects_bad_digests_missing_fields_and_empty_lists() {
        let upper = format!("https://example.org/a.wav {}", DIGEST.to_uppercase());
        assert!(parse(&upper).is_err());
        assert!(parse("https://example.org/a.wav").is_err());
        assert!(parse("https://example.org/a.wav short\n").is_err());
        assert!(parse("# nothing\n\n").is_err());
    }

    #[test]
    fn rejects_duplicate_and_unusable_file_names() {
        let two =
            format!("https://example.org/a.wav {DIGEST}\nhttps://example.org/a.wav {DIGEST}\n");
        assert!(parse(&two).is_err());
        assert!(parse(&format!("https://example.org/ {DIGEST}\n")).is_err());
    }
}
