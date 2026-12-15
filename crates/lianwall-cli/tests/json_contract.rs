//! Actual CLI subprocesses, isolated configuration and Unix-socket fixtures.
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

struct Fixture {
    directory: tempfile::TempDir,
    socket: std::path::PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("daemon.sock");
        let mut config: lianwall_core::config::Config =
            toml::from_str(lianwall_core::config::DEFAULT_CONFIG_TOML).unwrap();
        config.daemon.socket_path = socket.clone();
        lianwall_core::config::update(lianwall_core::config::ConfigUpdateInput {
            path: Some(directory.path().join("lianwall/config.toml")),
            config,
        })
        .unwrap();
        Self { directory, socket }
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_lianwall"));
        command
            .args(args)
            .env("XDG_CONFIG_HOME", self.directory.path());
        command
    }
    fn output(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }
    fn json(&self, args: &[&str]) -> Value {
        let output = self.output(args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(
            output.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }
    fn listener(&self) -> UnixListener {
        let listener = UnixListener::bind(&self.socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        listener
    }
}
fn accept(listener: &UnixListener) -> (BufReader<UnixStream>, UnixStream) {
    let start = Instant::now();
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                return (BufReader::new(stream.try_clone().unwrap()), stream);
            }
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock
                    && start.elapsed() < Duration::from_secs(3) =>
            {
                std::thread::sleep(Duration::from_millis(5))
            }
            Err(error) => panic!("fixture accept failed: {error}"),
        }
    }
}
fn request(reader: &mut BufReader<UnixStream>) -> Value {
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}
fn send(writer: &mut UnixStream, value: Value) {
    writeln!(writer, "{value}").unwrap();
}
fn status() -> Value {
    let mut value = json!({"mode":"Video", "current":null, "current_filename":null,
        "engine":"none", "total_wallpapers":0, "locked_count":0, "available_count":0,
        "scanned_count":0, "vram_used_mb":0, "vram_total_mb":0, "vram_degraded":false,
        "uptime_secs":0, "protocol_version":3, "next_time_point":null, "time_points_count":0,
        "next_switch_secs":null});
    value["vram_override"] = Value::Null;
    value
}

#[test]
fn offline_config_preserves_types_and_rejects_invalid_edits() {
    let fixture = Fixture::new();
    let output = fixture.json(&["--json", "config", "set", "video_engine.interval", "123"]);
    assert_eq!(output["new_value"], 123);
    assert!(output["old_value"].is_number());
    assert_eq!(
        fixture.json(&["--json", "config", "get", "video_engine.interval"])["value"],
        123
    );
    fixture.json(&["--json", "config", "set", "video_engine.display", "123"]);
    assert_eq!(
        fixture.json(&["--json", "config", "get", "video_engine.display"])["value"],
        "123"
    );
    fixture.json(&[
        "--json",
        "config",
        "set",
        "video_engine.mpv_args",
        "[\"a b\",\"中文\"]",
    ]);
    assert_eq!(
        fixture.json(&["--json", "config", "get", "video_engine.mpv_args"])["value"],
        json!(["a b", "中文"])
    );
    let invalid = fixture.output(&["--json", "config", "set", "video_engine.interval", "1"]);
    assert!(!invalid.status.success());
    assert!(invalid.stderr.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&invalid.stdout).unwrap()["success"],
        false
    );
    assert_eq!(
        fixture.json(&["--json", "config", "get", "video_engine.interval"])["value"],
        123
    );
    fixture.json(&["--json", "config", "set", "vram.backend", "custom"]);
    assert_eq!(
        fixture.json(&["--json", "config", "get", "vram.backend"])["value"],
        "custom"
    );
}

