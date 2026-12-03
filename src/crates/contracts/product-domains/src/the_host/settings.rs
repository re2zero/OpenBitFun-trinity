//! Settings contracts for the the_host governance surface (R4 F batch).
//!
//! The quiet window is the first entry in the host's own settings file: while
//! enabled, the repair loop holds deep-work dispatch (repair turns) inside
//! the window while read-only pulses (the CI probe, ledger replay) keep
//! running. This module owns only the wire shapes and the tolerant parser.
//! The behavioral default (enabled, 23:00–07:30 local time) lives with the
//! service read model: an absent file or absent field is *unwritten storage*,
//! not a stored "off", so upgrade sides and fresh installs observe the same
//! default and only an explicit write lands on disk.

use serde::{Deserialize, Serialize};

/// Wire version of the the_host settings file.
pub const THE_HOST_SETTINGS_VERSION: u32 = 1;

fn default_settings_version() -> u32 {
    THE_HOST_SETTINGS_VERSION
}

/// One quiet window in minutes-of-day, LOCAL time. The service compares it
/// against the local minute derived from the tick timestamp, so the window
/// follows the host machine's timezone like every cron schedule with no
/// explicit zone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TheHostQuietWindow {
    /// Whether the gate holds deep-work dispatch inside the window.
    pub enabled: bool,
    /// Minutes since local midnight, inclusive (`< 1440`).
    pub start_minute: u32,
    /// Minutes since local midnight, exclusive (`<= 1440`; `1440` means
    /// midnight of the next day). `start > end` wraps across midnight.
    pub end_minute: u32,
}

impl TheHostQuietWindow {
    /// The 23:00–07:30 window from the R4 roadmap (mockup v2), in minutes.
    pub fn default_window() -> Self {
        Self {
            enabled: true,
            start_minute: 23 * 60,
            end_minute: 7 * 60 + 30,
        }
    }

    /// Whether the window is well-formed: both edges inside one day and a
    /// non-empty span. An invalid window is never treated as "quiet
    /// everywhere" — the service reads it as no window (fail-open).
    pub fn is_valid(&self) -> bool {
        self.start_minute < 1440
            && self.end_minute >= 1
            && self.end_minute <= 1440
            && self.start_minute != self.end_minute
    }

    /// Whether `minute` (minutes since local midnight) sits inside the
    /// window: `start` inclusive, `end` exclusive, `start > end` wrapping
    /// across midnight.
    pub fn contains_minute(&self, minute: u32) -> bool {
        if !self.is_valid() {
            return false;
        }
        if self.start_minute < self.end_minute {
            minute >= self.start_minute && minute < self.end_minute
        } else {
            minute >= self.start_minute || minute < self.end_minute
        }
    }
}

/// The host's own settings file shape (`settings.json`, the fifth the_host
/// JSON next to cases/events/standing orders/knowledge). Every field is
/// optional on the wire so older and newer writers stay readable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TheHostSettingsFile {
    #[serde(default = "default_settings_version")]
    pub version: u32,
    #[serde(default)]
    pub quiet_window: Option<TheHostQuietWindow>,
}

impl Default for TheHostSettingsFile {
    fn default() -> Self {
        Self {
            version: THE_HOST_SETTINGS_VERSION,
            quiet_window: None,
        }
    }
}

