//! `the-editor`: a modal editor made of one local server, a terminal pane
//! per view, and a CLI that can run every command.

mod client;
mod commands;
mod document;
mod editor;
mod keymap;
mod protocol;
mod render;
mod rex;
mod server;
mod ui;

use std::io::Read;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::thread;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use serde_json::{Map, Value, json};

use crate::client::{Attach, Host};
use crate::protocol::{absolute, default_socket, split_location};

#[derive(Parser)]
#[command(
    name = "the-editor",
    version,
    about = "A modal editor: one local server, a terminal pane per view, and a CLI for every command"
)]
struct Cli {
    /// The server's socket [default: the editor of this directory or the nearest one above it]
    #[arg(long, global = true, env = "THE_EDITOR_SOCKET", value_name = "PATH")]
    socket: Option<PathBuf>,
    /// Use the server with this name instead of this directory's
    #[arg(long, global = true, env = "THE_EDITOR_SESSION", value_name = "NAME")]
    session: Option<String>,
    /// The pane to act on [default: the pane used last]
    #[arg(long, global = true, env = "THE_EDITOR_CLIENT", value_name = "ID")]
    client: Option<u64>,
    /// Files to open in this terminal
    #[arg(value_name = "PATH[:LINE[:COL]]")]
    files: Vec<String>,
    #[command(subcommand)]
    command: Option<Sub>,
}

#[derive(Subcommand)]
enum Sub {
    /// Show a buffer in this terminal
    Attach {
        #[arg(value_name = "PATH[:LINE[:COL]]")]
        files: Vec<String>,
        /// Show the buffer with this number
        #[arg(long, value_name = "ID")]
        buffer: Option<u64>,
        #[arg(long)]
        line: Option<usize>,
        #[arg(long)]
        col: Option<usize>,
        /// Run a command line once the pane is open; may be repeated
        #[arg(long, value_name = "LINE")]
        exec: Vec<String>,
    },
    /// Run the server in the foreground
    Server,
    /// Open a file in the pane used last, or in a new pane beside this terminal
    Open {
        #[arg(value_name = "PATH[:LINE[:COL]]")]
        path: String,
        /// Open it in a new pane: right, below, left, or above
        #[arg(long, value_name = "DIRECTION")]
        split: Option<String>,
    },
    /// Show `git diff ARGS` in the editor, or a patch from stdin with `-`
    Diff {
        /// Show it in a new pane: right, below, left, or above
        #[arg(long, value_name = "DIRECTION")]
        split: Option<String>,
        /// The buffer's name
        #[arg(long)]
        title: Option<String>,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// List the commands
    Commands,
    /// Run a command with arguments: a JSON object, or KEY=VALUE pairs
    Run {
        name: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Run a command line as typed after `:`, such as `write` or `open src/main.rs`
    Exec {
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        line: Vec<String>,
    },
    /// Type keys into a pane, such as `x d` or `space f`
    Keys {
        #[arg(required = true)]
        keys: Vec<String>,
    },
    /// Print state as JSON: state, buffers, clients, selection, text, commands, or bindings
    Get {
        #[arg(default_value = "state")]
        what: String,
        /// The buffer whose text to print [default: the pane's]
        #[arg(long, value_name = "ID")]
        buffer: Option<u64>,
    },
    /// Add the action to Rex's configuration that lets panes show their pickers in Rex
    RexSetup,
    /// Show the lines of stdin in a picker and print the one chosen
    Pick {
        #[arg(long, default_value = "pick")]
        title: String,
    },
}

/// A name for the server of a directory: the directory's name for people,
/// and a hash of its path to tell directories with one name apart.
fn directory_session(dir: &Path) -> String {
    let name: String = dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "root".to_string())
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') { ch } else { '_' })
        .take(40)
        .collect();
    // FNV-1a.
    let hash =
        dir.as_os_str().as_encoded_bytes().iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
        });
    format!("{name}-{:08x}", hash as u32)
}

/// The socket to use: the one given, or the named session's, or that of a
/// server running for this directory or the nearest directory above it.
fn socket_path(cli: &Cli, cwd: &Path) -> PathBuf {
    if let Some(socket) = &cli.socket {
        return absolute(socket, cwd);
    }
    if let Some(session) = &cli.session {
        return default_socket(session);
    }
    cwd.ancestors()
        .map(|dir| default_socket(&directory_session(dir)))
        .find(|socket| UnixStream::connect(socket).is_ok())
        .unwrap_or_else(|| default_socket(&directory_session(cwd)))
}

