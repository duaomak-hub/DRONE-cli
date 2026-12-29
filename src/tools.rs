//! What the model can do to the computer.

use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::provider::ToolSpec;
use crate::shell::Shell;

const MAX_OUTPUT: usize = 60_000;
const MAX_FILE: u64 = 10_000_000;

#[derive(Deserialize)]
struct ReadArgs {
    path: String,
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct ListArgs {
    path: Option<String>,
}

#[derive(Deserialize)]
struct GlobArgs {
    pattern: String,
    path: Option<String>,
}

#[derive(Deserialize)]
struct GrepArgs {
    pattern: String,
    path: Option<String>,
    glob: Option<String>,
    #[serde(default)]
    ignore_case: bool,
}

#[derive(Deserialize)]
struct WriteArgs {
    path: String,
    content: String,
}

#[derive(Deserialize)]
struct EditArgs {
    path: String,
    old_string: String,
    new_string: String,
    #[serde(default)]
    replace_all: bool,
}

#[derive(Deserialize)]
struct CommandArgs {
    command: String,
    timeout_seconds: Option<u64>,
}

pub fn specs(shell: &Shell) -> Vec<ToolSpec> {
    let string = |text: &str| json!({"type": "string", "description": text});
    let spec = |name, description: &str, properties: Value, required: &[&str]| ToolSpec {
        name,
        description: description.into(),
        schema: json!({"type": "object", "properties": properties, "required": required}),
    };
    vec![
        spec(
            "read_file",
            "Read a text file. Every line is prefixed with its number and a tab, which are not part of the file. \
             Returns up to 2000 lines; use offset and limit for more.",
            json!({
                "path": string("The file, relative to the workspace or absolute"),
                "offset": {"type": "integer", "minimum": 1, "description": "First line to return, counted from 1"},
                "limit": {"type": "integer", "minimum": 1, "description": "Number of lines to return"},
            }),
            &["path"],
        ),
        spec(
            "list_dir",
            "List a directory. Directories end with a slash.",
            json!({"path": string("The directory; the workspace if left out")}),
            &[],
        ),
        spec(
            "glob",
            "Find files by name, such as `**/*.rs`. Skips files that git ignores.",
            json!({"pattern": string("The glob pattern"), "path": string("The directory to search; the workspace if left out")}),
            &["pattern"],
        ),
        spec(
            "grep",
            "Search file contents with a regular expression (Rust syntax). Returns path:line:text. Skips files that git ignores.",
            json!({
                "pattern": string("The regular expression"),
                "path": string("The file or directory to search; the workspace if left out"),
                "glob": string("Only search files that match this, such as `*.ts`"),
                "ignore_case": {"type": "boolean"},
            }),
            &["pattern"],
        ),
        spec(
            "edit_file",
            "Replace text in a file. old_string must match exactly, whitespace included, and only once unless \
             replace_all is set. Read the file first. Prefer this to write_file for existing files.",
            json!({
                "path": string("The file"),
                "old_string": string("The text to replace"),
                "new_string": string("The new text"),
                "replace_all": {"type": "boolean", "description": "Replace every occurrence"},
            }),
            &["path", "old_string", "new_string"],
        ),
        spec(
            "write_file",
            "Create a file, or replace all of an existing one. Creates missing directories.",
            json!({"path": string("The file"), "content": string("The whole new content")}),
            &["path", "content"],
        ),
        spec(
            "run_command",
            &format!(
                "Run a command with {} in the workspace. Each call starts a new shell. There is no input, so never \
                 start anything interactive. Use the file tools rather than commands to read, search and edit files.",
                shell.name
            ),
            json!({
                "command": string("The command"),
                "timeout_seconds": {"type": "integer", "minimum": 1, "maximum": 1800, "description": "Default 120"},
            }),
            &["command"],
        ),
    ]
}

/// A call that has been checked and can be shown to the user, but has not run.
pub enum Action {
    Read { path: PathBuf, offset: usize, limit: usize },
    List { path: PathBuf },
    Glob { pattern: String, path: PathBuf },
    Grep { pattern: String, path: PathBuf, glob: Option<String>, ignore_case: bool },
    /// `old` is `None` for a new file.
    Write { path: PathBuf, old: Option<String>, new: String },
    Command { command: String, limit: Duration },
}

/// What has to be true for an action to go ahead without asking.
#[derive(Debug, PartialEq, Eq)]
pub enum Risk {
    /// Reads inside the workspace.
    None,
    /// Edits inside the workspace.
    Edit,
    /// Everything else, with the reason if it is not obvious.
    High(&'static str),
}

pub struct Workspace {
    pub root: PathBuf,
    pub shell: Shell,
}

fn parse<T: DeserializeOwned>(args: &Value) -> Result<T> {
    serde_json::from_value(args.clone()).context("invalid arguments")
}

impl Workspace {
    pub fn new(shell: Shell) -> Result<Self> {
        let root = dunce::canonicalize(std::env::current_dir()?)?;
        Ok(Self { root, shell })
    }

