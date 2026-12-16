//! The getting-started guide quotes the example: each code sample of
//! `docs/getting-started.md` is the text of the file it names, and the
//! refusal the guide and the README quote is the one the walk-through prints.

use std::path::{Path, PathBuf};

use clerkenwell_example_notes::{conflict_on_status, create_note};
use clerkenwell_store::WallClock;

/// The languages whose samples name the file they quote.
const QUOTED: &[&str] = &["rust", "ts", "json"];

/// The comment that names the file the sample after it quotes.
const SOURCE: (&str, &str) = ("<!-- source: ", " -->");

/// A fenced code sample of a Markdown document.
struct Sample {
    language: String,
    /// The file the comment before the sample names, relative to the repository.
    source: Option<String>,
    lines: Vec<String>,
    /// The line of the document the sample opens on.
    line: usize,
}

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(path: &str) -> String {
    std::fs::read_to_string(repository().join(path))
        .unwrap_or_else(|error| panic!("{path} is readable: {error}"))
}

/// Each fenced sample of `markdown`, in order.
fn samples(markdown: &str) -> Vec<Sample> {
    let mut samples = Vec::new();
    let mut open: Option<Sample> = None;
    let mut before = "";
    for (index, line) in markdown.lines().enumerate() {
        match (&mut open, line.strip_prefix("```")) {
            (None, Some(language)) => {
                open = Some(Sample {
                    language: language.to_owned(),
                    source: before
                        .strip_prefix(SOURCE.0)
                        .and_then(|rest| rest.strip_suffix(SOURCE.1))
                        .map(str::to_owned),
                    lines: Vec::new(),
                    line: index + 1,
                });
            }
            (Some(_), Some(_)) => samples.extend(open.take()),
            (Some(sample), None) => sample.lines.push(line.trim().to_owned()),
            (None, None) => before = line,
        }
    }
    // The end of a document closes a sample it leaves open.
    samples.extend(open);
    samples
}

fn guide() -> Vec<Sample> {
    samples(&read("docs/getting-started.md"))
}

#[test]
fn a_sample_the_end_of_a_document_closes_is_a_sample() {
    let read = samples("<!-- source: a/file.rs -->\n```rust\nlet kept = 1;");
    assert_eq!(read.len(), 1);
    assert_eq!(read[0].source.as_deref(), Some("a/file.rs"));
    assert_eq!(read[0].lines, ["let kept = 1;"]);
}

#[test]
fn every_rust_typescript_and_json_sample_of_the_guide_names_the_file_it_quotes() {
    let unnamed: Vec<usize> = guide()
        .iter()
        .filter(|sample| QUOTED.contains(&sample.language.as_str()) && sample.source.is_none())
        .map(|sample| sample.line)
        .collect();
    assert!(
        unnamed.is_empty(),
        "samples on lines {unnamed:?} name no file"
    );
}

#[test]
fn every_sample_of_the_guide_that_names_a_file_is_a_passage_of_that_file() {
    let quoting: Vec<Sample> = guide()
        .into_iter()
        .filter(|sample| sample.source.is_some())
        .collect();
    assert!(!quoting.is_empty(), "the guide quotes the example");
    for sample in quoting {
        let source = sample.source.as_deref().expect("a named file");
        let text = read(source);
        let file: Vec<&str> = text.lines().map(str::trim).collect();
        assert!(
            file.windows(sample.lines.len())
                .any(|passage| passage == sample.lines),
            "the sample on line {} is not a passage of {source}",
            sample.line
        );
    }
}

#[test]
fn the_guide_and_the_readme_quote_the_refusal_of_a_concurrent_status() {
    let notes = create_note(WallClock::new(|| std::time::UNIX_EPOCH)).expect("a store of the note");
    let (_, refusal) = conflict_on_status(&notes).expect("a refused status");
    let refusal = refusal.to_string();
    for document in ["docs/getting-started.md", "README.md"] {
        assert!(
            samples(&read(document))
                .iter()
                .any(|sample| sample.lines.contains(&refusal)),
            "{document} quotes \"{refusal}\""
        );
    }
}
