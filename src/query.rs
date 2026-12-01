use std::path::{Component, Path};

use globset::{Glob, GlobSet, GlobSetBuilder};
use regex::{Regex, RegexBuilder};

use crate::catalog::{FileMeta, Lang};

/// Free-function results carry a human-readable message. The tool wrappers turn
/// it into a tool-level error the agent can read.
pub(crate) type SkipResult<T> = std::result::Result<T, String>;

pub(crate) const DEFAULT_MAX_TOKENS: usize = 4000;

#[derive(Clone, Copy)]
pub(crate) enum Mode {
    Exact,
    Word,
    Regex,
}

impl Mode {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::Word => "word",
            Self::Regex => "regex",
        }
    }
}

pub(crate) enum Matcher {
    Substring { needle: String, ignore_case: bool },
    Regex(Regex),
}

impl Matcher {
    pub(crate) fn matches(&self, line: &str) -> bool {
        match self {
            Self::Substring {
                needle,
                ignore_case,
            } => {
                if *ignore_case {
                    line.to_lowercase().contains(needle)
                } else {
                    line.contains(needle.as_str())
                }
            }
            Self::Regex(regex) => regex.is_match(line),
        }
    }
}

pub(crate) struct FileHits {
    pub(crate) rel: String,
    pub(crate) lines: Vec<usize>,
}

pub(crate) fn push_hits(matcher: &Matcher, meta: &FileMeta, text: &str, hits: &mut Vec<FileHits>) {
    let mut lines = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if matcher.matches(line) {
            lines.push(index);
        }
    }
    if !lines.is_empty() {
        hits.push(FileHits {
            rel: meta.rel.clone(),
            lines,
        });
    }
}

pub(crate) fn invalid(message: impl Into<String>) -> String {
    message.into()
}

pub(crate) fn clamp_usize(value: Option<usize>, default: usize, min: usize, max: usize) -> usize {
    value.unwrap_or(default).clamp(min, max)
}

pub(crate) fn truncate_text(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let head_limit = max_bytes / 2;
    let tail_limit = max_bytes - head_limit;
    let head_end = floor_boundary(text, head_limit);
    let tail_start = ceil_boundary(text, text.len() - tail_limit);
    if tail_start <= head_end {
        return format!(
            "{}\n[... {} bytes omitted ...]",
            &text[..head_end],
            text.len() - head_end
        );
    }
    let omitted = tail_start - head_end;
    format!(
        "{}\n[... {omitted} bytes omitted ...]\n{}",
        &text[..head_end],
        &text[tail_start..]
    )
}

fn floor_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn ceil_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while index < text.len() && !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

fn add_glob(builder: &mut GlobSetBuilder, pattern: &str) -> SkipResult<()> {
    let glob = Glob::new(pattern).map_err(|error| format!("invalid glob '{pattern}': {error}"))?;
    builder.add(glob);
    Ok(())
}

pub(crate) fn parse_globs(patterns: Option<&Vec<String>>) -> SkipResult<Option<GlobSet>> {
    let Some(patterns) = patterns else {
        return Ok(None);
    };
    if patterns.is_empty() {
        return Ok(None);
    }
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        add_glob(&mut builder, pattern)?;
    }
    let set = builder
        .build()
        .map_err(|error| format!("invalid glob: {error}"))?;
    Ok(Some(set))
}

pub(crate) fn accept_path(rel: &str, include: Option<&GlobSet>, exclude: Option<&GlobSet>) -> bool {
    if exclude.is_some_and(|set| set.is_match(rel)) {
        return false;
    }
    if include.is_some_and(|set| !set.is_match(rel)) {
        return false;
    }
    true
}

pub(crate) fn parse_mode(mode: Option<&str>) -> SkipResult<Mode> {
    match mode.unwrap_or("word") {
        "exact" => Ok(Mode::Exact),
        "word" => Ok(Mode::Word),
        "regex" => Ok(Mode::Regex),
        other => Err(format!("mode must be exact, word, or regex, got: {other}")),
    }
}

pub(crate) fn build_matcher(query: &str, mode: Mode) -> SkipResult<Matcher> {
    match mode {
        Mode::Exact => {
            let ignore_case = !query.chars().any(char::is_uppercase);
            let needle = if ignore_case {
                query.to_lowercase()
            } else {
                query.to_string()
            };
            Ok(Matcher::Substring {
                needle,
                ignore_case,
            })
        }
        Mode::Word => {
            let escaped = regex::escape(query);
            let pattern = format!(r"\b{escaped}\b");
            let regex = RegexBuilder::new(&pattern)
                .case_insensitive(!query.chars().any(char::is_uppercase))
                .build()
                .map_err(|error| format!("cannot build word matcher: {error}"))?;
            Ok(Matcher::Regex(regex))
        }
        Mode::Regex => {
            let regex = Regex::new(query).map_err(|error| format!("invalid regex: {error}"))?;
            Ok(Matcher::Regex(regex))
        }
    }
}

