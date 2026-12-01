#![allow(clippy::unused_async)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use rmcp::ErrorData as McpError;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock};
use rmcp::schemars::{self, JsonSchema};
use rmcp::{ServerHandler, tool, tool_handler, tool_router};
use serde::Deserialize;

use crate::catalog::{
    Catalog, FileMeta, MAX_INDEX_BYTES, catalog_state_label, display_size, format_age,
    is_binary_ext, read_text,
};
use crate::query::{
    DEFAULT_MAX_TOKENS, Mode, SkipResult, accept_path, build_matcher, clamp_usize, count_symbols,
    invalid, normalize_rel, parse_globs, parse_mode, push_hits, rel_under, score_path,
    suggest_paths, symbol_patterns, truncate_text, under_prefix,
};

const MAX_RESULTS_CAP: usize = 2000;
const MAX_RESULT_BYTES: usize = 256 * 1024;

#[derive(Debug, Deserialize, JsonSchema)]
struct TreeParams {
    /// Relative directory prefix. Defaults to the workspace root.
    #[serde(default)]
    path: Option<String>,
    /// Maximum directory depth below the prefix (default 2).
    #[serde(default)]
    depth: Option<usize>,
    /// Maximum entries to return (default 300).
    #[serde(default)]
    max_entries: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct OutlineParams {
    /// Relative file or directory path. Defaults to the workspace root.
    #[serde(default)]
    path: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SearchCodeParams {
    /// Text or pattern to find.
    query: String,
    /// exact substring, whole word (default), or regular expression.
    #[serde(default)]
    mode: Option<String>,
    /// Only search paths matching these globs.
    #[serde(default)]
    include: Option<Vec<String>>,
    /// Skip paths matching these globs.
    #[serde(default)]
    exclude: Option<Vec<String>>,
    /// Lines of context around each match (default 2).
    #[serde(default)]
    context: Option<usize>,
    /// Maximum match lines to show (default 50).
    #[serde(default)]
    max_results: Option<usize>,
    /// Also scan files that are not content-indexed yet (default false).
    #[serde(default)]
    fresh: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SearchFilesParams {
    /// Full or partial file name.
    name: String,
    /// Allow subsequence fuzzy matching (default true).
    #[serde(default)]
    fuzzy: Option<bool>,
    /// Only consider paths matching these globs.
    #[serde(default)]
    include: Option<Vec<String>>,
    /// Skip paths matching these globs.
    #[serde(default)]
    exclude: Option<Vec<String>>,
    /// Maximum files to return (default 30).
    #[serde(default)]
    max_results: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ReadParams {
    /// Relative file path.
    path: String,
    /// First line to read (1-based).
    #[serde(default)]
    start: Option<usize>,
    /// Last line to read (1-based, inclusive).
    #[serde(default)]
    end: Option<usize>,
    /// Center line; reads context lines on each side.
    #[serde(default)]
    around_line: Option<usize>,
    /// Radius used with `around_line` (default 30).
    #[serde(default)]
    context: Option<usize>,
    /// Approximate output budget in tokens (default 4000).
    #[serde(default)]
    max_tokens: Option<usize>,
}

/// The rmcp service handler. A fresh instance is cheap: it clones the shared
/// index handle, so every request sees the same live catalog.
#[derive(Clone)]
pub(crate) struct SkipServer {
    pub(crate) store: Arc<RwLock<Catalog>>,
    pub(crate) root: Arc<PathBuf>,
}

#[allow(clippy::unused_async)]
#[tool_router]
impl SkipServer {
    #[tool(
        description = "List files under a relative path, up to a directory depth, with sizes. Start here to understand the layout before searching."
    )]
    async fn tree(
        &self,
        Parameters(params): Parameters<TreeParams>,
    ) -> Result<CallToolResult, McpError> {
        Ok(render(tree_text(self, &params)))
    }

    #[tool(
        description = "For a file, list its symbols (functions, classes, headings) with line numbers. For a directory, show a skeleton of files with line and symbol counts. Use this before reading whole files."
    )]
    async fn outline(
        &self,
        Parameters(params): Parameters<OutlineParams>,
    ) -> Result<CallToolResult, McpError> {
        Ok(render(outline_text(self, &params).await))
    }

