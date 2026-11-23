//! A buffer: its text, where it is saved, and its undo history.

use std::fs;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use the_editor_core::{History, Rope};

pub type DocId = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocKind {
    File,
    Scratch,
    /// A unified diff, shown with added and removed lines colored.
    Diff,
}

impl DocKind {
    pub fn name(self) -> &'static str {
        match self {
            DocKind::File => "file",
            DocKind::Scratch => "scratch",
            DocKind::Diff => "diff",
        }
    }
}

pub struct Document {
    pub id: DocId,
    pub text: Rope,
    pub path: Option<PathBuf>,
    /// The name shown for a buffer without a path.
    pub title: String,
    pub kind: DocKind,
    pub readonly: bool,
    pub history: History,
    /// One level of indentation: a tab, or some spaces.
    pub indent: String,
}

impl Document {
    pub fn new(id: DocId, title: &str, text: &str, kind: DocKind, readonly: bool) -> Self {
        Self {
            id,
            text: Rope::from_str(text),
            path: None,
            title: title.to_string(),
            kind,
            readonly,
            history: History::new(),
            indent: detect_indent(text),
        }
    }

    /// Reads `path` into a buffer. A path that does not exist yet gives an
    /// empty buffer that is created on the first save.
    pub fn open(id: DocId, path: &Path) -> Result<Self, String> {
        let (text, readonly) = match fs::read(path) {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(text) => (text, false),
                // Saving a lossy decode would corrupt the file.
                Err(error) => (String::from_utf8_lossy(error.as_bytes()).into_owned(), true),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (String::new(), false),
            Err(error) => return Err(format!("{}: {error}", path.display())),
        };
        if path.is_dir() {
            return Err(format!("{} is a directory", path.display()));
        }
        let mut doc = Self::new(id, "", &text, DocKind::File, readonly);
        doc.path = Some(path.to_path_buf());
        Ok(doc)
    }

    /// The buffer's name for the statusline and pickers.
    pub fn name(&self, cwd: &Path) -> String {
        match &self.path {
            Some(path) => path.strip_prefix(cwd).unwrap_or(path).display().to_string(),
            None => self.title.clone(),
        }
    }

    pub fn is_modified(&self) -> bool {
        !self.readonly && self.history.is_modified()
    }

    /// Writes the buffer to `path`, or to its own path, which then becomes
    /// its path. Returns the number of bytes written.
    pub fn save(&mut self, path: Option<PathBuf>) -> Result<usize, String> {
        let path = path.or_else(|| self.path.clone()).ok_or("the buffer has no file name; pass one")?;
        if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
        }
        let file = fs::File::create(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        let mut writer = BufWriter::new(file);
        for chunk in self.text.chunks() {
            writer.write_all(chunk.as_bytes()).map_err(|error| format!("{}: {error}", path.display()))?;
        }
        writer.flush().map_err(|error| format!("{}: {error}", path.display()))?;
        self.path = Some(path);
        self.kind = DocKind::File;
        self.readonly = false;
        self.history.mark_saved();
        Ok(self.text.len_bytes())
    }
}

/// Guesses the indentation unit from the first indented lines: a tab, or
/// the smallest run of leading spaces. Defaults to four spaces.
pub fn detect_indent(text: &str) -> String {
    let mut smallest: Option<usize> = None;
    for line in text.lines().take(500) {
        if line.starts_with('\t') {
            return "\t".to_string();
        }
        let spaces = line.len() - line.trim_start_matches(' ').len();
        if spaces >= 2 && spaces < line.len() {
            smallest = Some(smallest.map_or(spaces, |current| current.min(spaces)));
        }
    }
    " ".repeat(smallest.unwrap_or(4).min(8))
}

/// The line comment token for a file, by its extension or name.
pub fn comment_token(path: Option<&Path>) -> &'static str {
    let Some(path) = path else { return "#" };
    let extension = path.extension().and_then(|extension| extension.to_str()).unwrap_or("");
    match extension {
        "rs" | "c" | "h" | "cc" | "cpp" | "hpp" | "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "go" | "java"
        | "kt" | "swift" | "zig" | "scala" | "cs" | "dart" | "php" | "json5" | "jsonc" | "proto" | "glsl" => "//",
        "lua" | "sql" | "hs" | "elm" | "ada" => "--",
        "el" | "lisp" | "clj" | "scm" | "rkt" => ";;",
        "tex" | "erl" => "%",
        "vim" => "\"",
        _ => "#",
    }
}