pub(crate) fn subsequence_score(haystack: &str, needle: &str) -> Option<i32> {
    if needle.is_empty() {
        return Some(0);
    }
    let haystack: Vec<char> = haystack.chars().collect();
    let mut position = 0usize;
    let mut score = 0i32;
    let mut last: Option<usize> = None;
    for wanted in needle.chars() {
        let mut found = None;
        for (index, ch) in haystack.iter().enumerate().skip(position) {
            if *ch == wanted {
                found = Some(index);
                break;
            }
        }
        let index = found?;
        score += 10;
        if last.is_some_and(|previous| index == previous + 1) {
            score += 15;
        }
        if index == 0 || matches!(haystack[index - 1], '/' | '_' | '-' | '.') {
            score += 20;
        }
        last = Some(index);
        position = index + 1;
    }
    Some(score)
}

pub(crate) fn score_path(rel: &str, query: &str, fuzzy: bool) -> Option<i32> {
    let rel_lower = rel.to_lowercase();
    let query_lower = query.to_lowercase();
    let base = rel_lower.rsplit('/').next().unwrap_or(&rel_lower);

    if base == query_lower {
        return Some(900);
    }
    if let Some(position) = base.find(&query_lower) {
        return if position == 0 {
            Some(700 - i32::try_from(base.len() - query_lower.len()).unwrap_or(0))
        } else {
            Some(500)
        };
    }
    if rel_lower.contains(&query_lower) {
        return Some(350);
    }
    if !fuzzy {
        return None;
    }
    if let Some(score) = subsequence_score(base, &query_lower) {
        return Some(score);
    }
    subsequence_score(&rel_lower, &query_lower).map(|score| score - 20)
}

fn levenshtein(left: &str, right: &str) -> usize {
    let left: Vec<char> = left.chars().collect();
    let right: Vec<char> = right.chars().collect();
    let mut previous: Vec<usize> = (0..=right.len()).collect();
    let mut current = vec![0; right.len() + 1];
    for (i, left_char) in left.iter().enumerate() {
        current[0] = i + 1;
        for (j, right_char) in right.iter().enumerate() {
            let cost = usize::from(left_char != right_char);
            current[j + 1] = (previous[j + 1] + 1)
                .min(current[j] + 1)
                .min(previous[j] + cost);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[right.len()]
}

pub(crate) fn suggest_paths(files: &[FileMeta], query: &str) -> Vec<String> {
    let query_lower = query.to_lowercase();
    let mut scored: Vec<(usize, &str)> = files
        .iter()
        .map(|meta| {
            let base = meta
                .rel
                .rsplit('/')
                .next()
                .unwrap_or(&meta.rel)
                .to_lowercase();
            (levenshtein(&base, &query_lower), meta.rel.as_str())
        })
        .collect();
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    scored
        .into_iter()
        .take(3)
        .map(|(distance, rel)| format!("{rel} (distance {distance})"))
        .collect()
}

pub(crate) const fn symbol_patterns(lang: Lang) -> &'static [&'static str] {
    match lang {
        Lang::Rust => &[
            r#"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?(?:unsafe\s+)?(?:extern\s+"[^"]*"\s+)?(?:fn\s+\w+|struct\s+\w+|enum\s+\w+|trait\s+\w+|union\s+\w+|mod\s+\w+|type\s+\w+|const\s+\w+|static\s+\w+|macro_rules!|impl\b)"#,
        ],
        Lang::Python => &[r"^\s*(?:async\s+)?def\s+\w+", r"^\s*class\s+\w+"],
        Lang::Ts | Lang::Js => &[
            r"^\s*(?:export\s+)?(?:default\s+)?(?:async\s+)?function\s*\w*",
            r"^\s*(?:export\s+)?(?:default\s+)?(?:abstract\s+)?class\s+\w+",
            r"^\s*(?:export\s+)?(?:const|let|var)\s+\w+\s*=\s*(?:async\s*)?(?:function|\()",
            r"^\s*(?:export\s+)?(?:interface|type|enum)\s+\w+",
        ],
        Lang::Go => &[
            r"^\s*func\s+(?:\([^)]*\)\s*)?\w+",
            r"^\s*type\s+\w+",
            r"^\s*(?:const|var)\s+\w+",
            r"^\s*package\s+\w+",
        ],
        Lang::C | Lang::Cpp => &[
            r"^\s*(?:template\s*<[^>]*>\s*)?(?:class|struct|enum|union|namespace|typedef|using)\b",
            r"^\s*[\w:<>,\*&]+[\s\*&]+\w+\s*\([^;]*\)\s*(?:const\s*)?\{?\s*$",
        ],
        Lang::Java => &[
            r"^\s*(?:(?:public|private|protected|static|final|abstract|synchronized|sealed|non-sealed)\s+)*(?:class|interface|enum|record)\s+\w+",
            r"^\s*(?:(?:public|private|protected|static|final|abstract|synchronized|native|default)\s+)+[\w<>\[\],.?\s]+\s+\w+\s*\([^)]*\)",
        ],
        Lang::Csharp => &[
            r"^\s*(?:(?:public|private|protected|internal|static|sealed|abstract|partial|readonly|async|virtual|override)\s+)*(?:class|interface|struct|enum|record)\s+\w+",
            r"^\s*(?:(?:public|private|protected|internal|static|async|virtual|override|abstract)\s+)+[\w<>\[\],.?\s]+\s+\w+\s*\([^)]*\)",
        ],
        Lang::Ruby => &[r"^\s*(?:def|class|module)\s+\w+"],
        Lang::Php => &[
            r"^\s*(?:(?:public|private|protected|static|final|abstract)\s+)*(?:function|class|interface|trait)\s+\w+",
        ],
        Lang::Shell => &[r"^\s*function\s+\w+", r"^\s*\w+\s*\(\)\s*\{"],
        Lang::Markdown => &[r"^#{1,6}\s+"],
        Lang::Sql => &[r"^\s*(?i:create|alter|drop|insert|update|delete|select)\b"],
        Lang::Json | Lang::Toml | Lang::Yaml | Lang::Html | Lang::Css | Lang::Other => &[],
    }
}

pub(crate) fn count_symbols(text: &str, lang: Lang) -> usize {
    let patterns = symbol_patterns(lang);
    if patterns.is_empty() {
        return 0;
    }
    let regexes: Vec<Regex> = patterns
        .iter()
        .filter_map(|pattern| Regex::new(pattern).ok())
        .collect();
    text.lines()
        .filter(|line| regexes.iter().any(|regex| regex.is_match(line)))
        .count()
}

pub(crate) fn normalize_rel(input: &str) -> SkipResult<String> {
    let path = Path::new(input);
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            Component::CurDir => {}
            _ => {
                return Err(format!("path must stay inside the root: {input}"));
            }
        }
    }
    Ok(parts.join("/"))
}