    #[tool(
        description = "Search indexed file contents. Default mode is word (safe for agents). Results are grouped by file and truncated explicitly. Pass fresh=true to also scan files not yet content-indexed."
    )]
    async fn search_code(
        &self,
        Parameters(params): Parameters<SearchCodeParams>,
    ) -> Result<CallToolResult, McpError> {
        Ok(render(search_code_text(self, &params).await))
    }

    #[tool(
        description = "Find files by name with fuzzy matching, ranked by match quality and recency. Use when you only remember part of a name."
    )]
    async fn search_files(
        &self,
        Parameters(params): Parameters<SearchFilesParams>,
    ) -> Result<CallToolResult, McpError> {
        Ok(render(search_files_text(self, &params)))
    }

    #[tool(
        description = "Read a line range of a file. Use start/end, or around_line to read a window around a specific line. Output is truncated to a byte budget."
    )]
    async fn read(
        &self,
        Parameters(params): Parameters<ReadParams>,
    ) -> Result<CallToolResult, McpError> {
        Ok(render(read_text_tool(self, &params).await))
    }

    #[tool(
        description = "Report index state, file counts, and indexing progress. Use it to decide whether results are complete."
    )]
    async fn index_status(&self) -> Result<CallToolResult, McpError> {
        Ok(render(Ok(index_status_text(self))))
    }
}

#[allow(clippy::unused_async)]
#[tool_handler(
    name = "skip-mcp",
    version = "0.1.0",
    instructions = "Search the indexed workspace. Workflow: tree to see the layout, outline to list symbols, search_files/search_code to locate, then read a line range. index_status shows indexing progress."
)]
impl ServerHandler for SkipServer {}

fn render(result: SkipResult<String>) -> CallToolResult {
    match result {
        Ok(text) => CallToolResult::success(vec![ContentBlock::text(truncate_text(
            &text,
            MAX_RESULT_BYTES,
        ))]),
        Err(message) => CallToolResult::error(vec![ContentBlock::text(message)]),
    }
}

fn tree_text(server: &SkipServer, params: &TreeParams) -> SkipResult<String> {
    let prefix = normalize_rel(params.path.as_deref().unwrap_or_default())?;
    let depth = clamp_usize(params.depth, 2, 1, 10);
    let max_entries = clamp_usize(params.max_entries, 300, 1, MAX_RESULTS_CAP);

    let catalog = server
        .store
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let mut rows: Vec<(&str, u64)> = Vec::new();
    for meta in &catalog.files {
        if !under_prefix(&meta.rel, &prefix) {
            continue;
        }
        let directory_depth = rel_under(&meta.rel, &prefix).matches('/').count();
        if directory_depth > depth {
            continue;
        }
        rows.push((meta.rel.as_str(), meta.size));
    }
    let total = rows.len();
    rows.sort_by(|a, b| a.0.cmp(b.0));

    let mut out = format!(
        "root={}  files={}  index={}  depth<={depth}\n",
        server.root.display(),
        catalog.files.len(),
        catalog_state_label(&catalog)
    );
    for (rel, size) in rows.iter().take(max_entries) {
        out.push_str(&format!("{rel}  {}\n", display_size(*size)));
    }
    if total > max_entries {
        out.push_str(&format!(
            "[truncated: showing {max_entries} of {total} entries]\n"
        ));
    }
    if total == 0 {
        out.push_str("(no files)\n");
    }
    Ok(out)
}

async fn outline_text(server: &SkipServer, params: &OutlineParams) -> SkipResult<String> {
    let path = params.path.as_deref().unwrap_or_default();
    let rel = if path.trim().is_empty() {
        String::new()
    } else {
        normalize_rel(path)?
    };

    let file_meta = {
        let catalog = server
            .store
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        catalog
            .by_rel
            .get(&rel)
            .map(|&index| catalog.files[index].clone())
    };

    if let Some(meta) = file_meta {
        return outline_file(&server.store, &meta).await;
    }
    Ok(outline_dir(server, &rel))
}