struct Context {
    socket: PathBuf,
    cwd: PathBuf,
    client: Option<u64>,
}

impl Context {
    fn request(&self, method: &str, mut params: Value) -> Result<Value, String> {
        if let Some(client) = self.client {
            params["client"] = json!(client);
        }
        client::request(&self.socket, method, params)
    }

    fn attach(
        &self,
        files: &[String],
        buffer: Option<u64>,
        line: Option<usize>,
        col: Option<usize>,
        exec: Vec<String>,
    ) -> Result<(), String> {
        let mut options = Attach { buffer, line, col, exec, ..Attach::default() };
        for (index, spec) in files.iter().enumerate() {
            let (path, at_line, at_col) = split_location(spec, &self.cwd);
            options.open.push(absolute(Path::new(&path), &self.cwd).display().to_string());
            if index == 0 {
                options.line = options.line.or(at_line);
                options.col = options.col.or(at_col);
            }
        }
        client::attach(&self.socket, options)
    }

    /// Runs a command that shows something. With no pane open, this opens
    /// one beside the terminal the CLI runs in and shows it there.
    fn show(&self, command: &str, mut args: Value, split: Option<String>) -> Result<(), String> {
        let panes = |ctx: &Context| -> Vec<u64> {
            let ids = |panes: &Value| {
                panes.as_array().map(|panes| panes.iter().filter_map(|pane| pane["id"].as_u64()).collect())
            };
            client::request(&ctx.socket, "get", json!({ "what": "clients" }))
                .ok()
                .and_then(|panes| ids(&panes))
                .unwrap_or_default()
        };
        let mut target = self.client;
        if panes(self).is_empty() {
            let host = Host::detect();
            if host == Host::None {
                return Err("no editor pane is open, and this shell is not inside Rex or tmux to open one; run `the-editor` in a terminal first".to_string());
            }
            let exe = std::env::current_exe().map_err(|error| format!("cannot find this program: {error}"))?;
            let argv = [
                exe.display().to_string(),
                "--socket".to_string(),
                self.socket.display().to_string(),
                "attach".to_string(),
            ];
            host.split(split.as_deref().unwrap_or("right"), &argv)?;
            let deadline = Instant::now() + Duration::from_secs(10);
            target = loop {
                if let Some(pane) = panes(self).first() {
                    break Some(*pane);
                }
                if Instant::now() > deadline {
                    return Err("the new pane did not open the editor".to_string());
                }
                thread::sleep(Duration::from_millis(30));
            };
        } else if let Some(direction) = split {
            args["split"] = json!(direction);
        }
        let mut params = json!({ "command": command, "args": args });
        if let Some(target) = target {
            params["client"] = json!(target);
        }
        client::request(&self.socket, "run", params).map(drop)
    }
}

/// Arguments for `run`: one JSON object, or `KEY=VALUE` pairs whose values
/// are JSON when they parse as JSON and text otherwise.
fn run_args(args: &[String]) -> Result<Value, String> {
    if let [only] = args
        && only.trim_start().starts_with('{')
    {
        return match serde_json::from_str::<Value>(only) {
            Ok(value) if value.is_object() => Ok(value),
            Ok(_) => Err("arguments must be a JSON object".to_string()),
            Err(error) => Err(format!("invalid JSON arguments: {error}")),
        };
    }
    let mut out = Map::new();
    for arg in args {
        let (key, value) =
            arg.split_once('=').ok_or_else(|| format!("expected KEY=VALUE or a JSON object, got {arg}"))?;
        out.insert(key.to_string(), serde_json::from_str(value).unwrap_or_else(|_| json!(value)));
    }
    Ok(Value::Object(out))
}

fn read_stdin() -> Result<String, String> {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).map_err(|error| format!("cannot read stdin: {error}"))?;
    Ok(input)
}

fn print_json(value: &Value) {
    println!("{}", serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string()));
}

