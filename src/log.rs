//! Minimal local file logger: %APPDATA%\S2T\s2t.log.
//! Transcripts and audio are never logged; only timings, counts and error kinds.

use crate::config::data_dir;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

static LOG_LOCK: Mutex<()> = Mutex::new(());

/// Civil date/time from a Unix timestamp (UTC), formatted "YYYY-MM-DD HH:MM:SS,mmm".
fn format_timestamp(now: SystemTime) -> String {
    let dur = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = dur.as_secs() as i64;
    let millis = dur.subsec_millis();
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);

    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{m:02}:{s:02},{millis:03}")
}

pub fn log_line(level: &str, target: &str, message: &str) {
    let stamp = format_timestamp(SystemTime::now());
    let line = format!("{stamp} {level} {target}: {message}\n");
    let _guard = LOG_LOCK.lock();
    let dir = data_dir();
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(dir.join("s2t.log")) {
        let _ = file.write_all(line.as_bytes());
    }
}

pub fn info(target: &str, message: &str) {
    log_line("INFO", target, message);
}

pub fn warn(target: &str, message: &str) {
    log_line("WARNING", target, message);
}

pub fn error(target: &str, message: &str) {
    log_line("ERROR", target, message);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn timestamp_formats_epoch_and_known_date() {
        assert_eq!(
            format_timestamp(UNIX_EPOCH + Duration::from_millis(123)),
            "1970-01-01 00:00:00,123"
        );
        // 2026-12-30 12:34:56 UTC
        let secs = 1_798_634_096;
        assert_eq!(
            format_timestamp(UNIX_EPOCH + Duration::from_secs(secs)),
            "2026-12-30 12:34:56,000"
        );
    }
}
