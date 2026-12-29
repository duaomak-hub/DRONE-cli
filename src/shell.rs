//! Runs commands, with a time limit and without leaving processes behind.

use std::collections::VecDeque;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};

/// The shell for commands, and how the model should think of it.
#[derive(Clone, Debug)]
pub struct Shell {
    pub name: String,
}

impl Shell {
    pub fn new(configured: Option<&str>) -> Result<Self> {
        let default = if cfg!(windows) { "powershell" } else { "sh" };
        let name = configured.unwrap_or(default);
        if !["sh", "bash", "zsh", "powershell", "pwsh", "cmd"].contains(&name) {
            bail!("unknown shell '{name}'; use sh, bash, zsh, powershell, pwsh or cmd");
        }
        Ok(Self { name: name.into() })
    }

    fn command(&self, script: &str) -> Command {
        let mut command = Command::new(&self.name);
        match self.name.as_str() {
            "powershell" | "pwsh" => {
                // Without this, output is in the legacy code page and the exit code gets lost.
                let script = format!(
                    "[Console]::OutputEncoding=[Text.Encoding]::UTF8;$global:LASTEXITCODE=0\n{script}\nif(-not $?){{if($LASTEXITCODE){{exit $LASTEXITCODE}};exit 1}};exit $LASTEXITCODE"
                );
                command.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", &script]);
            }
            "cmd" => {
                // cmd has its own quoting rules, so it must get the text as it is.
                #[cfg(windows)]
                command.args(["/D", "/S", "/C"]).raw_arg(format!("\"{script}\""));
                #[cfg(not(windows))]
                command.args(["/D", "/S", "/C", script]);
            }
            _ => {
                command.args(["-c", script]);
            }
        }
        command
    }

    pub async fn run(&self, script: &str, dir: &Path, limit: Duration) -> Result<(String, bool)> {
        let mut command = self.command(script);
        command.current_dir(dir).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        // Colour codes only cost tokens.
        command.env("NO_COLOR", "1").env("TERM", "dumb").kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command.spawn().with_context(|| format!("could not start {}", self.name))?;

        let output = Arc::new(Mutex::new(Output::default()));
        let readers = [
            tokio::spawn(collect(child.stdout.take(), output.clone())),
            tokio::spawn(collect(child.stderr.take(), output.clone())),
        ];
        // Also runs if this future is dropped because the user pressed Ctrl+C.
        let mut tree = Tree::of(&child);
        let status = tokio::time::timeout(limit, child.wait()).await;
        if status.is_ok() {
            tree.pid = None;
        }
        drop(tree);
        // A background process can hold the pipes open, so don't wait for their end.
        for reader in readers {
            let abort = reader.abort_handle();
            if tokio::time::timeout(Duration::from_millis(500), reader).await.is_err() {
                abort.abort();
            }
        }
        let text = output.lock().unwrap().text();
        Ok(match status {
            Ok(status) => {
                let status = status?;
                let end = match status.code() {
                    Some(code) => format!("exit code {code}"),
                    None => "ended by a signal".into(),
                };
                (format!("{}\n[{end}]", text.trim_end()).trim_start().into(), status.success())
            }
            Err(_) => (format!("{}\n[stopped after {} seconds]", text.trim_end(), limit.as_secs()), false),
        })
    }
}

/// Kills a command and everything that it started when dropped.
struct Tree {
    pid: Option<u32>,
}

impl Tree {
    fn of(child: &Child) -> Self {
        Self { pid: child.id() }
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let Some(pid) = self.pid else { return };
        #[cfg(unix)]
        if let Ok(pid) = i32::try_from(pid) {
            // SAFETY: kill has no memory effects. The child leads its own group and has not been
            // waited for, so the number still belongs to it.
            unsafe { libc::kill(-pid, libc::SIGKILL) };
        }
        #[cfg(windows)]
        {
            let _ = std::process::Command::new("taskkill")
                .args(["/F", "/T", "/PID", &pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

async fn collect(stream: Option<impl AsyncRead + Unpin>, output: Arc<Mutex<Output>>) {
    let Some(mut stream) = stream else { return };
    let mut buffer = [0; 8192];
    while let Ok(n @ 1..) = stream.read(&mut buffer).await {
        output.lock().unwrap().push(&buffer[..n]);
    }
}

/// Keeps the start and the end of the output, so that endless output can not fill the memory.
#[derive(Default)]
struct Output {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    dropped: usize,
}

impl Output {
    const HALF: usize = 15_000;

    fn push(&mut self, bytes: &[u8]) {
        let room = (Self::HALF - self.head.len()).min(bytes.len());
        self.head.extend(&bytes[..room]);
        self.tail.extend(&bytes[room..]);
        let excess = self.tail.len().saturating_sub(Self::HALF);
        self.tail.drain(..excess);
        self.dropped += excess;
    }

    fn text(&self) -> String {
        let mut bytes = self.head.clone();
        if self.dropped > 0 {
            bytes.extend(format!("\n[… {} bytes left out …]\n", self.dropped).bytes());
        }
        bytes.extend(&self.tail);
        String::from_utf8_lossy(&bytes).replace("\r\n", "\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_keeps_both_ends() {
        let mut output = Output::default();
        output.push(&vec![b'a'; 20_000]);
        output.push(&vec![b'b'; 20_000]);
        let text = output.text();
        assert!(text.starts_with('a') && text.ends_with('b') && text.contains("10000 bytes left out"));
    }

    fn shell() -> Shell {
        // cmd exists on every Windows, Wine included.
        Shell::new(cfg!(windows).then_some("cmd")).unwrap()
    }

    #[tokio::test]
    async fn reports_output_and_exit_code() {
        let dir = std::env::temp_dir();
        let (text, ok) = shell().run("echo \"a b\"&& exit 3", &dir, Duration::from_secs(20)).await.unwrap();
        assert!(!ok);
        assert!(text.contains("a b") && text.ends_with("[exit code 3]"), "{text}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn time_limit_kills_the_whole_tree() {
        let dir = tempfile::tempdir().unwrap();
        let script = "(sleep 2; touch survived) & sleep 60";
        let started = std::time::Instant::now();
        let (text, ok) = shell().run(script, dir.path(), Duration::from_millis(300)).await.unwrap();
        assert!(!ok && text.contains("stopped after"));
        assert!(started.elapsed() < Duration::from_secs(2));
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert!(!dir.path().join("survived").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn background_process_does_not_block() {
        let started = std::time::Instant::now();
        let (text, ok) =
            shell().run("sleep 5 & echo hi", &std::env::temp_dir(), Duration::from_secs(20)).await.unwrap();
        assert!(ok && text.starts_with("hi"));
        assert!(started.elapsed() < Duration::from_secs(4));
    }
}