async fn outline_file(store: &Arc<RwLock<Catalog>>, meta: &FileMeta) -> SkipResult<String> {
    let cached = {
        let catalog = store
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        catalog.content.get(&meta.rel).cloned()
    };
    let text = if let Some(text) = cached {
        text
    } else {
        if meta.size > MAX_INDEX_BYTES * 4 {
            return Err(format!(
                "file too large to outline: {} ({})",
                meta.rel,
                display_size(meta.size)
            ));
        }
        tokio::fs::read_to_string(&meta.abs)
            .await
            .map_err(|error| format!("cannot read {}: {error}", meta.rel))?
    };

    let patterns = symbol_patterns(meta.lang);
    let mut out = format!(
        "{}  {}L  {}\n",
        meta.rel,
        text.lines().count(),
        meta.lang.label()
    );
    if patterns.is_empty() {
        out.push_str("(no outline support for this file type)\n");
        return Ok(out);
    }
    let regexes: Vec<regex::Regex> = patterns
        .iter()
        .filter_map(|pattern| regex::Regex::new(pattern).ok())
        .collect();
    let mut count = 0usize;
    for (index, line) in text.lines().enumerate() {
        if regexes.iter().any(|regex| regex.is_match(line)) {
            let trimmed = line.trim_end();
            let signature = if trimmed.chars().count() > 160 {
                format!("{}...", trimmed.chars().take(160).collect::<String>())
            } else {
                trimmed.to_string()
            };
            out.push_str(&format!("{:>5}  {signature}\n", index + 1));
            count += 1;
            if count >= 2000 {
                out.push_str("[truncated: 2000 symbols]\n");
                break;
            }
        }
    }
    if count == 0 {
        out.push_str("(no symbols detected)\n");
    }
    Ok(out)
}

fn outline_dir(server: &SkipServer, prefix: &str) -> String {
    let catalog = server
        .store
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let mut files: Vec<&FileMeta> = catalog
        .files
        .iter()
        .filter(|meta| under_prefix(&meta.rel, prefix))
        .collect();
    files.sort_by(|a, b| a.rel.cmp(&b.rel));

    let total = files.len();
    let limit = 300usize;
    let mut out = format!(
        "root={}  index={}  skeleton under /{prefix}\n",
        server.root.display(),
        catalog_state_label(&catalog)
    );
    for meta in files.iter().take(limit) {
        if let Some(text) = catalog.content.get(&meta.rel) {
            out.push_str(&format!(
                "{}  {}L  {} symbols\n",
                meta.rel,
                text.lines().count(),
                count_symbols(text, meta.lang)
            ));
        } else {
            out.push_str(&format!(
                "{}  {}  (not indexed)\n",
                meta.rel,
                display_size(meta.size)
            ));
        }
    }
    if total > limit {
        out.push_str(&format!("[truncated: showing {limit} of {total} files]\n"));
    }
    if total == 0 {
        out.push_str("(no files)\n");
    }
    out
}