fn run(cli: Cli) -> Result<ExitCode, String> {
    let cwd = std::env::current_dir().map_err(|error| format!("cannot find the working directory: {error}"))?;
    let ctx = Context { socket: socket_path(&cli, &cwd), cwd, client: cli.client };
    match cli.command {
        None => ctx.attach(&cli.files, None, None, None, Vec::new())?,
        Some(Sub::Attach { files, buffer, line, col, exec }) => ctx.attach(&files, buffer, line, col, exec)?,
        Some(Sub::Server) => server::run(&ctx.socket, ctx.cwd.clone())?,
        Some(Sub::RexSetup) => {
            for line in rex::setup()? {
                println!("{line}");
            }
        }
        Some(Sub::Open { path, split }) => {
            let (path, line, col) = split_location(&path, &ctx.cwd);
            let path = absolute(Path::new(&path), &ctx.cwd).display().to_string();
            ctx.show("open", json!({ "path": path, "line": line, "col": col }), split)?;
        }
        Some(Sub::Diff { split, title, args }) => {
            let (name, patch) = if args.first().is_some_and(|arg| arg == "-") {
                if args.len() > 1 {
                    return Err("options such as --title go before `-`".to_string());
                }
                ("[diff] stdin".to_string(), read_stdin()?)
            } else {
                // git runs here, so the diff is of the directory the CLI is in.
                let output = Command::new("git")
                    .args(["--no-pager", "diff", "--no-color", "--no-ext-diff"])
                    .args(&args)
                    .output()
                    .map_err(|error| format!("cannot run git: {error}"))?;
                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    return Err(stderr.lines().next().unwrap_or("git diff failed").trim().to_string());
                }
                let patch = String::from_utf8(output.stdout).map_err(|_| "the diff is not UTF-8".to_string())?;
                (format!("[diff] {}", args.join(" ")).trim_end().to_string(), patch)
            };
            if patch.trim().is_empty() {
                println!("there are no changes to show");
                return Ok(ExitCode::SUCCESS);
            }
            ctx.show("diff", json!({ "text": patch, "title": title.unwrap_or(name) }), split)?;
        }
        Some(Sub::Commands) => {
            let commands = ctx.request("get", json!({ "what": "commands" }))?;
            for command in commands.as_array().into_iter().flatten() {
                let aliases: Vec<&str> =
                    command["aliases"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                let params: Vec<&str> =
                    command["params"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                let name = [command["name"].as_str().unwrap_or(""), &params.join(" ").to_uppercase()].join(" ");
                let aliases = if aliases.is_empty() { String::new() } else { format!(" ({})", aliases.join(", ")) };
                println!("{:<34} {}{aliases}", name.trim_end(), command["doc"].as_str().unwrap_or(""));
            }
        }
        Some(Sub::Run { name, args }) => {
            let result = ctx.request("run", json!({ "command": name, "args": run_args(&args)? }))?;
            if !result.is_null() {
                print_json(&result);
            }
        }
        Some(Sub::Exec { line }) => {
            let result = ctx.request("exec", json!({ "line": line.join(" ") }))?;
            if !result.is_null() {
                print_json(&result);
            }
        }
        Some(Sub::Keys { keys }) => {
            ctx.request("keys", json!({ "keys": keys.join(" ") }))?;
        }
        Some(Sub::Get { what, buffer }) => {
            let result = ctx.request("get", json!({ "what": what, "buffer": buffer }))?;
            match result.as_str() {
                Some(text) => print!("{text}"),
                None => print_json(&result),
            }
        }
        Some(Sub::Pick { title }) => {
            let input = read_stdin()?;
            let items: Vec<&str> = input.lines().filter(|line| !line.trim().is_empty()).collect();
            match ctx.request("pick", json!({ "title": title, "items": items }))? {
                Value::Null => return Ok(ExitCode::FAILURE),
                Value::String(chosen) => println!("{chosen}"),
                other => print_json(&other),
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("the-editor: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_arguments_take_json_or_pairs() {
        let args = |args: &[&str]| run_args(&args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>());
        assert_eq!(args(&[]).unwrap(), json!({}));
        assert_eq!(args(&[r#"{"path":"a b","line":3}"#]).unwrap(), json!({ "path": "a b", "line": 3 }));
        assert_eq!(
            args(&["line=3", "extend=true", "path=src/a.rs"]).unwrap(),
            json!({ "line": 3, "extend": true, "path": "src/a.rs" })
        );
        assert!(args(&["oops"]).is_err());
        assert!(args(&["[1]"]).is_err());
    }

    #[test]
    fn directories_with_one_name_get_different_sessions() {
        let (a, b) = (directory_session(Path::new("/x/app")), directory_session(Path::new("/y/app")));
        assert!(a.starts_with("app-") && b.starts_with("app-"));
        assert_ne!(a, b);
        assert_eq!(a, directory_session(Path::new("/x/app")));
    }
}