#[test]
fn json_errors_and_invalid_arguments_use_stdout() {
    let fixture = Fixture::new();
    for args in [
        vec!["--json", "next"],
        vec!["--json", "subscribe", "invalid"],
        vec!["--json", "--bad-argument"],
        vec!["--json"],
        vec!["--json", "start", "--foreground"],
    ] {
        let output = fixture.output(&args);
        assert!(!output.status.success(), "{args:?}");
        assert!(
            output.stderr.is_empty(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap()["success"],
            false
        );
    }
}

#[test]
fn subscription_is_ndjson_and_survives_idle_then_reports_eof() {
    let fixture = Fixture::new();
    let listener = fixture.listener();
    let server = std::thread::spawn(move || {
        let (mut reader, mut writer) = accept(&listener);
        let subscribe = request(&mut reader);
        send(
            &mut writer,
            json!({"id":subscribe["id"],"type":"Subscribed","payload":{"session_id":"test","subscribed_events":["error"]}}),
        );
        send(
            &mut writer,
            json!({"id":0,"type":"Status","payload":status()}),
        );
        std::thread::sleep(Duration::from_secs(11));
        send(
            &mut writer,
            json!({"id":0,"type":"Event","payload":{"event":"Error","data":{"code":"internal_error","message":"中文 \"quoted\"","recoverable":true}}}),
        );
    });
    let start = Instant::now();
    let output = fixture.output(&["--json", "subscribe", "error"]);
    server.join().unwrap();
    assert!(start.elapsed() >= Duration::from_secs(11));
    assert!(!output.status.success());
    assert!(output.stderr.is_empty());
    let frames: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(frames.len(), 4);
    assert_eq!(frames[0]["type"], "Subscribed");
    assert_eq!(frames[1]["type"], "Status");
    assert_eq!(frames[2]["payload"]["data"]["message"], "中文 \"quoted\"");
    assert_eq!(frames[3]["success"], false);
}

#[test]
fn rescan_keeps_events_received_before_acknowledgment() {
    let fixture = Fixture::new();
    let listener = fixture.listener();
    let server = std::thread::spawn(move || {
        let (mut reader, mut writer) = accept(&listener);
        let subscribe = request(&mut reader);
        send(
            &mut writer,
            json!({"id":subscribe["id"],"type":"Subscribed","payload":{"session_id":"test","subscribed_events":["space_updated"]}}),
        );
        let rescan = request(&mut reader);
        for mode in ["Video", "Image"] {
            send(
                &mut writer,
                json!({"id":0,"type":"Event","payload":{"event":"SpaceUpdated","data":{"mode":mode,"reason":"rescanned","summary":{"total":1,"available":1,"locked":0,"in_cooldown":0}}}}),
            );
        }
        send(&mut writer, json!({"id":rescan["id"],"type":"Ok"}));
    });
    let output = fixture.json(&["--json", "rescan"]);
    server.join().unwrap();
    assert_eq!(output["status"], "ok");
    assert_eq!(output["total"], 2);
}

#[test]
fn online_config_uses_the_same_json_types_as_offline() {
    let fixture = Fixture::new();
    let listener = fixture.listener();
    let server = std::thread::spawn(move || {
        let (mut reader, mut writer) = accept(&listener);
        let ping = request(&mut reader);
        send(
            &mut writer,
            json!({"id":ping["id"],"type":"Pong","payload":{"uptime_secs":1,"protocol_version":3}}),
        );
        drop(reader);
        drop(writer);
        let (mut reader, mut writer) = accept(&listener);
        let mut config: lianwall_core::config::Config =
            toml::from_str(lianwall_core::config::DEFAULT_CONFIG_TOML).unwrap();
        for _ in 0..3 {
            let frame = request(&mut reader);
            match frame["cmd"].as_str().unwrap() {
                "GetConfig" => {
                    let value = if let Some(key) = frame["key"].as_str() {
                        lianwall_core::config::get_value(&config, key).unwrap()
                    } else {
                        serde_json::to_value(&config).unwrap()
                    };
                    send(
                        &mut writer,
                        json!({"id":frame["id"],"type":"Config","payload":{"value":value}}),
                    );
                }
                "SetConfig" => {
                    lianwall_core::config::set_value(
                        &mut config,
                        frame["key"].as_str().unwrap(),
                        frame["value"].clone(),
                    )
                    .unwrap();
                    send(&mut writer, json!({"id":frame["id"],"type":"Ok"}));
                }
                other => panic!("unexpected command {other}"),
            }
        }
    });
    let output = fixture.json(&["--json", "config", "set", "video_engine.interval", "123"]);
    server.join().unwrap();
    assert!(output["old_value"].is_number());
    assert_eq!(output["new_value"], 123);
}

#[test]
fn unicode_hook_commands_do_not_panic_in_human_output() {
    let fixture = Fixture::new();
    let listener = fixture.listener();
    let command = format!("a{}", "中".repeat(30));
    let expected = command.clone();
    let server = std::thread::spawn(move || {
        let (mut reader, mut writer) = accept(&listener);
        let frame = request(&mut reader);
        send(
            &mut writer,
            json!({"id":frame["id"],"type":"HookList","payload":[{
                "name":"unicode", "on":"wallpaper_changed", "command":command,
                "mode":null, "trigger":null, "timeout":10, "enabled":true
            }]}),
        );
    });
    let output = fixture.output(&["hook", "list"]);
    server.join().unwrap();
    assert!(output.status.success());
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains(&expected)
    );
}