#[allow(clippy::too_many_lines)] // one linear pass over hits for a single response
async fn search_code_text(server: &SkipServer, params: &SearchCodeParams) -> SkipResult<String> {
    if params.query.is_empty() {
        return Err(invalid("query must not be empty"));
    }
    let mode: Mode = parse_mode(params.mode.as_deref())?;
    let include = parse_globs(params.include.as_ref())?;
    let exclude = parse_globs(params.exclude.as_ref())?;
    let context = clamp_usize(params.context, 2, 0, 10);
    let max_results = clamp_usize(params.max_results, 50, 1, MAX_RESULTS_CAP);
    let fresh = params.fresh.unwrap_or(false);
    let matcher = build_matcher(&params.query, mode)?;

    let mut hits = Vec::new();
    let mut missing: Vec<FileMeta> = Vec::new();
    let (state_text, indexed_files, total_files) = {
        let catalog = server
            .store
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for meta in &catalog.files {
            if !accept_path(&meta.rel, include.as_ref(), exclude.as_ref()) {
                continue;
            }
            if let Some(text) = catalog.content.get(&meta.rel) {
                push_hits(&matcher, meta, text, &mut hits);
            } else if fresh && !is_binary_ext(&meta.rel) && meta.size <= MAX_INDEX_BYTES {
                missing.push(meta.clone());
            }
        }
        (
            catalog_state_label(&catalog),
            catalog.content.len(),
            catalog.files.len(),
        )
    };

    let mut extra: HashMap<String, String> = HashMap::new();
    for meta in &missing {
        if let Some(text) = read_text(&meta.abs).await {
            push_hits(&matcher, meta, &text, &mut hits);
            extra.insert(meta.rel.clone(), text);
        }
    }

    let total_matches: usize = hits.iter().map(|hit| hit.lines.len()).sum();
    hits.sort_by(|a, b| {
        b.lines
            .len()
            .cmp(&a.lines.len())
            .then_with(|| a.rel.cmp(&b.rel))
    });

    let mut out = format!(
        "root={}  index={state_text}  mode={}  content_indexed={indexed_files}/{total_files}\n",
        server.root.display(),
        mode.label()
    );
    out.push_str(&format!(
        "{} files, {total_matches} matches  [showing up to {max_results}]\n",
        hits.len()
    ));

    let catalog = server
        .store
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut shown = 0usize;
    for hit in &hits {
        if shown >= max_results {
            break;
        }
        let Some(text) = catalog
            .content
            .get(&hit.rel)
            .or_else(|| extra.get(&hit.rel))
        else {
            continue;
        };
        let lines: Vec<&str> = text.lines().collect();
        out.push_str(&format!("{}  ({})\n", hit.rel, hit.lines.len()));
        let mut last_shown: Option<usize> = None;
        for &line_index in &hit.lines {
            if shown >= max_results {
                break;
            }
            let start = line_index.saturating_sub(context);
            let end = (line_index + context).min(lines.len().saturating_sub(1));
            for (index, line) in lines.iter().enumerate().take(end + 1).skip(start) {
                if last_shown.is_some_and(|previous| index <= previous) {
                    continue;
                }
                let marker = if index == line_index { '>' } else { ' ' };
                out.push_str(&format!("{marker}{:>5} | {line}\n", index + 1));
                last_shown = Some(index);
            }
            shown += 1;
        }
        out.push('\n');
    }
    drop(catalog);

    if total_matches > shown {
        out.push_str(&format!(
            "[truncated: showing {shown} of {total_matches} matches in {} files]\n",
            hits.len()
        ));
    }
    if hits.is_empty() {
        out.push_str("(no matches)\n");
        let unindexed = {
            let catalog = server
                .store
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            catalog
                .files
                .iter()
                .filter(|meta| {
                    !catalog.content.contains_key(&meta.rel) && !is_binary_ext(&meta.rel)
                })
                .count()
        };
        if !fresh && unindexed > 0 {
            out.push_str(&format!(
                "note: {unindexed} text files are not content-indexed; pass fresh=true to scan them live\n"
            ));
        }
    }
    Ok(out)
}

