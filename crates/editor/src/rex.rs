//! Rex's own picker for the editor's pickers, and the Rex configuration
//! that it needs.
//!
//! Rex shows a picker only for an action in its configuration file. So
//! `the-editor rex-setup` installs one, and a pane runs it with `rex do`,
//! which prints the choice once a person has made it in a Rex app.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::client::run_tool;
use crate::protocol::HostItem;

/// The action that shows a picker, as `rex/the-editor.lua` names it.
const PICK_ACTION: &str = "the_editor_pick";
const ACTION_SOURCE: &str = include_str!("../rex/the-editor.lua");
/// The name Rex's `init.lua` loads the action's file by.
const MODULE: &str = "the-editor";
/// When no item's detail is longer than this many chars, details go at the
/// far end of the rows, where Rex puts short text such as a status.
/// Otherwise they go on a second line, which has room for a line of a file.
const SHORT_DETAIL: usize = 12;

/// The Rex CLI. Rex names its directory in every terminal it runs, which
/// still works after a shell profile has rewritten `PATH`.
pub fn program() -> String {
    std::env::var_os("REX_BIN_DIR")
        .map(|dir| Path::new(&dir).join("rex"))
        .filter(|rex| rex.is_file())
        .map_or_else(|| "rex".to_string(), |rex| rex.display().to_string())
}

/// What came of asking Rex to show a picker.
#[derive(Debug, PartialEq, Eq)]
pub enum Picked {
    /// The index of the item the person chose.
    Item(usize),
    /// The person closed the picker.
    Closed,
    /// Rex could not show the picker, and why.
    Unavailable(String),
}

/// The pick action's arguments. An item's `id` is its index.
fn pick_args(title: &str, icon: Option<&str>, items: &[HostItem]) -> Value {
    let short = items.iter().all(|item| item.detail.chars().count() <= SHORT_DETAIL);
    let field = if short { "detail" } else { "subtitle" };
    let items: Vec<Value> = items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let mut row = json!({ "id": index.to_string(), "title": item.label });
            if !item.detail.is_empty() {
                row[field] = json!(item.detail);
            }
            if let Some(icon) = icon {
                row["icon"] = json!(icon);
            }
            row
        })
        .collect();
    json!({ "title": title, "items": items })
}

/// Reads how `rex do` ended and what it printed for the pick action.
fn outcome(success: bool, stdout: &str, stderr: &str) -> Picked {
    if !success {
        let line = stderr.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("rex do failed");
        return Picked::Unavailable(if line.contains("no action named") {
            format!("Rex has no {PICK_ACTION} action; run `the-editor rex-setup` once to add it")
        } else {
            format!("rex: {}", line.trim_start_matches("Error: "))
        });
    }
    let answer: Value = serde_json::from_str(stdout).unwrap_or(Value::Null);
    if let Some(index) = answer["id"].as_str().and_then(|id| id.parse().ok()) {
        return Picked::Item(index);
    }
    Picked::Unavailable(match answer["why"].as_str() {
        Some("cancelled" | "timeout") => return Picked::Closed,
        Some("no_client") => "no Rex app is connected to show the picker".to_string(),
        Some("unsupported") => "the connected Rex apps cannot show pickers".to_string(),
        Some("busy") => "Rex is already showing another question".to_string(),
        _ => answer["detail"].as_str().unwrap_or("Rex could not show the picker").to_string(),
    })
}

/// A started `rex do` whose answer is still to come.
pub struct Pending {
    id: u64,
    args: String,
    stdin: Option<ChildStdin>,
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
}

/// The picker Rex is showing for a pane, kept so that it can be closed.
#[derive(Clone, Default)]
pub struct Showing(Arc<Mutex<Option<(u64, Child)>>>);