#[test]
fn legacy_image_config_migrates_and_cli_only_accepts_new_key() {
    let fixture = Fixture::new();
    let path = fixture.directory.path().join("lianwall/config.toml");
    let original = std::fs::read_to_string(&path)
        .unwrap()
        .replace("awww_args", "swww_args");
    std::fs::write(&path, &original).unwrap();
    assert!(
        fixture.json(&["--json", "config", "get", "image_engine.awww_args"])["value"].is_array()
    );
    assert_eq!(
        std::fs::read_to_string(path.with_file_name("config.toml.pre-awww.bak")).unwrap(),
        original
    );
    let output = fixture.output(&["--json", "config", "get", "image_engine.swww_args"]);
    assert!(!output.status.success());
    let _: Value = serde_json::from_slice(&output.stdout).unwrap();
    fixture.json(&[
        "--json",
        "config",
        "set",
        "image_engine.awww_args",
        r#"["--transition-type","fade"]"#,
    ]);
    assert_eq!(
        fixture.json(&["--json", "config", "get", "image_engine.awww_args"])["value"],
        json!(["--transition-type", "fade"])
    );
    assert!(
        !std::fs::read_to_string(&path)
            .unwrap()
            .contains("swww_args")
    );
    // Conflicts must surface as JSON errors, rather than silently picking a value.
    std::fs::write(
        &path,
        original.replace("swww_args =", "awww_args = []\nswww_args ="),
    )
    .unwrap();
    let output = fixture.output(&["--json", "config", "show"]);
    assert!(!output.status.success());
    let error: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(error.to_string().contains("Both"));
}

#[test]
fn engine_json_uses_a_separate_query_and_reports_actual_decoder() {
    use lianwall_core::{
        config::{ImageBackend, VideoBackend, VideoDecode},
        socket::{DecoderKind, EngineInfo, NativePhase, NativeRuntime},
    };
    let fixture = Fixture::new();
    let listener = fixture.listener();
    let server = std::thread::spawn(move || {
        let (mut reader, mut writer) = accept(&listener);
        let frame = request(&mut reader);
        assert_eq!(frame["cmd"], "GetEngineInfo");
        let payload = EngineInfo {
            schema_version: 1,
            configured_image: ImageBackend::Native,
            configured_video: VideoBackend::Native,
            configured_decode: VideoDecode::Auto,
            active_backend: "native".into(),
            backends: vec![],
            native: Some(NativeRuntime {
                phase: NativePhase::Running,
                requested_decode: Some(VideoDecode::Auto),
                decoder: Some(DecoderKind::Software),
                fallback_reason: Some("unsupported profile".into()),
                ..Default::default()
            }),
        };
        send(
            &mut writer,
            json!({"id":frame["id"], "type":"EngineInfo", "payload":payload}),
        );
    });
    let result = fixture.json(&["engine", "--json"]);
    server.join().unwrap();
    assert_eq!(result["schema_version"], 1);
    assert_eq!(result["native"]["decoder"], "software");
    assert_eq!(result["native"]["requested_decode"], "auto");
    assert_eq!(result["native"]["fallback_reason"], "unsupported profile");
    assert!(
        result.get("type").is_none(),
        "CLI JSON returns the payload, not the socket envelope"
    );
}

#[test]
fn outputs_json_represents_unavailable_discovery_without_fake_entries() {
    let fixture = Fixture::new();
    let listener = fixture.listener();
    let server = std::thread::spawn(move || {
        let (mut reader, mut writer) = accept(&listener);
        let frame = request(&mut reader);
        assert_eq!(frame["cmd"], "GetOutputs");
        send(
            &mut writer,
            json!({"id":frame["id"], "type":"Outputs", "payload": {
            "schema_version":1,"available":false,"truncated":false,"outputs":[],
            "protocols":{"compositor":false,"layer_shell":false,"viewporter":false,"fractional_scale":false,"presentation_time":false},
            "error":"No Wayland session"}}),
        );
    });
    let value = fixture.json(&["outputs", "--json"]);
    server.join().unwrap();
    assert_eq!(value["available"], false);
    assert_eq!(value["outputs"], json!([]));
    assert!(value["error"].is_string());
}

