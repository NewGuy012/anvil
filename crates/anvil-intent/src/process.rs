use std::ffi::OsStr;
use std::io::{ErrorKind, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::error::{IntentError, Result};

/// Default per-stream cap (2 MiB) when capturing child stdout/stderr.
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 2 * 1024 * 1024;

/// Configuration for [`run_command_bounded`].
pub struct ProcessRequest<'a> {
    pub program: &'a str,
    pub args: &'a [String],
    pub cwd: &'a Path,
    pub envs: &'a [(&'a str, &'a OsStr)],
    pub stdin: Option<&'a [u8]>,
    pub timeout: Duration,
    pub max_output_bytes: usize,
}

/// Captured bounded output and exit status from [`run_command_bounded`].
#[derive(Debug, Clone)]
pub struct ProcessOutput {
    pub exit_code: Option<i32>,
    pub success: bool,
    pub timed_out: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

/// Runs a subprocess with optional stdin payload, timeout, and per-stream byte caps.
///
/// Retains up to `max_output_bytes` per stream while draining any remaining bytes so
/// verbose children cannot block on full pipes, and joins all I/O threads on timeout.
pub fn run_command_bounded(req: ProcessRequest<'_>) -> Result<ProcessOutput> {
    if req.program.trim().is_empty()
        || req.program.contains('\0')
        || req.args.iter().any(|a| a.contains('\0'))
    {
        return Err(IntentError::InvalidInput(
            "process command contains empty program or NUL byte".to_string(),
        ));
    }

    let mut cmd = Command::new(req.program);
    cmd.args(req.args)
        .current_dir(req.cwd)
        .stdin(if req.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for &(k, v) in req.envs {
        cmd.env(k, v);
    }

    let mut child = cmd.spawn()?;
    let in_handle: Option<JoinHandle<std::io::Result<()>>> =
        match (req.stdin, child.stdin.take()) {
            (Some(bytes), Some(mut pipe)) => {
                let payload = bytes.to_vec();
                Some(std::thread::spawn(move || {
                    let res = pipe.write_all(&payload);
                    drop(pipe);
                    match res {
                        Err(e) if e.kind() == ErrorKind::BrokenPipe => Ok(()),
                        other => other,
                    }
                }))
            }
            _ => None,
        };

    let limit = req.max_output_bytes;
    let out_pipe = child.stdout.take();
    let err_pipe = child.stderr.take();
    let out_handle = std::thread::spawn(move || read_bounded_stream(out_pipe, limit));
    let err_handle = std::thread::spawn(move || read_bounded_stream(err_pipe, limit));

    let deadline = Instant::now() + req.timeout;
    let mut timed_out = false;
    let mut wait_err: Option<std::io::Error> = None;
    let mut status = None;

    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                status = Some(st);
                break;
            }
            Ok(None) => {}
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                wait_err = Some(e);
                break;
            }
        }
        if Instant::now() >= deadline {
            timed_out = true;
            let _ = child.kill();
            status = child.wait().ok();
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    let in_res = in_handle.and_then(|h| h.join().ok());
    let (stdout, stdout_truncated) = out_handle.join().unwrap_or_default();
    let (stderr, stderr_truncated) = err_handle.join().unwrap_or_default();

    if let Some(err) = wait_err {
        return Err(IntentError::Io(err));
    }
    if !timed_out
        && let Some(Err(err)) = in_res
    {
        return Err(IntentError::Io(err));
    }

    Ok(ProcessOutput {
        exit_code: status.and_then(|s| s.code()),
        success: !timed_out && status.is_some_and(|s| s.success()),
        timed_out,
        stdout,
        stderr,
        stdout_truncated,
        stderr_truncated,
    })
}

fn read_bounded_stream<R: Read>(pipe: Option<R>, max_bytes: usize) -> (Vec<u8>, bool) {
    let Some(mut reader) = pipe else {
        return (Vec::new(), false);
    };
    let mut kept = Vec::new();
    let mut truncated = false;
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if kept.len() < max_bytes {
                    let take = n.min(max_bytes - kept.len());
                    kept.extend_from_slice(&buf[..take]);
                    if take < n {
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
        }
    }
    (kept, truncated)
}
