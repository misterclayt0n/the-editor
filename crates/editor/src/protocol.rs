//! The messages panes and CLI calls exchange with the server: one JSON
//! object per line over a Unix socket.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ClientMsg {
    /// Turns this connection into a pane that shows a buffer.
    Attach {
        cols: u16,
        rows: u16,
        /// What can split this pane: `rex`, `tmux`, or `none`.
        host: String,
        /// Absolute paths to open. The pane shows the first.
        #[serde(default)]
        open: Vec<String>,
        /// An existing buffer to show instead.
        #[serde(default)]
        buffer: Option<u64>,
        /// One-based line and column to put the cursor on.
        #[serde(default)]
        line: Option<usize>,
        #[serde(default)]
        col: Option<usize>,
        /// Command lines to run once the pane is attached.
        #[serde(default)]
        exec: Vec<String>,
    },
    Key {
        key: String,
    },
    Paste {
        text: String,
    },
    Resize {
        cols: u16,
        rows: u16,
    },
    Focus {
        gained: bool,
    },
    /// Something the pane could not do, such as open a split.
    Report {
        text: String,
    },
    /// What came of a `HostPick`: the index of the item chosen, nothing if
    /// the person closed the picker, or why the host could not show it.
    Picked {
        id: u64,
        #[serde(default)]
        index: Option<usize>,
        #[serde(default)]
        error: Option<String>,
    },
    Request {
        id: u64,
        method: String,
        #[serde(default)]
        params: Value,
    },
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ServerMsg {
    /// Terminal escape sequences to write to the pane's terminal.
    Frame { data: String },
    /// Asks the pane to open a new pane beside itself that runs `argv`.
    Spawn { direction: String, argv: Vec<String> },
    /// Asks the pane to move focus to the pane in `direction`.
    HostFocus { direction: String },
    /// Asks the pane to show a picker with its multiplexer's own picker and
    /// answer with `Picked`.
    HostPick {
        id: u64,
        title: String,
        /// A picture for every row, by one of Rex's icon names.
        #[serde(default)]
        icon: Option<String>,
        items: Vec<HostItem>,
    },
    /// Asks the pane to close the picker it is showing for `HostPick`.
    HostPickEnd { id: u64 },
    Exit {
        #[serde(default)]
        message: Option<String>,
    },
    Response {
        id: u64,
        #[serde(default)]
        result: Value,
        #[serde(default)]
        error: Option<String>,
    },
}

/// One row of a picker that a pane's multiplexer shows.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct HostItem {
    pub label: String,
    #[serde(default)]
    pub detail: String,
}

/// Where a session's socket lives when no path is given.
pub fn default_socket(session: &str) -> PathBuf {
    let dir = match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(runtime) if !runtime.is_empty() => PathBuf::from(runtime).join("the-editor"),
        // SAFETY: getuid has no preconditions and cannot fail.
        _ => std::env::temp_dir().join(format!("the-editor-{}", unsafe { libc::getuid() })),
    };
    dir.join(format!("{session}.sock"))
}

/// Makes `path` absolute against `base` without touching the filesystem.
pub fn absolute(path: &Path, base: &Path) -> PathBuf {
    let joined = if path.is_absolute() { path.to_path_buf() } else { base.join(path) };
    let mut out = PathBuf::new();
    for part in joined.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// Splits `path:line` or `path:line:col` into its parts. A path that exists
/// as written is left alone, so a file name may contain colons.
pub fn split_location(spec: &str, base: &Path) -> (String, Option<usize>, Option<usize>) {
    let exists = |path: &str| absolute(Path::new(path), base).exists();
    let strip = |text: &str| -> Option<(String, usize)> {
        let (head, tail) = text.rsplit_once(':')?;
        let number = tail.parse().ok()?;
        (!head.is_empty()).then(|| (head.to_string(), number))
    };
    if exists(spec) {
        return (spec.to_string(), None, None);
    }
    match strip(spec) {
        None => (spec.to_string(), None, None),
        Some((head, last)) => match strip(&head) {
            Some((path, line)) if !exists(&head) => (path, Some(line), Some(last)),
            _ => (head, Some(last), None),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locations_split_off_line_and_column() {
        let base = Path::new("/nonexistent-base");
        assert_eq!(split_location("src/a.rs", base), ("src/a.rs".to_string(), None, None));
        assert_eq!(split_location("src/a.rs:12", base), ("src/a.rs".to_string(), Some(12), None));
        assert_eq!(split_location("src/a.rs:12:3", base), ("src/a.rs".to_string(), Some(12), Some(3)));
        assert_eq!(split_location("a:b", base), ("a:b".to_string(), None, None));
    }

    #[test]
    fn absolute_resolves_dots_without_the_filesystem() {
        assert_eq!(absolute(Path::new("../x/./y"), Path::new("/a/b")), PathBuf::from("/a/x/y"));
        assert_eq!(absolute(Path::new("/z"), Path::new("/a/b")), PathBuf::from("/z"));
    }
}