pub(crate) fn under_prefix(rel: &str, prefix: &str) -> bool {
    prefix.is_empty()
        || rel == prefix
        || (rel.starts_with(prefix) && rel.as_bytes().get(prefix.len()) == Some(&b'/'))
}

pub(crate) fn rel_under<'a>(rel: &'a str, prefix: &str) -> &'a str {
    if prefix.is_empty() {
        rel
    } else if rel == prefix {
        ""
    } else {
        &rel[prefix.len() + 1..]
    }
}

#[cfg(test)]
#[allow(clippy::wildcard_imports)]
mod tests {
    use super::*;

    #[test]
    fn rejects_parent_traversal() {
        assert_eq!(normalize_rel("a/b").unwrap(), "a/b");
        assert_eq!(normalize_rel("./a/./b").unwrap(), "a/b");
        assert!(normalize_rel("../etc/passwd").is_err());
        assert!(normalize_rel("/abs").is_err());
    }

    #[test]
    fn matches_prefix_on_boundaries() {
        assert!(under_prefix("src/main.rs", "src"));
        assert!(under_prefix("src", "src"));
        assert!(!under_prefix("source/main.rs", "src"));
        assert_eq!(rel_under("src/a/b.rs", "src"), "a/b.rs");
        assert_eq!(rel_under("src", "src"), "");
    }

    #[test]
    fn fuzzy_subsequence_scores() {
        assert!(subsequence_score("auth-service.ts", "auth").is_some());
        assert!(subsequence_score("auth-service.ts", "asc").is_some());
        assert!(subsequence_score("auth-service.ts", "xyz").is_none());
    }

    #[test]
    fn word_matcher_respects_boundaries() {
        let matcher = build_matcher("Auth", Mode::Word).unwrap();
        assert!(matcher.matches("fn Auth() {}"));
        assert!(!matcher.matches("fn authorize() {}"));
    }

    #[test]
    fn truncates_long_text() {
        let text = "a".repeat(1000);
        let truncated = truncate_text(&text, 100);
        assert!(truncated.contains("bytes omitted"));
        let multibyte = "\u{e9}".repeat(1000);
        let truncated = truncate_text(&multibyte, 101);
        assert!(truncated.contains("bytes omitted"));
    }

    #[test]
    fn computes_levenshtein_distance() {
        assert_eq!(levenshtein("kitten", "sitting"), 3);
        assert_eq!(levenshtein("config", "config"), 0);
    }
}
