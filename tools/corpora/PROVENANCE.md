# Test corpora

The corpora are pinned by URL and SHA-256 in the manifests beside this file:
`wav.txt`, `flac.txt` and `flac-music.txt`. Each file is downloaded for a run,
verified against its SHA-256, used, and deleted afterward. Nothing is committed
or redistributed by this project.

**Licence is not a selection criterion.** The audio is downloaded, verified and
deleted for each run — never stored or redistributed — so any licence is
acceptable, including GPL and proprietary. The licence labels below are
informational only. Corpus membership is chosen by format-feature coverage
(one file per feature or robustness edge), not by licence.

## Manifests

| Manifest | Purpose | Contents |
|---|---|---|
| `wav.txt` | WAVE comparison + correctness check | 38 files: one per codec / container / chunk feature or robustness edge |
| `flac.txt` | FLAC comparison | 19 files: one per format feature (subset testbench) |
| `flac-music.txt` | FLAC performance benchmark | 2 full music tracks, representative real-world input |

Run the WAVE comparison (uses the pinned `wav.txt` corpus and overwrites
`docs/comparison/wav.md` by default):

```sh
cargo run --release --manifest-path tools/comparison/Cargo.toml -- --format wav
```

Run the FLAC comparison (akousma, symphonia, claxon; hound reads WAVE only).
Uses the pinned `flac.txt` corpus and overwrites `docs/comparison/flac.md`:

```sh
cargo run --release --manifest-path tools/comparison/Cargo.toml -- --format flac
```

`--dir PATH` / `--corpus FILE` override the input and `--out PATH` overrides the
report path. The runner deduplicates inputs by basename; avoid basename collisions across
directories and manifests. Per-file URLs and SHA-256 hashes live in the
manifests themselves; this file records only sources, licences and verification
dates, so the hashes are not duplicated here.

## WAVE sources (`wav.txt`)

The corpus is one file per format feature or robustness edge. On 2026-11-28 four
redundant files were removed (42 → 38), keeping the more representative of each
pair: `64bit-48kHz-noBext-mono` (f64 plain, kept `M1F1-float64-AFsp`), `ima22m`
(IMA ADPCM plain, kept `4bit-imaadpcm-8kHz-noBext-mono`), and the Goldwave
`addf8-Alaw-GW` / `addf8-mulaw-GW` (A-law / mu-law plain, kept the AFsp pair).
The plain/WE variants and every robustness case (Pmiscck, Ptjunk, FLCL, GSM,
infloop, w64, RIFX, the IMA REAPER/encoded edges) are all retained.

### wavefile — rochars/wavefile (MIT)

From the `wavefile` project by Rafael da Silva Rocha
(<https://github.com/rochars/wavefile>), `test/files/` of the master branch.
These files exercise PCM up to 64-bit float, RIFX (big-endian), RF64, and IMA
ADPCM, including one file whose root size field understates the file. Hashes
checked against upstream on 2026-11-19.

### SDL test suite (zlib licence)

`test/sample.wav` from `libsdl-org/SDL@main` — Microsoft ADPCM, mono, 8 kHz.
Fetched from the GitHub mirror because the `hg.libsdl.org` raw-file URL returned
HTTP 400 on 2026-11-20. Bytes verified identical to the upstream git blob
(`002f8158151d600e52930f63b0e832508b6e2c90`) via the GitHub API on 2026-11-20.

### Microsoft Multimedia samples — mmsp.ece.mcgill.ca (no licence grant known)

Source: <https://www.mmsp.ece.mcgill.ca/Documents/AudioFormats/WAVE/>. Used for
interoperability testing only. URLs contain `%20` (escaped spaces) and are used
as-is. "WE" denotes WAVE_FORMAT_EXTENSIBLE. Hashes verified 2026-11-20
(download + Get-FileHash, then deleted).

### FFmpeg FATE suite — fate-suite.ffmpeg.org

`wrong-avg-byterate.wav`, `200828-005.wav` (broadcast WAVE with bext),
`FLCL_Ending_My-short.wav` (WMA in RIFF, truncated) and `w64-pcm16.w64`
(Sony Wave64). Used for interoperability testing only; no redistribution grant
is known.

### taglib test data

`infloop.wav` (trailing chunk declaring an oversized length) and
`mpeg-in-wave.wav` (MPEG audio carried inside WAVE), pinned to taglib commit
`7333be146c0a412d345f7e73554e383ebb8d6fc3`.

## FLAC sources

### Subset testbench — ietf-wg-cellar/flac-test-files (CC0-1.0)

`flac.txt` pins the `subset` group of the FLAC decoder testbench by Martijn van
Beurden (<https://github.com/ietf-wg-cellar/flac-test-files>) at commit
`aa7b0c6cf32994c106ae517a08134c28a96ff5b2`. One file per format feature: bit
depth, channel count, sample rate, blocksize, fixed / LPC predictors, Rice
escape codes, wasted bits, verbatim and variable-blocksize subframes, predictor
overflow, and metadata extremes (SEEKTABLE, VORBISCOMMENT, PICTURE, unknown
sample count). All files are valid FLAC. Hashes re-verified by cloning the repo
at the pinned commit on 2026-11-28.

### Music — SurendraS26/music (CC0-1.0)

`flac-music.txt` pins two full music tracks (`Amethyst.flac`, `Midnight.flac`)
from `SurendraS26/music` at commit
`25afd419fd16908eec942b7096697f2225b488c6`, used as representative real-world
input for the performance benchmark.
