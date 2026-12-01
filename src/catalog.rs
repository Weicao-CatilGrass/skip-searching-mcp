use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use ignore::WalkBuilder;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc;

use crate::progress::IndexProgress;

pub(crate) const MAX_INDEX_BYTES: u64 = 2 * 1024 * 1024;
const WATCH_DEBOUNCE_MS: u64 = 400;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lang {
    Rust,
    Python,
    Ts,
    Js,
    Go,
    C,
    Cpp,
    Java,
    Csharp,
    Ruby,
    Php,
    Shell,
    Markdown,
    Json,
    Toml,
    Yaml,
    Html,
    Css,
    Sql,
    Other,
}

impl Lang {
    pub(crate) fn from_path(path: &Path) -> Self {
        let ext = path
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        match ext.as_str() {
            "rs" => Self::Rust,
            "py" | "pyi" => Self::Python,
            "ts" | "tsx" | "mts" | "cts" => Self::Ts,
            "js" | "jsx" | "mjs" | "cjs" => Self::Js,
            "go" => Self::Go,
            "c" | "h" => Self::C,
            "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => Self::Cpp,
            "java" => Self::Java,
            "cs" => Self::Csharp,
            "rb" => Self::Ruby,
            "php" => Self::Php,
            "sh" | "bash" | "zsh" => Self::Shell,
            "md" | "markdown" => Self::Markdown,
            "json" => Self::Json,
            "toml" => Self::Toml,
            "yaml" | "yml" => Self::Yaml,
            "html" | "htm" => Self::Html,
            "css" | "scss" => Self::Css,
            "sql" => Self::Sql,
            _ => Self::Other,
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Python => "python",
            Self::Ts => "typescript",
            Self::Js => "javascript",
            Self::Go => "go",
            Self::C => "c",
            Self::Cpp => "cpp",
            Self::Java => "java",
            Self::Csharp => "csharp",
            Self::Ruby => "ruby",
            Self::Php => "php",
            Self::Shell => "shell",
            Self::Markdown => "markdown",
            Self::Json => "json",
            Self::Toml => "toml",
            Self::Yaml => "yaml",
            Self::Html => "html",
            Self::Css => "css",
            Self::Sql => "sql",
            Self::Other => "other",
        }
    }
}

#[derive(Clone)]
pub(crate) struct FileMeta {
    pub(crate) rel: String,
    pub(crate) abs: PathBuf,
    pub(crate) size: u64,
    pub(crate) mtime: u64,
    pub(crate) lang: Lang,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum IndexState {
    #[default]
    Scanning,
    Ready,
}

#[derive(Default)]
pub(crate) struct Catalog {
    pub(crate) files: Vec<FileMeta>,
    pub(crate) by_rel: HashMap<String, usize>,
    pub(crate) content: HashMap<String, String>,
    pub(crate) state: IndexState,
}

impl Catalog {
    pub(crate) fn reindex(&mut self) {
        self.files.sort_by(|a, b| a.rel.cmp(&b.rel));
        self.by_rel = self
            .files
            .iter()
            .enumerate()
            .map(|(index, meta)| (meta.rel.clone(), index))
            .collect();
    }
}

pub(crate) fn scan_files(root: &Path) -> Vec<FileMeta> {
    let mut files = Vec::new();
    let walker = WalkBuilder::new(root)
        .standard_filters(true)
        .require_git(false)
        .build();
    for entry in walker.flatten() {
        let Some(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let path = entry.path();
        files.push(FileMeta {
            rel: rel_path(root, path),
            abs: path.to_path_buf(),
            size: metadata.len(),
            mtime: mtime_secs(&metadata),
            lang: Lang::from_path(path),
        });
    }
    files
}

/// Filters watch events by the same `.gitignore` rules the walker follows, so
/// no assumption is made about which directories are heavy. The matcher is read
/// once from the root `.gitignore` and `.git/info/exclude`; nested `.gitignore`
/// files are honored by the walk itself, and a rules change is picked up on the
/// next start.
struct WatchFilter {
    root: PathBuf,
    ignore: Gitignore,
}

impl WatchFilter {
    fn new(root: &Path) -> Self {
        let mut builder = GitignoreBuilder::new(root);
        for candidate in [
            root.join(".gitignore"),
            root.join(".git").join("info").join("exclude"),
        ] {
            if candidate.is_file() {
                let _ = builder.add(candidate);
            }
        }
        let ignore = builder.build().unwrap_or_else(|_| Gitignore::empty());
        Self {
            root: root.to_path_buf(),
            ignore,
        }
    }

    fn should_ignore(&self, path: &Path) -> bool {
        let Ok(rel) = path.strip_prefix(&self.root) else {
            return true;
        };
        if rel.as_os_str().is_empty() {
            return false;
        }
        // The walker skips hidden entries by default; mirror that here.
        if rel
            .components()
            .any(|component| component.as_os_str().to_string_lossy().starts_with('.'))
        {
            return true;
        }
        self.ignore
            .matched_path_or_any_parents(rel, path.is_dir())
            .is_ignore()
    }
}

pub(crate) async fn initial_index(store: Arc<RwLock<Catalog>>, root: PathBuf) {
    let progress = IndexProgress::new();
    let started = Instant::now();

    let files = tokio::task::spawn_blocking(move || scan_files(&root))
        .await
        .unwrap_or_default();
    progress.scanned(files.len());

    let total_files = files.len();
    let total = u64::try_from(total_files).unwrap_or(u64::MAX);
    let mut small_first = files.clone();
    small_first.sort_by_key(|meta| meta.size);

    {
        let mut catalog = store
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        catalog.files = files;
        catalog.reindex();
        catalog.state = IndexState::Scanning;
    }

    progress.indexing(total);
    let mut done = 0u64;
    for meta in &small_first {
        if meta.size <= MAX_INDEX_BYTES
            && !is_binary_ext(&meta.rel)
            && let Some(text) = read_text(&meta.abs).await
        {
            let mut catalog = store
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            catalog.content.insert(meta.rel.clone(), text);
        }
        done += 1;
        progress.at(done, &meta.rel);
        tokio::task::yield_now().await;
    }

    {
        let mut catalog = store
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        catalog.state = IndexState::Ready;
    }
    progress.ready(total_files, started.elapsed());
}

async fn refresh_index(store: Arc<RwLock<Catalog>>, root: PathBuf) {
    let files = tokio::task::spawn_blocking(move || scan_files(&root))
        .await
        .unwrap_or_default();

    let known: HashMap<String, (u64, u64)> = {
        let catalog = store
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        catalog
            .files
            .iter()
            .map(|meta| (meta.rel.clone(), (meta.size, meta.mtime)))
            .collect()
    };

    let changed: Vec<FileMeta> = files
        .iter()
        .filter(|meta| {
            meta.size <= MAX_INDEX_BYTES
                && !is_binary_ext(&meta.rel)
                && known
                    .get(&meta.rel)
                    .is_none_or(|&(size, mtime)| size != meta.size || mtime != meta.mtime)
        })
        .cloned()
        .collect();

    {
        let mut catalog = store
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        catalog.files = files;
        catalog.reindex();
        let present: HashSet<String> = catalog.files.iter().map(|meta| meta.rel.clone()).collect();
        catalog.content.retain(|key, _| present.contains(key));
    }

    for meta in changed {
        if let Some(text) = read_text(&meta.abs).await {
            let mut catalog = store
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            catalog.content.insert(meta.rel, text);
        } else {
            let mut catalog = store
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            catalog.content.remove(&meta.rel);
        }
    }
}

pub(crate) fn spawn_watcher(
    store: Arc<RwLock<Catalog>>,
    root: PathBuf,
) -> Result<RecommendedWatcher> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let filter = WatchFilter::new(&root);
    let mut watcher = notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
        let Ok(event) = result else {
            return;
        };
        if matches!(event.kind, notify::EventKind::Access(_)) {
            return;
        }
        // Events under ignored or hidden paths are dropped at the source so a
        // churning build cache never triggers a rescan.
        if event.paths.iter().any(|path| !filter.should_ignore(path)) {
            let _ = tx.send(());
        }
    })
    .context("cannot start file watcher")?;
    watcher
        .watch(&root, RecursiveMode::Recursive)
        .context("cannot watch root")?;

    tokio::spawn(async move {
        while rx.recv().await.is_some() {
            loop {
                let quiet =
                    tokio::time::timeout(Duration::from_millis(WATCH_DEBOUNCE_MS), rx.recv()).await;
                if quiet.is_err() || matches!(quiet, Ok(None)) {
                    break;
                }
            }
            refresh_index(store.clone(), root.clone()).await;
        }
    });

    Ok(watcher)
}