    /// Finds the real location of a path that may not exist yet. Follows every link on the way, so
    /// that a link can not make an outside file look like it is in the workspace.
    fn resolve(&self, path: &str) -> Result<PathBuf> {
        if path.trim().is_empty() {
            bail!("the path is empty");
        }
        let path = match path.strip_prefix("~/").or(path.strip_prefix("~\\")) {
            Some(rest) => dirs::home_dir().context("no home directory")?.join(rest),
            None => self.root.join(path),
        };
        let mut real = PathBuf::new();
        for part in path.components() {
            match part {
                Component::CurDir => {}
                Component::ParentDir => {
                    real.pop();
                }
                part => {
                    real.push(part);
                    if let Ok(found) = dunce::canonicalize(&real) {
                        real = found;
                    } else if real.is_symlink() {
                        bail!("{} is a broken link", real.display());
                    }
                }
            }
        }
        Ok(real)
    }

    fn resolve_or_root(&self, path: Option<&str>) -> Result<PathBuf> {
        self.resolve(path.filter(|p| !p.trim().is_empty()).unwrap_or("."))
    }

    /// The path as the user and the model should see it.
    pub fn show(&self, path: &Path) -> String {
        let path = path.strip_prefix(&self.root).unwrap_or(path);
        if path.as_os_str().is_empty() { ".".into() } else { path.display().to_string() }
    }

