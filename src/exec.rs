//! Commands and file writes the model asks for (after the user allows them).
//! They run on a worker thread; the report goes back to the model as text.

use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use crate::actions::{checked_path, PcAction};

/// A command is killed after this long.
pub const TIMEOUT: Duration = Duration::from_secs(120);
/// Output beyond this many characters keeps only its head and tail.
pub const MAX_OUTPUT: usize = 4000;

fn home() -> String {
    std::env::var("HOME").unwrap_or_else(|_| "/tmp".into())
}

/// `s` cut to about `max` characters, keeping the start and the end.
pub fn truncate(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_owned();
    }
    let half = max / 2;
    let head: String = s.chars().take(half).collect();
    let tail: String = s.chars().skip(n - half).collect();
    format!("{head}\n… ({} characters cut) …\n{tail}", n - 2 * half)
}

/// Run a `Run` or `WriteFile` action; returns the report for the model.
pub fn run(action: &PcAction, cancel: &AtomicBool) -> String {
    match action {
        PcAction::Run { cmd, cwd, .. } => run_command(cmd, cwd.as_deref(), cancel, TIMEOUT),
        PcAction::WriteFile { path, content, .. } => match write_file(path, content) {
            Ok(p) => format!("Wrote {p} ({} bytes)", content.len()),
            Err(e) => format!("Writing {path} failed: {e}"),
        },
        other => format!("{} cannot run as a command", other.describe()),
    }
}

fn write_file(path: &str, content: &str) -> Result<String, String> {
    let path = checked_path(path, &home())?;
    if let Some(dir) = std::path::Path::new(&path).parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::write(&path, content).map_err(|e| e.to_string())?;
    Ok(path)
}

/// `sh -c cmd` with stdout and stderr captured; killed (with its process
/// group) when `cancel` is set or after `timeout`.
pub fn run_command(cmd: &str, cwd: Option<&str>, cancel: &AtomicBool, timeout: Duration) -> String {
    let home = home();
    let dir = match cwd {
        Some("~") => home.clone(),
        Some(c) => c.strip_prefix("~/").map_or_else(|| c.to_owned(), |rest| format!("{home}/{rest}")),
        None => home,
    };
    let child = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(&dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return format!("Ran: {cmd}\nexit -1\ncould not start it in {dir}: {e}"),
    };
    let (tx, rx) = channel();
    for (i, pipe) in [child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>), child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>)]
        .into_iter()
        .enumerate()
    {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = pipe {
                // A read error just ends the output early.
                let _ = p.read_to_end(&mut buf);
            }
            let _ = tx.send((i, buf));
        });
    }
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code().map_or_else(|| "killed".to_owned(), |c| c.to_string()),
            Ok(None) => {}
            Err(e) => break format!("unknown ({e})"),
        }
        let why = if cancel.load(Ordering::Relaxed) {
            Some("stopped by the user")
        } else if start.elapsed() > timeout {
            Some("timed out")
        } else {
            None
        };
        if let Some(why) = why {
            // The whole group, so a pipeline's children die too.
            let _ = Command::new("kill").args(["-KILL", "--", &format!("-{}", child.id())]).status();
            let _ = child.kill();
            let _ = child.wait();
            break format!("killed ({why} after {} s)", start.elapsed().as_secs());
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let mut parts = [Vec::new(), Vec::new()];
    for _ in 0..2 {
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok((i, buf)) => parts[i] = buf,
            Err(_) => break,
        }
    }
    let mut out = String::from_utf8_lossy(&parts[0]).into_owned();
    let err = String::from_utf8_lossy(&parts[1]);
    if !err.trim().is_empty() {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&err);
    }
    format!("Ran: {cmd}\nexit {status}\n{}", truncate(out.trim_end(), MAX_OUTPUT))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_reports_exit_and_both_streams() {
        let r = run_command("echo hi; echo oops >&2; exit 3", Some("/tmp"), &AtomicBool::new(false), TIMEOUT);
        assert_eq!(r, "Ran: echo hi; echo oops >&2; exit 3\nexit 3\nhi\noops");
        let r = run_command("pwd", Some("/tmp"), &AtomicBool::new(false), TIMEOUT);
        assert!(r.ends_with("\n/tmp"), "{r}");
    }

    #[test]
    fn a_cancelled_or_slow_command_is_killed() {
        let t = Instant::now();
        let r = run_command("sleep 30", Some("/tmp"), &AtomicBool::new(true), TIMEOUT);
        assert!(r.contains("killed (stopped by the user"), "{r}");
        let r = run_command("sleep 30 | cat", Some("/tmp"), &AtomicBool::new(false), Duration::from_millis(200));
        assert!(r.contains("timed out"), "{r}");
        assert!(t.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn long_output_keeps_head_and_tail() {
        let s: String = (0..10_000).map(|i| char::from(b'a' + (i % 26) as u8)).collect();
        let t = truncate(&s, 100);
        assert!(t.starts_with(&s[..50]) && t.ends_with(&s[s.len() - 50..]) && t.contains("characters cut"));
        assert_eq!(truncate("short", 100), "short");
    }

    #[test]
    fn files_are_written_under_tmp_with_parents() {
        let dir = format!("/tmp/weaver-exec-test-{}", std::process::id());
        let path = format!("{dir}/a/b.txt");
        let r = run(&PcAction::WriteFile { path: path.clone(), content: "hey".into(), why: None }, &AtomicBool::new(false));
        assert_eq!(r, format!("Wrote {path} (3 bytes)"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "hey");
        std::fs::remove_dir_all(dir).unwrap();
        assert!(run(&PcAction::WriteFile { path: "/etc/x".into(), content: String::new(), why: None }, &AtomicBool::new(false)).contains("failed"));
    }
}
