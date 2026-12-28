//! Tasks run before debugging (`preLaunchTask`), as `DebugPreLaunch.swift`:
//! each step runs in the shell; a background step (a dev server) counts as
//! ready when its output matches `ready_pattern`, or right away without
//! one. Output streams to a callback; `cancel` stops everything started.

use std::collections::HashMap;
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};

use regex::Regex;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskStep {
    pub label: String,
    pub command: String,
    pub cwd: String,
    pub env: HashMap<String, String>,
    pub is_background: bool,
    pub ready_pattern: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    Failed { label: String, status: i32 },
    /// A background step ended before printing its ready pattern.
    Exited { label: String },
    InvalidPattern(String),
    Cancelled,
    Io(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Failed { label, status } => write!(f, "\"{label}\" failed with exit code {status}."),
            Failure::Exited { label } => write!(f, "\"{label}\" stopped before it was ready."),
            Failure::InvalidPattern(p) => write!(f, "Invalid endsPattern: {p}"),
            Failure::Cancelled => f.write_str("Cancelled."),
            Failure::Io(e) => f.write_str(e),
        }
    }
}

pub struct PreLaunch {
    env: HashMap<String, String>,
    output: Arc<dyn Fn(&str) + Send + Sync>,
    running: Arc<Mutex<(Vec<u32>, bool)>>,
}

impl PreLaunch {
    pub fn new(env: HashMap<String, String>, output: impl Fn(&str) + Send + Sync + 'static) -> Self {
        Self { env, output: Arc::new(output), running: Arc::default() }
    }

    /// Runs the steps in order; blocks until the last is done (or ready).
    pub fn run(&self, steps: &[TaskStep]) -> Result<(), Failure> {
        for step in steps {
            if self.running.lock().unwrap().1 {
                return Err(Failure::Cancelled);
            }
            self.run_step(step)?;
        }
        Ok(())
    }

    /// Stops every step still running (background servers too).
    pub fn cancel(&self) {
        let mut r = self.running.lock().unwrap();
        r.1 = true;
        for pid in r.0.drain(..) {
            crate::env::kill_tree(pid);
        }
    }

    fn run_step(&self, step: &TaskStep) -> Result<(), Failure> {
        let ready = match &step.ready_pattern {
            Some(p) => Some(Regex::new(p).map_err(|_| Failure::InvalidPattern(p.clone()))?),
            None => None,
        };
        (self.output)(&format!("> {}\n", step.label));
        let mut child = shell(&step.command)
            .env_clear()
            .envs(&self.env)
            .envs(&step.env)
            .current_dir(&step.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| Failure::Io(e.to_string()))?;
        {
            let mut r = self.running.lock().unwrap();
            r.0.push(child.id());
            if r.1 {
                crate::env::kill_tree(child.id());
            }
        }
        // Both streams feed one channel: ready check and output in order.
        let (tx, rx) = mpsc::channel::<String>();
        for stream in [child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>), child.stderr.take().map(|s| Box::new(s) as _)]
            .into_iter()
            .flatten()
        {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let mut stream = stream;
                let mut buf = [0u8; 8192];
                while let Ok(n) = stream.read(&mut buf) {
                    if n == 0 || tx.send(String::from_utf8_lossy(&buf[..n]).into_owned()).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);

        if step.is_background && ready.is_none() {
            self.forward_rest(rx);
            return Ok(());
        }
        let mut tail = String::new();
        for text in rx.iter() {
            (self.output)(&text);
            if let Some(re) = &ready {
                tail.push_str(&text);
                if tail.len() > 16_384 {
                    let cut = tail.len() - 8192;
                    let cut = (cut..tail.len()).find(|i| tail.is_char_boundary(*i)).unwrap_or(0);
                    tail.drain(..cut);
                }
                if re.is_match(&tail) {
                    self.forward_rest(rx);
                    self.reap_later(child);
                    return Ok(());
                }
            }
        }
        let status = wait(&mut child);
        if self.running.lock().unwrap().1 {
            return Err(Failure::Cancelled);
        }
        match status {
            Some(0) if step.is_background => Err(Failure::Exited { label: step.label.clone() }),
            Some(0) => Ok(()),
            code => Err(Failure::Failed { label: step.label.clone(), status: code.unwrap_or(-1) }),
        }
    }

    /// A ready background step keeps printing to the output.
    fn forward_rest(&self, rx: mpsc::Receiver<String>) {
        let output = self.output.clone();
        std::thread::spawn(move || {
            for text in rx {
                output(&text);
            }
        });
    }

    fn reap_later(&self, mut child: Child) {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

fn wait(child: &mut Child) -> Option<i32> {
    child.wait().ok().and_then(|s| s.code())
}

fn shell(command: &str) -> Command {
    if cfg!(windows) {
        let mut c = Command::new("cmd");
        crate::env::no_console_window(&mut c);
        c.args(["/C", command]);
        c
    } else {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", command]);
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(command: &str, background: bool, ready: Option<&str>) -> TaskStep {
        TaskStep {
            label: command.into(),
            command: command.into(),
            cwd: std::env::temp_dir().to_string_lossy().into_owned(),
            env: HashMap::new(),
            is_background: background,
            ready_pattern: ready.map(str::to_owned),
        }
    }

    #[test]
    fn runs_steps_and_waits_for_ready() {
        let log = Arc::new(Mutex::new(String::new()));
        let sink = log.clone();
        let pre = PreLaunch::new(crate::env::load(), move |t| sink.lock().unwrap().push_str(t));
        pre.run(&[step("echo built", false, None)]).unwrap();
        assert!(log.lock().unwrap().contains("built"));

        assert!(matches!(pre.run(&[step("exit 3", false, None)]), Err(Failure::Failed { status: 3, .. })));
        assert!(matches!(pre.run(&[step("echo x", false, Some("("))]), Err(Failure::InvalidPattern(_))));

        // A server that says it's ready, then keeps running.
        let server = if cfg!(windows) { "echo listening & ping -n 30 127.0.0.1 >NUL" } else { "echo listening; sleep 30" };
        let started = std::time::Instant::now();
        pre.run(&[step(server, true, Some("listen"))]).unwrap();
        assert!(started.elapsed().as_secs() < 10, "returned when ready, not when it ended");
        assert!(matches!(pre.run(&[step("echo bye", true, Some("never"))]), Err(Failure::Exited { .. })));
        pre.cancel();
    }
}