fn search_files_text(server: &SkipServer, params: &SearchFilesParams) -> SkipResult<String> {
    if params.name.trim().is_empty() {
        return Err(invalid("name must not be empty"));
    }
    let fuzzy = params.fuzzy.unwrap_or(true);
    let include = parse_globs(params.include.as_ref())?;
    let exclude = parse_globs(params.exclude.as_ref())?;
    let max_results = clamp_usize(params.max_results, 30, 1, MAX_RESULTS_CAP);

    let catalog = server
        .store
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let mut scored: Vec<(i32, &FileMeta)> = Vec::new();
    for meta in &catalog.files {
        if !accept_path(&meta.rel, include.as_ref(), exclude.as_ref()) {
            continue;
        }
        if let Some(score) = score_path(&meta.rel, &params.name, fuzzy) {
            scored.push((score, meta));
        }
    }
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.mtime.cmp(&a.1.mtime))
            .then_with(|| a.1.rel.len().cmp(&b.1.rel.len()))
            .then_with(|| a.1.rel.cmp(&b.1.rel))
    });

    let total = scored.len();
    let mut out = format!(
        "root={}  index={}  matched {total} files  [showing {}]\n",
        server.root.display(),
        catalog_state_label(&catalog),
        total.min(max_results)
    );
    for (score, meta) in scored.iter().take(max_results) {
        out.push_str(&format!(
            "{}  {}  {}  score={score}\n",
            meta.rel,
            display_size(meta.size),
            format_age(meta.mtime)
        ));
    }
    if total == 0 {
        out.push_str("(no files matched)\n");
        let suggestions = suggest_paths(&catalog.files, &params.name);
        if !suggestions.is_empty() {
            out.push_str("closest names:\n");
            for suggestion in suggestions {
                out.push_str(&format!("  {suggestion}\n"));
            }
        }
    }
    if total > max_results {
        out.push_str(&format!(
            "[truncated: showing {max_results} of {total} files]\n"
        ));
    }
    Ok(out)
}

async fn read_text_tool(server: &SkipServer, params: &ReadParams) -> SkipResult<String> {
    let rel = normalize_rel(&params.path)?;
    let abs = server.root.join(&rel);
    let text = tokio::fs::read_to_string(&abs)
        .await
        .map_err(|error| format!("cannot read {rel}: {error}"))?;
    let lines: Vec<&str> = text.lines().collect();
    let total = lines.len();
    if total == 0 {
        return Ok(format!("{rel} is empty\n"));
    }

    let (start, end) = params.around_line.map_or_else(
        || {
            let start = params.start.unwrap_or(1);
            let end = params.end.unwrap_or(total);
            (start.max(1), end.min(total))
        },
        |around| {
            let radius = clamp_usize(params.context, 30, 1, 1000);
            (
                around.saturating_sub(radius).max(1),
                (around + radius).min(total),
            )
        },
    );

    if start > total {
        return Ok(format!(
            "start line {start} is beyond the end of {rel} ({total} lines)\n"
        ));
    }
    if start > end {
        return Err(invalid(format!(
            "start ({start}) must not be after end ({end})"
        )));
    }

    let max_tokens = clamp_usize(params.max_tokens, DEFAULT_MAX_TOKENS, 1, 1_000_000);
    let max_bytes = max_tokens.saturating_mul(4);

    let mut out = format!("{rel}  lines {start}-{end} of {total}\n");
    let mut used = 0usize;
    let mut last = start;
    for (index, line) in lines.iter().enumerate() {
        let number = index + 1;
        if number < start {
            continue;
        }
        if number > end {
            break;
        }
        let rendered = format!("{number:>5} | {line}\n");
        if used + rendered.len() > max_bytes {
            out.push_str(&format!(
                "[truncated at line {last}; narrow start/end or raise max_tokens]\n"
            ));
            break;
        }
        used += rendered.len();
        out.push_str(&rendered);
        last = number;
    }
    Ok(out)
}

fn index_status_text(server: &SkipServer) -> String {
    let catalog = server
        .store
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let mut by_lang: HashMap<String, usize> = HashMap::new();
    for meta in &catalog.files {
        *by_lang.entry(meta.lang.label().to_string()).or_insert(0) += 1;
    }
    let mut langs: Vec<(String, usize)> = by_lang.into_iter().collect();
    langs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let pending = catalog.files.len().saturating_sub(catalog.content.len());
    let state_name = match catalog.state {
        crate::catalog::IndexState::Ready => "ready",
        crate::catalog::IndexState::Scanning => "scanning",
    };
    let mut out = format!(
        "root: {}\nstate: {state_name}\nfiles: {}\ncontent_indexed: {}\npending: {pending}\n",
        server.root.display(),
        catalog.files.len(),
        catalog.content.len()
    );
    out.push_str("by_language:\n");
    for (lang, count) in langs.iter().take(12) {
        out.push_str(&format!("  {lang}: {count}\n"));
    }
    out
}