    pub fn plan(&self, name: &str, args: &Value) -> Result<Action> {
        Ok(match name {
            "read_file" => {
                let a: ReadArgs = parse(args)?;
                Action::Read {
                    path: self.resolve(&a.path)?,
                    offset: a.offset.unwrap_or(1).max(1),
                    limit: a.limit.unwrap_or(2000),
                }
            }
            "list_dir" => {
                let a: ListArgs = parse(args)?;
                Action::List { path: self.resolve_or_root(a.path.as_deref())? }
            }
            "glob" => {
                let a: GlobArgs = parse(args)?;
                Action::Glob { path: self.resolve_or_root(a.path.as_deref())?, pattern: a.pattern }
            }
            "grep" => {
                let a: GrepArgs = parse(args)?;
                Action::Grep {
                    path: self.resolve_or_root(a.path.as_deref())?,
                    pattern: a.pattern,
                    glob: a.glob,
                    ignore_case: a.ignore_case,
                }
            }
            "write_file" => {
                let a: WriteArgs = parse(args)?;
                let path = self.resolve(&a.path)?;
                let old = match std::fs::read(&path) {
                    Ok(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                    Err(e) => return Err(e).with_context(|| format!("can not write {}", self.show(&path))),
                };
                Action::Write { path, old, new: a.content }
            }
            "edit_file" => {
                let a: EditArgs = parse(args)?;
                let path = self.resolve(&a.path)?;
                let old = std::fs::read(&path).with_context(|| format!("can not read {}", self.show(&path)))?;
                let old = String::from_utf8(old).ok().context("the file is not UTF-8 text")?;
                let new = replace(&old, &a.old_string, &a.new_string, a.replace_all)?;
                Action::Write { path, old: Some(old), new }
            }
            "run_command" => {
                let a: CommandArgs = parse(args)?;
                if a.command.trim().is_empty() {
                    bail!("the command is empty");
                }
                let seconds = a.timeout_seconds.unwrap_or(120).clamp(1, 1800);
                Action::Command { command: a.command, limit: Duration::from_secs(seconds) }
            }
            name => bail!("there is no tool named '{name}'"),
        })
    }

    pub fn risk(&self, action: &Action) -> Risk {
        match action {
            Action::Read { path, .. }
            | Action::List { path }
            | Action::Glob { path, .. }
            | Action::Grep { path, .. } => {
                if path.starts_with(&self.root) { Risk::None } else { Risk::High("outside the workspace") }
            }
            Action::Write { path, .. } => match path.strip_prefix(&self.root) {
                Err(_) => Risk::High("outside the workspace"),
                // Hooks and config in here can run commands. Windows ignores case and trailing dots.
                Ok(inner)
                    if inner.components().any(|c| {
                        let name = c.as_os_str().to_string_lossy().to_lowercase();
                        name.trim_end_matches(['.', ' ']) == ".git" || name.starts_with(".git:")
                    }) =>
                {
                    Risk::High("inside .git, where files can run commands")
                }
                Ok(_) => Risk::Edit,
            },
            Action::Command { .. } => Risk::High(""),
        }
    }

    /// Returns the output, and false if the command failed.
    pub async fn run(&self, action: Action) -> Result<(String, bool)> {
        let text = match action {
            Action::Read { path, offset, limit } => read(&path, offset, limit)?,
            Action::List { path } => list(&path)?,
            Action::Write { path, old, new } => {
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                std::fs::write(&path, &new).with_context(|| format!("can not write {}", self.show(&path)))?;
                let verb = if old.is_some() { "Updated" } else { "Created" };
                format!("{verb} {} ({} lines)", self.show(&path), new.lines().count())
            }
            Action::Command { command, limit } => return self.shell.run(&command, &self.root, limit).await,
            // Searching a large tree takes a while, and Ctrl+C has to work meanwhile.
            Action::Glob { pattern, path } => {
                let root = self.root.clone();
                tokio::task::spawn_blocking(move || glob(&root, &path, &pattern)).await??
            }
            Action::Grep { pattern, path, glob, ignore_case } => {
                let root = self.root.clone();
                tokio::task::spawn_blocking(move || grep(&root, &path, &pattern, glob.as_deref(), ignore_case))
                    .await??
            }
        };
        Ok((text, true))
    }
}

fn replace(text: &str, old: &str, new: &str, all: bool) -> Result<String> {
    if old.is_empty() {
        bail!("old_string is empty; use write_file to create a file");
    }
    if old == new {
        bail!("old_string and new_string are the same");
    }
    let mut old = old.to_string();
    let mut new = new.to_string();
    if text.contains("\r\n") && !old.contains('\r') {
        // The model does not see the \r of Windows line endings.
        let windows = old.replace('\n', "\r\n");
        if text.contains(&windows) {
            old = windows;
            new = new.replace("\r\n", "\n").replace('\n', "\r\n");
        }
    }
    match text.matches(&old).count() {
        0 => bail!("old_string was not found; read the file again and copy the text exactly"),
        1 => Ok(text.replacen(&old, &new, 1)),
        _ if all => Ok(text.replace(&old, &new)),
        n => bail!("old_string occurs {n} times; add surrounding lines to make it unique, or set replace_all"),
    }
}

fn read(path: &Path, offset: usize, limit: usize) -> Result<String> {
    let info = std::fs::metadata(path).with_context(|| format!("can not read {}", path.display()))?;
    if info.is_dir() {
        bail!("this is a directory; use list_dir");
    }
    if !info.is_file() {
        bail!("this is not a regular file");
    }
    if info.len() > MAX_FILE {
        bail!("the file has {} bytes, which is too much; use grep or a command", info.len());
    }
    let bytes = std::fs::read(path)?;
    if bytes.contains(&0) {
        bail!("this is a binary file");
    }
    let text = String::from_utf8_lossy(&bytes);
    let total = text.lines().count();
    let mut out = String::new();
    let mut next = offset;
    for (i, line) in text.lines().enumerate().skip(offset - 1).take(limit) {
        if out.len() > MAX_OUTPUT {
            break;
        }
        let _ = writeln!(out, "{}\t{}", i + 1, shorten(line, 2000));
        next = i + 2;
    }
    if total == 0 {
        return Ok("[the file is empty]".into());
    }
    if offset > total {
        bail!("the file has only {total} lines");
    }
    if next <= total {
        let _ = writeln!(out, "[{total} lines in total; continue with offset {next}]");
    }
    Ok(out)
}

fn shorten(line: &str, max: usize) -> String {
    if line.len() <= max { line.into() } else { format!("{}…", &line[..line.floor_char_boundary(max)]) }
}

fn list(path: &Path) -> Result<String> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(path).with_context(|| format!("can not list {}", path.display()))? {
        let entry = entry?;
        let mut name = entry.file_name().to_string_lossy().into_owned();
        if entry.path().is_dir() {
            name.push('/');
        }
        names.push(name);
    }
    names.sort();
    Ok(join(names, "[the directory is empty]"))
}

fn join(lines: Vec<String>, empty: &str) -> String {
    const MAX: usize = 500;
    if lines.is_empty() {
        return empty.into();
    }
    let extra = lines.len().saturating_sub(MAX);
    let mut out = String::new();
    for line in lines.into_iter().take(MAX) {
        out += &line;
        out.push('\n');
        if out.len() > MAX_OUTPUT {
            out += "[more results left out; narrow the search]";
            return out;
        }
    }
    if extra > 0 {
        let _ = write!(out, "[{extra} or more further results left out; narrow the search]");
    }
    out
}

fn files(path: &Path) -> impl Iterator<Item = PathBuf> {
    ignore::WalkBuilder::new(path)
        .hidden(false)
        .require_git(false)
        .filter_entry(|e| e.file_name() != ".git")
        .sort_by_file_path(|a, b| a.cmp(b))
        .build()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
        .map(ignore::DirEntry::into_path)
}

fn matcher(pattern: &str) -> Result<globset::GlobMatcher> {
    Ok(globset::GlobBuilder::new(pattern).literal_separator(true).build()?.compile_matcher())
}

fn relative<'a>(root: &Path, path: &'a Path) -> std::path::Display<'a> {
    path.strip_prefix(root).unwrap_or(path).display()
}