#[test]
fn engine_subscription_keeps_initial_snapshot_and_revision_as_ndjson() {
    use lianwall_core::{
        config::{ImageBackend, VideoBackend, VideoDecode},
        socket::{EngineInfo, Event, NativeRuntime},
    };
    let fixture = Fixture::new();
    let listener = fixture.listener();
    let server = std::thread::spawn(move || {
        let (mut reader, mut writer) = accept(&listener);
        let subscribe = request(&mut reader);
        assert_eq!(subscribe["events"], json!(["engine_changed"]));
        send(
            &mut writer,
            json!({"id":subscribe["id"], "type":"Subscribed", "payload":{"session_id":"engine-test","subscribed_events":["engine_changed"]}}),
        );
        send(
            &mut writer,
            json!({"id":0,"type":"Status","payload":status()}),
        );
        let info = EngineInfo {
            schema_version: 1,
            configured_image: ImageBackend::Awww,
            configured_video: VideoBackend::Mpvpaper,
            configured_decode: VideoDecode::Software,
            active_backend: "none".into(),
            backends: vec![],
            native: None,
        };
        send(
            &mut writer,
            json!({"id":0,"type":"EngineInfo","payload":info}),
        );
        let event = Event::EngineChanged {
            runtime: NativeRuntime {
                revision: 7,
                ..Default::default()
            },
        };
        send(&mut writer, json!({"id":0,"type":"Event","payload":event}));
    });
    let output = fixture.output(&["subscribe", "engine", "--json"]);
    server.join().unwrap();
    assert!(!output.status.success()); // EOF still reports stream failure, allowing reconnect.
    assert!(output.stderr.is_empty());
    let frames: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(frames[2]["type"], "EngineInfo");
    assert_eq!(frames[3]["payload"]["event"], "EngineChanged");
    assert_eq!(frames[3]["payload"]["data"]["runtime"]["revision"], 7);
    assert_eq!(frames[4]["success"], false);
}

#[test]
fn library_and_favorite_json_contracts_preserve_paging_and_explicit_state() {
    let fixture = Fixture::new();
    let listener = fixture.listener();
    let server = std::thread::spawn(move || {
        let (mut reader, mut writer) = accept(&listener);
        let query = request(&mut reader);
        assert_eq!(query["cmd"], "GetLibrary");
        assert_eq!(query["offset"], 128);
        assert_eq!(query["limit"], 64);
        send(
            &mut writer,
            json!({"id":query["id"],"type":"Library","payload":{"schema_version":1,"revision":5,"entries":[],"total":128,"next_offset":null,"persistence_error":null}}),
        );
        let (mut reader, mut writer) = accept(&listener);
        let mutation = request(&mut reader);
        assert_eq!(mutation["cmd"], "SetFavorite");
        assert_eq!(mutation["favorite"], false);
        assert!(
            mutation["path"]
                .as_str()
                .unwrap()
                .ends_with("missing # 图片.jpg")
        );
        send(&mut writer, json!({"id":mutation["id"],"type":"Ok"}));
    });
    let page = fixture.json(&["library", "--offset", "128", "--limit", "64", "--json"]);
    assert_eq!(page["schema_version"], 1);
    assert!(page["next_offset"].is_null());
    assert_eq!(
        fixture.json(&["favorite", "missing # 图片.jpg", "--remove", "--json"])["success"],
        true
    );
    server.join().unwrap();
    let output = fixture.output(&["library", "--limit", "129", "--json"]);
    assert!(!output.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["success"],
        false
    );
}

#[test]
fn diagnostics_json_preserves_negative_probe_results_and_log_metadata() {
    let fixture = Fixture::new();
    let listener = fixture.listener();
    let server = std::thread::spawn(move || {
        let (mut reader, mut writer) = accept(&listener);
        let probe = request(&mut reader);
        assert_eq!(probe["cmd"], "TestVram");
        send(
            &mut writer,
            json!({"id":probe["id"],"type":"VramTest","payload":{"schema_version":1,"backend":"none","success":false,"total_mb":null,"used_mb":null,"free_mb":null,"free_percent":null,"stdout":"","stderr":"","exit_code":null,"timed_out":false,"truncated":false,"elapsed_ms":0,"error":"No backend"}}),
        );
        let (mut reader, mut writer) = accept(&listener);
        let logs = request(&mut reader);
        assert_eq!(logs["cmd"], "GetLogs");
        assert_eq!(logs["level"], "warn");
        assert_eq!(logs["limit"], 10);
        send(
            &mut writer,
            json!({"id":logs["id"],"type":"Logs","payload":{"schema_version":1,"entries":[],"path":null,"persistence_error":"Read only filesystem","dropped_disk_entries":2,"active_filter":"lianwall_daemon=info","environment_override":true}}),
        );
    });
    let report = fixture.json(&["vram", "test", "--json"]);
    assert_eq!(report["success"], false);
    assert_eq!(report["error"], "No backend");
    let logs = fixture.json(&["logs", "--level", "warn", "--limit", "10", "--json"]);
    assert_eq!(logs["dropped_disk_entries"], 2);
    assert_eq!(logs["environment_override"], true);
    server.join().unwrap();
}

