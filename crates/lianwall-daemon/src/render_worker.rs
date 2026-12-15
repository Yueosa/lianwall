//! Private point-to-point protocol between the manager and one renderer.
use crate::native::{NativeEngine, Options};
use lianwall_core::socket::NativeRuntime;
use serde::{Deserialize, Serialize};
use std::{
    io::{BufRead, Write},
    path::PathBuf,
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout},
};

const WORKER_ARG: &str = "--internal-render-worker";

#[derive(Serialize, Deserialize)]
enum Command {
    Status,
    Show(PathBuf),
}

pub(crate) struct RenderWorker {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    pending: bool,
}

impl RenderWorker {
    pub fn start(output: &str) -> anyhow::Result<Self> {
        let mut child = tokio::process::Command::new(std::env::current_exe()?)
            .args([WORKER_ARG, output])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        Ok(Self {
            input: child.stdin.take().expect("piped input"),
            output: BufReader::new(child.stdout.take().expect("piped output")),
            child,
            pending: false,
        })
    }

    pub fn usable(&mut self) -> bool {
        !self.pending && matches!(self.child.try_wait(), Ok(None))
    }

    pub async fn show(&mut self, path: PathBuf) -> anyhow::Result<NativeRuntime> {
        self.exchange(Command::Show(path)).await
    }

    pub async fn status(&mut self) -> anyhow::Result<NativeRuntime> {
        self.exchange(Command::Status).await
    }

    async fn exchange(&mut self, command: Command) -> anyhow::Result<NativeRuntime> {
        anyhow::ensure!(self.usable(), "Output renderer exited or lost its reply");
        let mut bytes = serde_json::to_vec(&command)?;
        bytes.push(b'\n');
        self.pending = true;
        let reply = tokio::time::timeout(Duration::from_secs(9), async {
            self.input.write_all(&bytes).await?;
            let mut line = String::new();
            anyhow::ensure!(
                self.output.read_line(&mut line).await? > 0,
                "Output renderer exited"
            );
            Ok::<Result<NativeRuntime, String>, anyhow::Error>(serde_json::from_str(&line)?)
        })
        .await??;
        self.pending = false;
        reply.map_err(anyhow::Error::msg)
    }

    pub async fn shutdown(self) {
        let Self {
            mut child, input, ..
        } = self;
        drop(input);
        if tokio::time::timeout(Duration::from_secs(1), child.wait())
            .await
            .is_err()
        {
            let _ = child.kill().await;
        }
    }
}

pub async fn run_if_requested() -> anyhow::Result<bool> {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some(WORKER_ARG) {
        return Ok(false);
    }
    let output = args
        .next()
        .ok_or_else(|| anyhow::anyhow!("Missing renderer output"))?;
    let mut engine = NativeEngine::new()?;
    for line in std::io::stdin().lock().lines() {
        let reply = match serde_json::from_str::<Command>(&line?)? {
            Command::Status => Ok(engine.runtime()),
            Command::Show(path) => {
                if !engine.is_alive() {
                    engine.shutdown().await;
                    engine = NativeEngine::new()?;
                }
                let result = if lianwall_core::wallpaper::is_video_path(&path) {
                    engine.show_video_with_decode(&path, &output, 0, 2).await
                } else {
                    engine
                        .show(
                            &path,
                            &output,
                            Options {
                                fit: 0,
                                duration_ms: 0,
                                fps: 60,
                            },
                        )
                        .await
                };
                result
                    .map(|_| engine.runtime())
                    .map_err(|error| error.to_string())
            }
        };
        let mut stdout = std::io::stdout().lock();
        serde_json::to_writer(&mut stdout, &reply)?;
        stdout.write_all(b"\n")?;
        stdout.flush()?;
    }
    engine.shutdown().await;
    Ok(true)
}