/// Tolerant settings parser, same contract as
/// [`super::parse_knowledge_file_content`].
///
/// - Absent optional fields fall back to defaults, so older writers stay
///   readable.
/// - Unknown fields are ignored, so newer writers never break this reader.
/// - A missing numeric `version` is treated as the current version; a file
///   written by a newer format is rejected with the file left unchanged
///   (explicit migration required).
pub fn parse_settings_file_content(content: &str) -> Result<TheHostSettingsFile, String> {
    let value: serde_json::Value = serde_json::from_str(content)
        .map_err(|error| format!("invalid the-host settings JSON: {error}"))?;

    let version = match value.get("version") {
        None => u64::from(THE_HOST_SETTINGS_VERSION),
        Some(value) => value
            .as_u64()
            .ok_or_else(|| "missing numeric version field".to_string())?,
    };
    if version > u64::from(THE_HOST_SETTINGS_VERSION) {
        return Err(format!(
            "unsupported the-host settings version {version}; expected {THE_HOST_SETTINGS_VERSION}. The file was left unchanged; explicit data migration is required"
        ));
    }

    serde_json::from_value(value).map_err(|error| {
        format!(
            "failed to deserialize the-host settings version {THE_HOST_SETTINGS_VERSION}: {error}"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_settings_current_format_round_trips() {
        let file = parse_settings_file_content(&format!(
            r#"{{"version": {THE_HOST_SETTINGS_VERSION},
                "quietWindow": {{"enabled": true, "startMinute": 1380, "endMinute": 450}}}}"#
        ))
        .expect("current settings format must parse");

        assert_eq!(file.version, THE_HOST_SETTINGS_VERSION);
        assert_eq!(
            file.quiet_window,
            Some(TheHostQuietWindow {
                enabled: true,
                start_minute: 1380,
                end_minute: 450,
            })
        );

        let encoded = serde_json::to_string(&file).expect("serialize");
        let reparsed = parse_settings_file_content(&encoded).expect("round trip must parse");
        assert_eq!(file, reparsed);
    }

    #[test]
    fn the_host_settings_absent_fields_are_unwritten_storage() {
        // A missing version reads as current; a missing window reads as None
        // (= the service default), never as a stored "off".
        let file = parse_settings_file_content("{}").expect("empty settings must parse");
        assert_eq!(file.version, THE_HOST_SETTINGS_VERSION);
        assert_eq!(file.quiet_window, None);
        assert_eq!(TheHostSettingsFile::default(), file);
    }

    #[test]
    fn the_host_settings_unknown_fields_are_ignored() {
        let file = parse_settings_file_content(
            r#"{"version": 1, "quietWindow": null, "futureField": {"gate": 5}}"#,
        )
        .expect("unknown fields must be ignored so newer writers never break this reader");
        assert_eq!(file.quiet_window, None);
    }

    #[test]
    fn the_host_settings_reject_a_newer_version_without_touching_it() {
        let error = parse_settings_file_content(r#"{"version": 99}"#)
            .expect_err("a newer format must be rejected");
        assert!(
            error.contains("left unchanged"),
            "the rejection must say the file was left unchanged: {error}"
        );
    }

    #[test]
    fn the_host_quiet_window_contains_minute_across_midnight() {
        let window = TheHostQuietWindow::default_window();
        assert!(window.is_valid());
        assert_eq!(window.start_minute, 1380);
        assert_eq!(window.end_minute, 450);

        // Inclusive start, exclusive end, wrap side fully inside.
        assert!(window.contains_minute(1380), "23:00 starts the window");
        assert!(window.contains_minute(1439), "23:59 is inside");
        assert!(window.contains_minute(0), "00:00 is inside the wrap");
        assert!(window.contains_minute(449), "07:29 is inside");
        assert!(!window.contains_minute(450), "07:30 ends the window");
        assert!(!window.contains_minute(1379), "22:59 is before the window");
    }

    #[test]
    fn the_host_quiet_window_contains_minute_inside_one_day() {
        let window = TheHostQuietWindow {
            enabled: true,
            start_minute: 540,
            end_minute: 720,
        };
        assert!(window.contains_minute(540));
        assert!(window.contains_minute(719));
        assert!(!window.contains_minute(720));
        assert!(!window.contains_minute(539));
    }

    #[test]
    fn the_host_quiet_window_invalid_shapes_fail_open() {
        // A degenerate window is never "quiet everywhere": contains_minute
        // answers false and the service treats the config as absent.
        for (start, end) in [(720, 720), (1440, 500), (500, 1441), (1441, 0)] {
            let window = TheHostQuietWindow {
                enabled: true,
                start_minute: start,
                end_minute: end,
            };
            assert!(
                !window.is_valid(),
                "({start}, {end}) is not a well-formed window"
            );
            assert!(
                !window.contains_minute(721),
                "an invalid window never contains a minute"
            );
        }
    }

    #[test]
    fn the_host_settings_wire_names_are_stable() {
        let encoded = serde_json::to_string(&TheHostSettingsFile {
            version: THE_HOST_SETTINGS_VERSION,
            quiet_window: Some(TheHostQuietWindow {
                enabled: false,
                start_minute: 0,
                end_minute: 1440,
            }),
        })
        .expect("serialize");
        assert!(
            encoded.contains("\"quietWindow\""),
            "camelCase wire names are the contract: {encoded}"
        );
    }
}
