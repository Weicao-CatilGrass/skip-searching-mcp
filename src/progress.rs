use std::io::IsTerminal;
use std::time::Duration;

use indicatif::{ProgressBar, ProgressDrawTarget, ProgressStyle};

/// The characters a bar is drawn with: filled, at the edge, and empty.
const CHARS: &str = "━╸─";

/// The spinner frames, matching rola's progress rows.
const TICKS: &str = "◜◝◞◟";

/// The label column width, enough for `INDEXING` and no more.
const LABEL: usize = 12;

/// How much of the current path is shown.
const MESSAGE: usize = 56;

/// Progress for the initial index, drawn on stderr.
///
/// A `None` bar means the output is not a terminal, so nothing is drawn and every
/// method is a no-op. The final summary line is still printed, which keeps a
/// non-interactive run informative.
#[derive(Clone)]
pub(crate) struct IndexProgress {
    bar: Option<ProgressBar>,
}

impl IndexProgress {
    #[must_use]
    pub(crate) fn new() -> Self {
        if !std::io::stderr().is_terminal() {
            return Self::silent();
        }
        let bar = ProgressBar::with_draw_target(None, ProgressDrawTarget::stderr());
        bar.set_style(wait_style());
        bar.set_prefix(label("SCANNING"));
        bar.set_message("walking the tree");
        bar.enable_steady_tick(Duration::from_millis(120));
        Self { bar: Some(bar) }
    }

    #[must_use]
    pub(crate) const fn silent() -> Self {
        Self { bar: None }
    }

    /// Reports how many files the walk found.
    pub(crate) fn scanned(&self, files: usize) {
        if let Some(bar) = &self.bar {
            bar.set_message(format!("{files} files found"));
        }
    }

    /// Switches to a bar of known length for the content pass.
    pub(crate) fn indexing(&self, total: u64) {
        if let Some(bar) = &self.bar {
            bar.set_style(work_style());
            bar.set_prefix(label("INDEXING"));
            bar.set_length(total);
            bar.set_position(0);
        }
    }

    /// Advances the bar and names the file being indexed.
    pub(crate) fn at(&self, done: u64, rel: &str) {
        if let Some(bar) = &self.bar {
            bar.set_position(done);
            bar.set_message(brief(rel));
        }
    }

    /// Clears the bar and leaves one summary line behind.
    pub(crate) fn ready(&self, files: usize, elapsed: Duration) {
        if let Some(bar) = &self.bar {
            bar.finish_and_clear();
        }
        eprintln!(
            "skip-mcp: indexed {files} files in {:.1}s",
            elapsed.as_secs_f64()
        );
    }
}

/// Pads a label to the fixed column width.
fn label(text: &str) -> String {
    let width = LABEL;
    format!("{text:<width$}")
}

/// Keeps the tail of a path, which is the part that tells two files apart.
fn brief(rel: &str) -> String {
    let count = rel.chars().count();
    if count <= MESSAGE {
        return rel.to_string();
    }
    let tail: String = rel.chars().skip(count - MESSAGE + 3).collect();
    format!("...{tail}")
}

/// A row for work whose length is not known yet: a spinner and a count.
fn wait_style() -> ProgressStyle {
    // UNWRAP: this template is the program's own, so one that will not parse is a mistake in
    // the program rather than anything a run can bring about.
    ProgressStyle::with_template("{spinner:.bright.yellow} {prefix:.bold} {msg:.dim}")
        .unwrap()
        .tick_chars(TICKS)
}

/// A row for work of known length: the filled share and a percentage.
fn work_style() -> ProgressStyle {
    ProgressStyle::with_template(
        "{spinner:.bright.cyan} {prefix:.bold} [{wide_bar:.bright.cyan/dim}] {percent:>3}% {msg:.dim}",
    )
    // UNWRAP: this template is the program's own, so one that will not parse is a mistake in
    // the program rather than anything a run can bring about.
    .unwrap()
    .progress_chars(CHARS)
    .tick_chars(TICKS)
}

#[cfg(test)]
#[allow(clippy::wildcard_imports)]
mod tests {
    use super::*;

    #[test]
    fn templates_parse() {
        let _ = wait_style();
        let _ = work_style();
    }

    #[test]
    fn label_fills_the_column() {
        assert_eq!(label("INDEXING").chars().count(), LABEL);
        assert_eq!(label("SCANNING").chars().count(), LABEL);
    }

    #[test]
    fn brief_keeps_the_tail() {
        let long = "a".repeat(MESSAGE + 20);
        let shown = brief(&long);
        assert_eq!(shown.chars().count(), MESSAGE);
        assert!(shown.starts_with("..."));
        assert_eq!(brief("short.rs"), "short.rs");
    }
}