fn glob(root: &Path, path: &Path, pattern: &str) -> Result<String> {
    if !path.is_dir() {
        bail!("{} is not a directory", path.display());
    }
    let matcher = matcher(pattern)?;
    let found = files(path)
        .filter(|f| f.strip_prefix(path).is_ok_and(|f| matcher.is_match(f)))
        .take(1001)
        .map(|f| relative(root, &f).to_string())
        .collect();
    Ok(join(found, "[no files match]"))
}

fn grep(root: &Path, path: &Path, pattern: &str, glob: Option<&str>, ignore_case: bool) -> Result<String> {
    if !path.exists() {
        bail!("{} does not exist", path.display());
    }
    let regex = regex::RegexBuilder::new(pattern).case_insensitive(ignore_case).build()?;
    let matcher = glob.map(matcher).transpose()?;
    let wanted = |file: &Path| {
        let Some(matcher) = &matcher else { return true };
        // `*.ts` should find files at any depth, as it does in ripgrep.
        matcher.is_match(file.strip_prefix(path).unwrap_or(file))
            || file.file_name().is_some_and(|name| matcher.is_match(name))
    };
    let mut found = Vec::new();
    for file in files(path).filter(|f| wanted(f)) {
        if std::fs::metadata(&file).map_or(true, |m| m.len() > MAX_FILE) {
            continue;
        }
        let Ok(bytes) = std::fs::read(&file) else { continue };
        if bytes.contains(&0) {
            continue;
        }
        for (i, line) in String::from_utf8_lossy(&bytes).lines().enumerate() {
            if regex.is_match(line) {
                found.push(format!("{}:{}:{}", relative(root, &file), i + 1, shorten(line, 400)));
            }
        }
        if found.len() > 1000 {
            break;
        }
    }
    Ok(join(found, "[no matches]"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace() -> (tempfile::TempDir, Workspace) {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap().join("ws");
        std::fs::create_dir(&root).unwrap();
        (dir, Workspace { root, shell: Shell::new(None).unwrap() })
    }

    async fn call(ws: &Workspace, name: &str, args: Value) -> Result<String> {
        Ok(ws.run(ws.plan(name, &args)?).await?.0)
    }

    #[tokio::test]
    async fn write_read_edit_search() {
        let (_dir, ws) = workspace();
        call(&ws, "write_file", json!({"path": "src/a.txt", "content": "one\ntwo\nthree\n"})).await.unwrap();
        call(&ws, "edit_file", json!({"path": "src/a.txt", "old_string": "two", "new_string": "2"})).await.unwrap();
        let text = call(&ws, "read_file", json!({"path": "src/a.txt", "offset": 2, "limit": 1})).await.unwrap();
        assert_eq!(text, "2\t2\n[3 lines in total; continue with offset 3]\n");
        assert!(call(&ws, "read_file", json!({"path": "src/a.txt", "offset": 9})).await.is_err());

        std::fs::write(ws.root.join(".gitignore"), "hidden.txt").unwrap();
        std::fs::write(ws.root.join("hidden.txt"), "three").unwrap();
        let sep = std::path::MAIN_SEPARATOR;
        assert_eq!(call(&ws, "glob", json!({"pattern": "**/*.txt"})).await.unwrap(), format!("src{sep}a.txt\n"));
        assert_eq!(
            call(&ws, "grep", json!({"pattern": "THREE", "glob": "*.txt", "ignore_case": true})).await.unwrap(),
            format!("src{sep}a.txt:3:three\n")
        );
        assert_eq!(call(&ws, "list_dir", json!({})).await.unwrap(), ".gitignore\nhidden.txt\nsrc/\n");
    }

    #[test]
    fn replace_rules() {
        assert_eq!(replace("a\r\nb\r\nc", "a\nb", "x\ny", false).unwrap(), "x\r\ny\r\nc");
        assert!(replace("aa", "a", "b", false).is_err());
        assert_eq!(replace("aa", "a", "b", true).unwrap(), "bb");
        assert!(replace("a", "z", "b", false).is_err());
        assert!(replace("a", "", "b", false).is_err());
    }

    fn risk_of_write(ws: &Workspace, path: &str) -> Risk {
        ws.risk(&ws.plan("write_file", &json!({"path": path, "content": ""})).unwrap())
    }

    #[test]
    fn risks() {
        let (_dir, ws) = workspace();
        assert_eq!(risk_of_write(&ws, "new/file"), Risk::Edit);
        assert_eq!(risk_of_write(&ws, "new/../file"), Risk::Edit);
        assert!(matches!(risk_of_write(&ws, "new/../../file"), Risk::High(_)));
        assert!(matches!(risk_of_write(&ws, ".git/hooks/pre-commit"), Risk::High(_)));
        assert!(matches!(risk_of_write(&ws, "sub/.GIT/config"), Risk::High(_)));
        assert_eq!(risk_of_write(&ws, ".gitignore"), Risk::Edit);
        // A sibling directory that only shares the start of the name.
        assert!(matches!(risk_of_write(&ws, "../ws2/file"), Risk::High(_)));
        let command = ws.plan("run_command", &json!({"command": "ls"})).unwrap();
        assert!(matches!(ws.risk(&command), Risk::High(_)));
        assert!(ws.plan("run_command", &json!({"cmd": "ls"})).is_err());
        assert!(ws.plan("nope", &json!({})).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn links_do_not_escape() {
        let (dir, ws) = workspace();
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, ws.root.join("link")).unwrap();
        std::os::unix::fs::symlink(outside.join("missing"), ws.root.join("broken")).unwrap();
        assert!(matches!(risk_of_write(&ws, "link/new"), Risk::High(_)));
        assert!(matches!(risk_of_write(&ws, "link/../x"), Risk::High(_)));
        assert!(ws.plan("write_file", &json!({"path": "broken", "content": ""})).is_err());
    }
}