impl Showing {
    /// Starts Rex's picker for request `id`, in place of any it was
    /// showing. `wait` then gets the answer.
    pub fn start(&self, id: u64, title: &str, icon: Option<&str>, items: &[HostItem]) -> Result<Pending, String> {
        self.end(None);
        let mut child = Command::new(program())
            .args(["do", PICK_ACTION, "--json", "--args", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("cannot run rex: {error}"))?;
        let pending = Pending {
            id,
            args: pick_args(title, icon, items).to_string(),
            stdin: child.stdin.take(),
            stdout: child.stdout.take(),
            stderr: child.stderr.take(),
        };
        *self.0.lock().map_err(|_| "the pane lost track of Rex's picker".to_string())? = Some((id, child));
        Ok(pending)
    }

    /// Waits for the person to answer. Returns `None` if `end` closed the
    /// picker first.
    pub fn wait(&self, pending: Pending) -> Option<Picked> {
        if let Some(mut stdin) = pending.stdin {
            let _ = stdin.write_all(pending.args.as_bytes());
        }
        // Both reads end when `rex do` exits, or when `end` stops it.
        let (mut printed, mut errors) = (String::new(), String::new());
        if let Some(mut stdout) = pending.stdout {
            let _ = stdout.read_to_string(&mut printed);
        }
        if let Some(mut stderr) = pending.stderr {
            let _ = stderr.read_to_string(&mut errors);
        }
        let (_, mut child) = self.0.lock().ok()?.take_if(|(id, _)| *id == pending.id)?;
        let success = child.wait().is_ok_and(|status| status.success());
        Some(outcome(success, &printed, &errors))
    }

    /// Closes the picker shown for request `id`, or whichever is shown.
    /// Rex closes it in its apps when `rex do` stops.
    pub fn end(&self, id: Option<u64>) {
        let Ok(mut showing) = self.0.lock() else { return };
        let Some((_, mut child)) = showing.take_if(|(shown, _)| id.is_none_or(|id| *shown == id)) else { return };
        // SAFETY: the child has not been waited for, so the PID is still
        // its own, and kill has no other preconditions.
        unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
        let _ = child.wait();
    }
}

/// The path of Rex's `init.lua`, found the way Rex finds it.
fn config_path() -> Option<PathBuf> {
    let var = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    var("REX_CONFIG").or_else(|| {
        let base = var("XDG_CONFIG_HOME").or_else(|| Some(var("HOME")?.join(".config")))?;
        Some(base.join("rex").join("init.lua"))
    })
}

/// Whether Lua source loads the action's file with `require`.
fn requires_module(source: &str) -> bool {
    let wanted = format!("require\"{MODULE}\"");
    source.lines().map(str::trim_start).filter(|line| !line.starts_with("--")).any(|line| {
        let compact: String = line.chars().filter(|ch| !matches!(ch, ' ' | '\t' | '(' | ')')).collect();
        compact.replace('\'', "\"").contains(&wanted)
    })
}

/// Installs the pick action into Rex's configuration and has Rex read it.
/// Returns what it did, a line per step.
pub fn setup() -> Result<Vec<String>, String> {
    let init = config_path().ok_or("cannot find Rex's configuration; set HOME or REX_CONFIG")?;
    let dir = init.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let fail = |path: &Path| {
        let path = path.display().to_string();
        move |error: std::io::Error| format!("{path}: {error}")
    };
    std::fs::create_dir_all(dir).map_err(fail(dir))?;
    let module = dir.join(format!("{MODULE}.lua"));
    std::fs::write(&module, ACTION_SOURCE).map_err(fail(&module))?;
    let mut done = vec![format!("wrote {}", module.display())];

    let source = match std::fs::read_to_string(&init) {
        Ok(source) => source,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(fail(&init)(error)),
    };
    if requires_module(&source) {
        done.push(format!("{} already loads it", init.display()));
    } else {
        let gap = if source.is_empty() || source.ends_with('\n') { "" } else { "\n" };
        let line = format!("{gap}require(\"{MODULE}\") -- the-editor's picker, from `the-editor rex-setup`\n");
        std::fs::write(&init, source + &line).map_err(fail(&init))?;
        done.push(format!("added require(\"{MODULE}\") to {}", init.display()));
    }

    done.push(match run_tool(&program(), &["config".to_string(), "reload".to_string()]) {
        Ok(()) => "Rex read its configuration again; pickers in Rex panes now open in Rex".to_string(),
        Err(error) => format!("Rex did not read its configuration again ({error}); run `rex config reload`"),
    });
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_go_to_rex_with_their_index_as_id() {
        let item = |label: &str, detail: &str| HostItem { label: label.to_string(), detail: detail.to_string() };
        // Statuses fit at the far end of a row.
        assert_eq!(
            pick_args("buffers", Some("document"), &[item("src/a.rs", ""), item("src/b.rs", "[+]")]),
            json!({ "title": "buffers", "items": [
                { "id": "0", "title": "src/a.rs", "icon": "document" },
                { "id": "1", "title": "src/b.rs", "detail": "[+]", "icon": "document" },
            ] })
        );
        // One long detail puts every detail on a second line, short ones too.
        assert_eq!(
            pick_args("search", None, &[item("a.rs:3", "fn main() {"), item("a.rs:7", "let total = counts.len();")]),
            json!({ "title": "search", "items": [
                { "id": "0", "title": "a.rs:3", "subtitle": "fn main() {" },
                { "id": "1", "title": "a.rs:7", "subtitle": "let total = counts.len();" },
            ] })
        );
    }

    #[test]
    fn answers_from_rex_are_a_choice_a_close_or_a_reason() {
        assert_eq!(outcome(true, "{\n  \"id\": \"17\"\n}\n", ""), Picked::Item(17));
        assert_eq!(outcome(true, r#"{"why":"cancelled"}"#, ""), Picked::Closed);
        assert_eq!(outcome(true, r#"{"why":"timeout"}"#, ""), Picked::Closed);
        let unavailable = |picked: Picked| match picked {
            Picked::Unavailable(reason) => reason,
            other => panic!("expected a reason, got {other:?}"),
        };
        assert!(unavailable(outcome(true, r#"{"why":"no_client"}"#, "")).contains("no Rex app"));
        assert_eq!(unavailable(outcome(true, r#"{"why":"failed","detail":"it broke"}"#, "")), "it broke");
        // Output that is not the action's is not a choice.
        assert!(matches!(outcome(true, "", ""), Picked::Unavailable(_)));
        assert!(matches!(outcome(true, r#"{"id":"x"}"#, ""), Picked::Unavailable(_)));
        let missing = "Error: no action named \"the_editor_pick\". Run \"rex actions\" to list them.\n";
        assert!(unavailable(outcome(false, "", missing)).contains("the-editor rex-setup"));
        assert_eq!(unavailable(outcome(false, r#"{"id":"3"}"#, "\nError: no server\n")), "rex: no server");
    }

    #[test]
    fn a_require_of_the_module_is_found_however_it_is_written() {
        assert!(requires_module("rex.bind('a', 'b')\nrequire(\"the-editor\")\n"));
        assert!(requires_module("  require 'the-editor'"));
        assert!(requires_module("local editor = require( \"the-editor\" ) -- pickers"));
        assert!(!requires_module("-- require(\"the-editor\")\n"));
        assert!(!requires_module("require(\"the-editor-themes\")\nrequire(\"keys\")\n"));
        assert!(!requires_module(""));
    }
}
