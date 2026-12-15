//! Private point-to-point protocol between the manager and one renderer.
use crate::native::{NativeEngine, Options};
use lianwall_core::{
    config::{Config, ImageFit, ImageTransition, VideoDecode, VideoTransition, WallMode},
    socket::NativeRuntime,
};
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

fn default_fps() -> i32 {
    60
}

fn default_decode() -> i32 {
    2
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RenderOptions {
    #[serde(default)]
    pub fit: i32,
    #[serde(default)]
    pub duration_ms: i32,
    #[serde(default = "default_fps")]
    pub fps: i32,
    #[serde(default = "default_decode")]
    pub decode: i32,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            fit: 0,
            duration_ms: 0,
            fps: default_fps(),
            decode: default_decode(),
        }
    }
}

impl RenderOptions {
    pub fn from_config(config: &Config, output: &str, mode: WallMode) -> Self {
        let override_cfg = config.multi_output.outputs.get(output);
        match mode {
            WallMode::Video => {
                let fit = override_cfg
                    .and_then(|o| o.fit)
                    .unwrap_or(config.video_engine.fit);
                let decode = override_cfg
                    .and_then(|o| o.decode)
                    .unwrap_or(config.video_engine.decode);
                let duration_ms = if config.video_engine.transition == VideoTransition::None {
                    0
                } else {
                    config.video_engine.transition_ms.min(2000) as i32
                };
                Self {
                    fit: i32::from(fit == ImageFit::Fit),
                    duration_ms,
                    fps: config.video_engine.transition_fps.clamp(1, 120) as i32,
                    decode: match decode {
                        VideoDecode::Software => 0,
                        VideoDecode::Vulkan => 1,
                        VideoDecode::Auto => 2,
                    },
                }
            }
            WallMode::Image => {
                let fit = override_cfg
                    .and_then(|o| o.fit)
                    .unwrap_or(config.image_engine.fit);
                let duration_ms = if config.image_engine.transition == ImageTransition::None {
                    0
                } else {
                    config.image_engine.transition_ms.min(2000) as i32
                };
                Self {
                    fit: i32::from(fit == ImageFit::Fit),
                    duration_ms,
                    fps: config.image_engine.transition_fps.clamp(1, 120) as i32,
                    decode: 0,
                }
            }
        }
    }

    pub fn as_native(self) -> Options {
        Options {
            fit: self.fit,
            duration_ms: self.duration_ms,
            fps: self.fps,
        }
    }
}

#[derive(Serialize, Deserialize)]
enum Command {
    Status,
    Hide,
    Show {
        path: PathBuf,
        #[serde(default)]
        options: RenderOptions,
    },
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

    pub async fn show(
        &mut self,
        path: PathBuf,
        options: RenderOptions,
    ) -> anyhow::Result<NativeRuntime> {
        self.exchange(Command::Show { path, options }).await
    }

    #[allow(dead_code)]
    pub async fn hide(&mut self) -> anyhow::Result<NativeRuntime> {
        self.exchange(Command::Hide).await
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
            Command::Hide => engine
                .hide()
                .await
                .map(|_| engine.runtime())
                .map_err(|error| error.to_string()),
            Command::Show { path, options } => {
                if !engine.is_alive() {
                    engine.shutdown().await;
                    engine = NativeEngine::new()?;
                }
                let result = if lianwall_core::wallpaper::is_video_path(&path) {
                    engine
                        .show_video_with_options(
                            &path,
                            &output,
                            options.as_native(),
                            options.decode,
                        )
                        .await
                } else {
                    engine.show(&path, &output, options.as_native()).await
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

#[cfg(test)]
mod tests {
    use super::*;
    use lianwall_core::config::{DEFAULT_CONFIG_TOML, OutputConfig};

    #[test]
    fn render_options_propagate_engine_and_per_output_settings() {
        let mut config: Config = toml::from_str(DEFAULT_CONFIG_TOML).unwrap();
        config.video_engine.fit = ImageFit::Fit;
        config.video_engine.decode = VideoDecode::Vulkan;
        config.video_engine.transition = VideoTransition::Fade;
        config.video_engine.transition_ms = 650;
        config.video_engine.transition_fps = 45;

        config.image_engine.fit = ImageFit::Crop;
        config.image_engine.transition = ImageTransition::None;
        config.image_engine.transition_ms = 500;
        config.image_engine.transition_fps = 30;

        let video = RenderOptions::from_config(&config, "DP-1", WallMode::Video);
        assert_eq!(
            video,
            RenderOptions {
                fit: 1,
                duration_ms: 650,
                fps: 45,
                decode: 1,
            }
        );

        let image = RenderOptions::from_config(&config, "DP-1", WallMode::Image);
        assert_eq!(
            image,
            RenderOptions {
                fit: 0,
                duration_ms: 0,
                fps: 30,
                decode: 0,
            }
        );

        config.multi_output.outputs.insert(
            "HDMI-A-1".into(),
            OutputConfig {
                mode: Some(WallMode::Video),
                interval_secs: None,
                fit: Some(ImageFit::Crop),
                decode: Some(VideoDecode::Software),
            },
        );
        let overridden = RenderOptions::from_config(&config, "HDMI-A-1", WallMode::Video);
        assert_eq!(overridden.fit, 0);
        assert_eq!(overridden.decode, 0);
        assert_eq!(overridden.duration_ms, 650);
    }
}
