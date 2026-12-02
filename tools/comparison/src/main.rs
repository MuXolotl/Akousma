#![forbid(unsafe_code)]

#[path = "../../common/corpus.rs"]
mod corpus;
mod formats;
#[allow(dead_code)] // `format_label` is used by the benchmark tool.
#[path = "../../common/markdown.rs"]
mod markdown;
#[path = "../../common/measure.rs"]
mod measure;
mod runner;
#[path = "../../common/samples.rs"]
mod samples;
#[path = "../../common/sha256.rs"]
mod sha256;

fn main() {
    runner::entrypoint();
}
