//! End-to-end hook routing tests for primary-only defaults, explicit secondary outputs,
//! wildcard output matching, and `LIANWALL_OUTPUT` environment variable injection.

use std::path::PathBuf;
use std::time::Duration;

use lianwall_core::config::WallMode;
use lianwall_core::hook::{HookConfig, HookEntry, HookEvent};
use lianwall_core::socket::WallpaperTrigger;
use lianwall_daemon::event::{Event, EventBus};
use lianwall_daemon::hook::spawn_with_config;

#[tokio::test]
async fn multi_output_hooks_isolate_legacy_primary_rules_and_inject_output_env() {
    let dir = tempfile::tempdir().unwrap();
    let primary_log = dir.path().join("primary.log");
    let secondary_log = dir.path().join("secondary.log");
    let wildcard_log = dir.path().join("wildcard.log");

    let config = HookConfig {
        max_concurrent: 4,
        max_pending: 16,
        hook: vec![
            HookEntry {
                name: Some("legacy-theme".into()),
                on: HookEvent::WallpaperChanged,
                command: format!(
                    "printf '%s|%s\\n' \"$LIANWALL_OUTPUT\" \"$LIANWALL_PATH\" >> '{}'",
                    primary_log.display()
                ),
                mode: None,
                trigger: None,
                output: None,
                timeout: 5,
                enabled: true,
            },
            HookEntry {
                name: Some("secondary-only".into()),
                on: HookEvent::WallpaperChanged,
                command: format!(
                    "printf '%s|%s\\n' \"$LIANWALL_OUTPUT\" \"$LIANWALL_PATH\" >> '{}'",
                    secondary_log.display()
                ),
                mode: None,
                trigger: None,
                output: Some(vec!["HDMI-A-1".into()]),
                timeout: 5,
                enabled: true,
            },
            HookEntry {
                name: Some("all-outputs".into()),
                on: HookEvent::WallpaperChanged,
                command: format!(
                    "printf '%s|%s\\n' \"$LIANWALL_OUTPUT\" \"$LIANWALL_PATH\" >> '{}'",
                    wildcard_log.display()
                ),
                mode: None,
                trigger: None,
                output: Some(vec!["*".into()]),
                timeout: 5,
                enabled: true,
            },
        ],
    };

    let bus = EventBus::new(16);
    let handle = spawn_with_config(&bus, config);

    // Secondary output change must NOT fire legacy rule with output: None.
    bus.publish(Event::WallpaperChanged {
        path: PathBuf::from("/walls/portrait.png"),
        mode: WallMode::Image,
        trigger: WallpaperTrigger::ManualNext,
        output: Some("HDMI-A-1".into()),
        is_primary: false,
    });
    // Primary output change fires legacy rule and wildcard rule, not HDMI-A-1 rule.
    bus.publish(Event::WallpaperChanged {
        path: PathBuf::from("/walls/main.mp4"),
        mode: WallMode::Video,
        trigger: WallpaperTrigger::ManualNext,
        output: Some("DP-1".into()),
        is_primary: true,
    });

    // Wait for all expected hook executions to finish before shutting down.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let primary_ready = std::fs::read_to_string(&primary_log)
            .map(|s| s.contains("/walls/main.mp4"))
            .unwrap_or(false);
        let secondary_ready = std::fs::read_to_string(&secondary_log)
            .map(|s| s.contains("/walls/portrait.png"))
            .unwrap_or(false);
        let wildcard_ready = std::fs::read_to_string(&wildcard_log)
            .map(|s| s.lines().count() >= 2)
            .unwrap_or(false);
        if primary_ready && secondary_ready && wildcard_ready {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for multi-output hooks to write logs"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    handle.shutdown().await;

    let primary_lines: Vec<String> = std::fs::read_to_string(&primary_log)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    let secondary_lines: Vec<String> = std::fs::read_to_string(&secondary_log)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    let mut wildcard_lines: Vec<String> = std::fs::read_to_string(&wildcard_log)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    wildcard_lines.sort();

    assert_eq!(primary_lines, vec!["DP-1|/walls/main.mp4"]);
    assert_eq!(secondary_lines, vec!["HDMI-A-1|/walls/portrait.png"]);
    assert_eq!(
        wildcard_lines,
        vec!["DP-1|/walls/main.mp4", "HDMI-A-1|/walls/portrait.png"]
    );
}