pub(crate) async fn read_text(path: &Path) -> Option<String> {
    let bytes = tokio::fs::read(path).await.ok()?;
    if bytes.iter().take(8192).any(|&byte| byte == 0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

pub(crate) fn simplify_path(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return PathBuf::from(rest.to_string());
    }
    path
}

fn rel_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn mtime_secs(metadata: &std::fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_secs())
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

pub(crate) fn is_binary_ext(rel: &str) -> bool {
    let ext = rel
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "bmp"
            | "ico"
            | "tif"
            | "tiff"
            | "pdf"
            | "zip"
            | "gz"
            | "tgz"
            | "tar"
            | "7z"
            | "rar"
            | "exe"
            | "dll"
            | "so"
            | "dylib"
            | "bin"
            | "o"
            | "obj"
            | "a"
            | "lib"
            | "class"
            | "jar"
            | "wasm"
            | "woff"
            | "woff2"
            | "ttf"
            | "otf"
            | "mp3"
            | "mp4"
            | "mov"
            | "avi"
            | "mkv"
            | "wav"
            | "flac"
            | "psd"
            | "blend"
            | "fbx"
    )
}

#[allow(clippy::cast_precision_loss)] // sizes are shown rounded; exact bytes are not needed
pub(crate) fn display_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!(
            "{:.1}K",
            f64::from(u32::try_from(bytes).unwrap_or(u32::MAX)) / 1024.0
        )
    } else {
        format!("{:.1}M", (bytes as f64) / (1024.0 * 1024.0))
    }
}

pub(crate) fn format_age(mtime: u64) -> String {
    let now = now_secs();
    if mtime == 0 || now <= mtime {
        return "?".to_string();
    }
    let elapsed = now - mtime;
    if elapsed < 60 {
        format!("{elapsed}s")
    } else if elapsed < 3600 {
        format!("{}m", elapsed / 60)
    } else if elapsed < 86_400 {
        format!("{}h", elapsed / 3600)
    } else {
        format!("{}d", elapsed / 86_400)
    }
}

pub(crate) fn catalog_state_label(catalog: &Catalog) -> String {
    match catalog.state {
        IndexState::Ready => format!("ready({}/{})", catalog.content.len(), catalog.files.len()),
        IndexState::Scanning => {
            format!(
                "scanning({}/{})",
                catalog.content.len(),
                catalog.files.len()
            )
        }
    }
}