#[test]
fn output_scoped_mode_and_switch_json_contracts() {
    use lianwall_core::config::{VideoDecode, WallMode};
    use lianwall_core::socket::{DecoderKind, NativePhase, NativeRuntime, OutputPlaybackStatus};

    let image_playback = OutputPlaybackStatus {
        runtime: NativeRuntime {
            revision: 1,
            phase: NativePhase::Running,
            current: Some("/walls/portrait.png".into()),
            media: Some(WallMode::Image),
            output: Some("HDMI-A-1".into()),
            ..Default::default()
        },
        rotation_interval_secs: 90,
        paused: false,
        saved_interval_secs: None,
        next_switch_secs: Some(90),
        can_go_back: false,
        can_go_forward: false,
        vram_degraded: false,
    };
    let video_playback = OutputPlaybackStatus {
        runtime: NativeRuntime {
            revision: 2,
            phase: NativePhase::Running,
            current: Some("/walls/loop.mp4".into()),
            media: Some(WallMode::Video),
            output: Some("HDMI-A-1".into()),
            requested_decode: Some(VideoDecode::Auto),
            decoder: Some(DecoderKind::Software),
            ..Default::default()
        },
        rotation_interval_secs: 90,
        paused: false,
        saved_interval_secs: None,
        next_switch_secs: Some(90),
        can_go_back: true,
        can_go_forward: false,
        vram_degraded: false,
    };

    let fixture = Fixture::new();
    let listener = fixture.listener();
    let server = std::thread::spawn(move || {
        // 1. `lianwall mode image --output HDMI-A-1 --json`
        let (mut reader, mut writer) = accept(&listener);
        let set_mode = request(&mut reader);
        assert_eq!(set_mode["cmd"], "SetOutputMode");
        assert_eq!(set_mode["output"], "HDMI-A-1");
        assert_eq!(set_mode["mode"], "Image");
        send(&mut writer, json!({"id":set_mode["id"],"type":"Ok"}));
        let query = request(&mut reader);
        assert_eq!(query["cmd"], "GetOutputPlayback");
        assert_eq!(query["output"], "HDMI-A-1");
        send(
            &mut writer,
            json!({"id":query["id"],"type":"OutputPlayback","payload":image_playback}),
        );
        drop(reader);
        drop(writer);

        // 2. `lianwall switch --output HDMI-A-1 --json`
        let (mut reader, mut writer) = accept(&listener);
        let query = request(&mut reader);
        assert_eq!(query["cmd"], "GetOutputPlayback");
        assert_eq!(query["output"], "HDMI-A-1");
        send(
            &mut writer,
            json!({"id":query["id"],"type":"OutputPlayback","payload":image_playback}),
        );
        drop(reader);
        drop(writer);

        let (mut reader, mut writer) = accept(&listener);
        let set_mode = request(&mut reader);
        assert_eq!(set_mode["cmd"], "SetOutputMode");
        assert_eq!(set_mode["output"], "HDMI-A-1");
        assert_eq!(set_mode["mode"], "Video");
        send(&mut writer, json!({"id":set_mode["id"],"type":"Ok"}));
        let query = request(&mut reader);
        assert_eq!(query["cmd"], "GetOutputPlayback");
        send(
            &mut writer,
            json!({"id":query["id"],"type":"OutputPlayback","payload":video_playback}),
        );
    });

    let mode_out = fixture.json(&["mode", "image", "--output", "HDMI-A-1", "--json"]);
    assert_eq!(mode_out["success"], true);
    assert_eq!(mode_out["output"], "HDMI-A-1");
    assert_eq!(mode_out["mode"], "Image");
    assert_eq!(mode_out["current_filename"], "portrait.png");

    let switch_out = fixture.json(&["switch", "--output", "HDMI-A-1", "--json"]);
    assert_eq!(switch_out["success"], true);
    assert_eq!(switch_out["output"], "HDMI-A-1");
    assert_eq!(switch_out["mode"], "Video");
    assert_eq!(switch_out["current_filename"], "loop.mp4");

    server.join().unwrap();
}
