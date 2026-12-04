//! Bounded line-by-line reading of a search subprocess's stdout.
//!
//! Search backends (`rg`, `grep`, `fd`) can emit far more output than a tool
//! result keeps. Reading their stdout line by line and killing the child once
//! the caller has enough keeps the tool's memory bounded by what it keeps,
//! not by what the child writes.

use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};

/// Leading stderr bytes kept for error messages; the rest is drained.
const STDERR_KEEP_BYTES: usize = 4096;

/// Variables copied into the child's otherwise empty environment.
const SAFE_ENV_KEYS: [&str; 5] = ["PATH", "HOME", "LANG", "LC_ALL", "LC_CTYPE"];

#[derive(Debug)]
pub(crate) enum ProcessEnd {
    /// `on_line` returned false; the child was killed and reaped.
    Stopped,
    /// stdout reached EOF and the child exited.
    Exited { code: Option<i32>, stderr: String },
}

#[derive(Debug)]
pub(crate) enum ProcessError {
    Spawn(std::io::Error),
    Read(std::io::Error),
    TimedOut,
}

/// Run `cmd`, passing each stdout line (without `\n` / `\r\n`) to `on_line`
/// until it returns false, stdout ends, or `timeout` elapses. The child is
/// killed on early stop, on timeout, and if this future is dropped.
pub(crate) async fn run_line_process(
    mut cmd: std::process::Command,
    timeout: Duration,
    mut on_line: impl FnMut(&str) -> bool,
) -> Result<ProcessEnd, ProcessError> {
    // Security: clear environment, keep only safe variables
    cmd.env_clear();
    for key in SAFE_ENV_KEYS {
        if let Ok(val) = std::env::var(key) {
            cmd.env(key, val);
        }
    }
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());

    let mut child = tokio::process::Command::from(cmd)
        .kill_on_drop(true)
        .spawn()
        .map_err(ProcessError::Spawn)?;

    let stdout = child.stdout.take().expect("stdout is piped before spawn");
    let mut stderr = child.stderr.take().expect("stderr is piped before spawn");

    let mut stderr_task = zeroclaw_spawn::spawn!(async move {
        let mut kept = Vec::new();
        let mut chunk = vec![0u8; 8192];
        loop {
            match stderr.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let room = STDERR_KEEP_BYTES.saturating_sub(kept.len());
                    kept.extend_from_slice(&chunk[..n.min(room)]);
                }
            }
        }
        String::from_utf8_lossy(&kept).into_owned()
    });

    let mut reader = BufReader::new(stdout);
    let run = async {
        let mut buf = Vec::new();
        loop {
            buf.clear();
            let n = reader
                .read_until(b'\n', &mut buf)
                .await
                .map_err(ProcessError::Read)?;
            if n == 0 {
                break;
            }
            if buf.last() == Some(&b'\n') {
                buf.pop();
                if buf.last() == Some(&b'\r') {
                    buf.pop();
                }
            }
            if !on_line(&String::from_utf8_lossy(&buf)) {
                return Ok(ProcessEnd::Stopped);
            }
        }
        let status = child.wait().await.map_err(ProcessError::Read)?;
        let stderr = (&mut stderr_task).await.unwrap_or_default();
        Ok(ProcessEnd::Exited {
            code: status.code(),
            stderr,
        })
    };

    let result = match tokio::time::timeout(timeout, run).await {
        Ok(Ok(end @ ProcessEnd::Exited { .. })) => return Ok(end),
        Ok(other) => other,
        Err(_) => Err(ProcessError::TimedOut),
    };
    // Early stop, read error, or timeout: the child may still be running.
    let _ = child.start_kill();
    let _ = child.wait().await;
    stderr_task.abort();
    result
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::Instant;

    fn command(program: &str, args: &[&str]) -> std::process::Command {
        let mut cmd = std::process::Command::new(program);
        cmd.args(args);
        cmd
    }

    #[tokio::test]
    async fn run_line_process_stops_and_kills_on_false() {
        let mut seen = Vec::new();
        let end = run_line_process(command("yes", &["line"]), Duration::from_secs(5), |line| {
            seen.push(line.to_string());
            seen.len() < 5
        })
        .await
        .unwrap();
        assert!(matches!(end, ProcessEnd::Stopped), "got {end:?}");
        assert_eq!(seen, vec!["line"; 5]);
    }

    #[tokio::test]
    async fn run_line_process_times_out() {
        let started = Instant::now();
        let result = run_line_process(command("sleep", &["5"]), Duration::from_millis(200), |_| {
            true
        })
        .await;
        assert!(
            matches!(result, Err(ProcessError::TimedOut)),
            "got {result:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn run_line_process_reports_exit_code_and_stderr() {
        let mut seen = Vec::new();
        let end = run_line_process(
            command("sh", &["-c", "echo out; echo err >&2; exit 2"]),
            Duration::from_secs(5),
            |line| {
                seen.push(line.to_string());
                true
            },
        )
        .await
        .unwrap();
        assert_eq!(seen, vec!["out"]);
        match end {
            ProcessEnd::Exited { code, stderr } => {
                assert_eq!(code, Some(2));
                assert!(stderr.contains("err"), "stderr: {stderr}");
            }
            other => panic!("expected Exited, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn run_line_process_strips_crlf() {
        let mut seen = Vec::new();
        run_line_process(
            command("printf", &["a\\r\\nb\\n"]),
            Duration::from_secs(5),
            |line| {
                seen.push(line.to_string());
                true
            },
        )
        .await
        .unwrap();
        assert_eq!(seen, vec!["a", "b"]);
    }
}
