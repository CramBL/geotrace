//! Journald-shaped log text, generated deterministically for log-parser tests
//! and benchmarks.

use std::fmt::{self, Write as _};

use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp};

/// How much text [`synthetic_journald_log`] writes, the seed deciding what it
/// writes, and the timestamp form it writes the lines in.
#[derive(Debug, Clone, Copy)]
pub struct SyntheticLogSpec {
    pub approx_bytes: usize,
    pub seed: u64,
    pub timestamps: SyntheticLogTimestamps,
}

/// The timestamp form the generated lines carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyntheticLogTimestamps {
    /// ISO 8601 with a space separator, carrying the year: the form a test
    /// whose expectations name absolute times needs.
    Iso8601Space,

    /// The year-less short form journald's own export writes, whose year the
    /// parser infers from the clock.
    SyslogShort,

    /// The year-less short form with microsecond precision.
    SyslogShortMicro,
}

/// Syslog-short text whose last entry precedes the summary block's "Logs begin at", which leaves
/// its years unresolved whatever the reference date. Its second line has no timestamp.
pub const UNRESOLVED_YEARS_LOG: &str = "\
May 20 12:00:00 host navsyncd: gnss fix acquired
  at 0x0000c3f4 in gnss_task+0x54
May 20 11:00:00 host navsyncd: clock moved backwards
----------- Journal summary -----------
Logs begin at: Wed 20-May-2026 12:00:00 UTC
Logs end at: Wed 20-May-2026 12:00:10 UTC
";

/// Syslog-short text with a February 29 on each side of a calendar wrap, which leaves its years
/// unresolved whatever the reference date.
pub const UNRESOLVED_LEAP_DAYS_LOG: &str = "\
Feb 29 12:00:00 host service: first leap day
Dec 31 23:59:59 host service: before calendar wrap
Jan 01 00:00:00 host service: after calendar wrap
Feb 29 12:00:00 host service: later leap day
";

pub const MULTI_REBOOT_CLOCK_RESET_LOG: &str = "\
Nov 09 08:00:00 host svc: first
--- Device reboot ---
Jan 01 00:00:05 host svc: after reset
Jan 01 00:00:40 host systemd-timesyncd[1]: Initial clock synchronization to Mon 2026-11-09 09:00:00 UTC.
Nov 09 09:00:00 host svc: synced
--- Device reboot ---
Jan 01 00:00:05 host svc: after reset
Jan 01 00:00:41 host systemd-timesyncd[1]: Initial clock synchronization to Mon 2026-11-09 10:00:00 UTC.
Nov 09 10:00:00 host svc: synced
----------- Journal summary -----------
Logs begin at: Mon 09-Nov-2026 08:00:00 UTC
Logs end at: Mon 09-Nov-2026 10:00:00 UTC
";

/// The moment [`synthetic_journald_log`] logs its first line at, for a test
/// building a recording that runs alongside the generated log.
pub fn synthetic_log_start() -> Timestamp {
    Timestamp::from_second(FIRST_LINE_UNIX_SECS).unwrap_or(Timestamp::UNIX_EPOCH)
}

/// A moment past every timestamp [`syslog_journald_log`] writes, for a parse
/// that infers the year of a syslog-short line from the clock.
pub fn after_the_synthetic_log() -> Timestamp {
    Timestamp::from_second(AFTER_THE_LOG_UNIX_SECS).unwrap_or(Timestamp::UNIX_EPOCH)
}

/// [`synthetic_journald_log`] of about `approx_bytes` in the year-less syslog
/// short form, which is what a journald export writes.
pub fn syslog_journald_log(approx_bytes: usize, seed: u64) -> String {
    synthetic_journald_log(SyntheticLogSpec {
        approx_bytes,
        seed,
        timestamps: SyntheticLogTimestamps::SyslogShort,
    })
}

/// [`syslog_journald_log`] with a hostname column alternating between
/// [`SYNTHETIC_HOSTNAMES`] on every timestamped line, matching `journalctl` output.
pub fn syslog_journald_log_with_hostnames(approx_bytes: usize, seed: u64) -> String {
    generate_journald_log(
        SyntheticLogSpec {
            approx_bytes,
            seed,
            timestamps: SyntheticLogTimestamps::SyslogShort,
        },
        true,
    )
}

/// Syslog-short text of about [`SyntheticLogSpec::approx_bytes`], shaped like a
/// journald export from an embedded device: several lines per second, message
/// widths from a few characters to a few hundred, runs of lines without a
/// timestamp, reboots that send the clock backwards, mid-session clock
/// corrections that say so, and the exporter's trailing summary block.
pub fn synthetic_journald_log(spec: SyntheticLogSpec) -> String {
    generate_journald_log(spec, false)
}

fn generate_journald_log(spec: SyntheticLogSpec, include_hostnames: bool) -> String {
    let SyntheticLogSpec {
        approx_bytes,
        seed,
        timestamps,
    } = spec;
    let mut rng = DeterministicRng::new(seed);
    let mut text = String::with_capacity(approx_bytes);
    let mut time = synthetic_log_start();
    let mut earliest_entry_time: Option<Timestamp> = None;
    let mut latest_entry_time: Option<Timestamp> = None;
    let mut entry_count: u64 = 0;

    while text.len() < approx_bytes {
        if rng.below(REBOOT_ONE_IN) == 0 {
            text.push_str(REBOOT_MARKER);
            text.push('\n');
            time -= rng.seconds_below(MAX_REBOOT_CLOCK_STEP_BACK_SECS);
            continue;
        }
        if rng.below(UNTIMED_LINE_ONE_IN) == 0 {
            for _ in 0..=rng.below(MAX_UNTIMED_RUN_LINES) {
                text.push_str(rng.pick_one_of(&UNTIMED_LINES));
                text.push('\n');
            }
            continue;
        }

        let corrected_clock = rng.below(CLOCK_ADJUSTMENT_ONE_IN) == 0;
        if corrected_clock {
            time -= rng.seconds_below(MAX_ADJUSTMENT_CLOCK_STEP_BACK_SECS)
                + SignedDuration::from_secs(1);
        } else {
            time += SignedDuration::from_millis(
                i64::try_from(rng.below(MAX_LINE_INTERVAL_MILLIS)).unwrap_or(0),
            );
        }

        let unit = rng.pick_one_of(&UNITS);
        let message = rng.pick_one_of(&MESSAGES);
        let tail = rng.pick_one_of(&MESSAGE_TAILS);
        let hostname = include_hostnames.then(|| synthetic_hostname_for(entry_count));
        write_entry(
            &mut text,
            timestamps,
            time,
            hostname,
            format_args!("{unit}: {message}{tail}"),
        );
        if corrected_clock {
            let adjustment_hostname =
                include_hostnames.then(|| synthetic_hostname_for(entry_count + 1));
            write_entry(
                &mut text,
                timestamps,
                time,
                adjustment_hostname,
                format_args!("{CLOCK_ADJUSTMENT_UNIT}: {CLOCK_ADJUSTMENT_MESSAGE}"),
            );
            entry_count += 1;
        }
        earliest_entry_time = Some(earliest_entry_time.map_or(time, |earliest| earliest.min(time)));
        latest_entry_time = Some(latest_entry_time.map_or(time, |latest| latest.max(time)));
        entry_count += 1;
    }

    if let Some(logs_begin_at) = earliest_entry_time
        && let Some(logs_end_at) = latest_entry_time
    {
        write_summary_block(
            &mut text,
            &SummaryFigures {
                logs_begin_at,
                logs_end_at,
                entry_count,
            },
        );
    }
    text
}

fn synthetic_hostname_for(entry_count: u64) -> &'static str {
    let index = usize::try_from(entry_count % (SYNTHETIC_HOSTNAMES.len() as u64)).unwrap_or(0);
    SYNTHETIC_HOSTNAMES
        .get(index)
        .copied()
        .unwrap_or(PRIMARY_SYNTHETIC_HOSTNAME)
}

/// Writes one line: the moment `time` names in the form `timestamps` selects,
/// an optional hostname column, then `message`.
fn write_entry(
    text: &mut String,
    timestamps: SyntheticLogTimestamps,
    time: Timestamp,
    hostname: Option<&str>,
    message: fmt::Arguments<'_>,
) {
    match timestamps {
        SyntheticLogTimestamps::SyslogShort | SyntheticLogTimestamps::SyslogShortMicro => {
            let utc = Offset::UTC.to_datetime(time);
            let month = MONTH_ABBREVS
                .get(usize::try_from(utc.month() - 1).unwrap_or(0))
                .copied()
                .unwrap_or("Jan");
            if timestamps == SyntheticLogTimestamps::SyslogShortMicro {
                let micros = utc.subsec_nanosecond() / 1_000;
                write!(
                    text,
                    "{month} {day:2} {hour:02}:{minute:02}:{second:02}.{micros:06} ",
                    day = utc.day(),
                    hour = utc.hour(),
                    minute = utc.minute(),
                    second = utc.second(),
                )
                .ok();
            } else {
                write!(
                    text,
                    "{month} {day:2} {hour:02}:{minute:02}:{second:02} ",
                    day = utc.day(),
                    hour = utc.hour(),
                    minute = utc.minute(),
                    second = utc.second(),
                )
                .ok();
            }
        }
        SyntheticLogTimestamps::Iso8601Space => {
            write!(text, "{} ", time.strftime(ISO_8601_SPACE_FORMAT)).ok();
        }
    }
    if let Some(host) = hostname {
        text.push_str(host);
        text.push(' ');
    }
    writeln!(text, "{message}").ok();
}

/// What the exporter states about the log it wrote.
struct SummaryFigures {
    logs_begin_at: Timestamp,
    logs_end_at: Timestamp,

    /// Timestamped lines only, as the exporter counts journal entries.
    entry_count: u64,
}

fn write_summary_block(
    text: &mut String,
    &SummaryFigures {
        logs_begin_at,
        logs_end_at,
        entry_count,
    }: &SummaryFigures,
) {
    writeln!(text, "{SUMMARY_BLOCK_HEADER}").ok();
    writeln!(text, "Device type: {SUMMARY_DEVICE_TYPE}").ok();
    writeln!(
        text,
        "Logs begin at: {}",
        logs_begin_at.strftime(SUMMARY_TIME_FORMAT)
    )
    .ok();
    writeln!(
        text,
        "Logs end at  : {}",
        logs_end_at.strftime(SUMMARY_TIME_FORMAT)
    )
    .ok();
    writeln!(text, "Log entries: {entry_count}").ok();
    writeln!(text, "--- Service error count ---").ok();
    for (service, count) in SUMMARY_ERROR_ROWS {
        writeln!(text, "{service:20} -> {count} Errors").ok();
    }
    writeln!(text, "--- Service warning count ---").ok();
    for (service, count) in SUMMARY_WARNING_ROWS {
        writeln!(text, "{service:20} -> {count} Warnings").ok();
    }
}

/// A fixture is the same text on every machine and every run: SplitMix64 is a
/// fixed, portable generator.
struct DeterministicRng {
    state: u64,
}

impl DeterministicRng {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = self.state;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^ (mixed >> 31)
    }

    fn below(&mut self, exclusive_max: usize) -> usize {
        let drawn = self.next_u64();
        match u64::try_from(exclusive_max) {
            Ok(0) | Err(_) => 0,
            Ok(max) => usize::try_from(drawn % max).unwrap_or(0),
        }
    }

    fn seconds_below(&mut self, exclusive_max_secs: usize) -> SignedDuration {
        SignedDuration::from_secs(i64::try_from(self.below(exclusive_max_secs)).unwrap_or(0))
    }

    fn pick_one_of<'options>(&mut self, options: &[&'options str]) -> &'options str {
        let index = self.below(options.len());
        options.get(index).copied().unwrap_or_default()
    }
}

/// 2026-05-29 18:48:25 UTC, the moment the first generated line is logged at.
const FIRST_LINE_UNIX_SECS: i64 = 1_780_080_505;

/// 2026-09-21 05:33:20 UTC, past every timestamp [`synthetic_journald_log`]
/// writes.
const AFTER_THE_LOG_UNIX_SECS: i64 = 1_790_000_000;

/// Milliseconds one line can advance the clock, so several lines share the
/// second that the syslog-short format records them at.
const MAX_LINE_INTERVAL_MILLIS: usize = 400;

pub const PRIMARY_SYNTHETIC_HOSTNAME: &str = "node-a";

pub const SYNTHETIC_HOSTNAMES: [&str; 2] = [PRIMARY_SYNTHETIC_HOSTNAME, "node-b"];

const MONTH_ABBREVS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

const UNITS: [&str; 8] = [
    "kernel",
    "systemd[1]",
    "gpsd[412]",
    "NetworkManager[588]",
    "connmand[431]",
    "navsyncd[770]",
    "sshd[1032]",
    "dbus-daemon[401]",
];

const MESSAGES: [&str; 10] = [
    "Booting Linux on physical CPU 0x0",
    "Memory policy: Data cache writealloc",
    "gnss: fix acquired, 9 satellites in view",
    "can0: bus-off state entered, restarting",
    "Started Network Time Synchronization.",
    "wlan0: authenticate with 02:00:5e:2f:aa:01",
    "navsyncd: uploaded 2 recordings, queue empty",
    "Failed to start Modem Manager, retrying in 30s",
    "systemd-journald: file /var/log/journal rotated",
    "usb 1-1: new high-speed USB device number 4",
];

/// Tails that stretch a line out to the widths a real journal shows.
const MESSAGE_TAILS: [&str; 6] = [
    " (state=0x1f flags=0x00c0)",
    " [ 0x0000c3f4 0x0000c410 0x0000c44c ]",
    " uid=0 pid=770 comm=navsyncd exe=/usr/bin/navsyncd",
    " rc=-110 retries=3 backoff=250ms",
    " ttyS1 115200n8 rts/cts off dtr on",
    "",
];

/// Lines carrying no timestamp: blank lines and the continuation lines of
/// anything that logs more than one line at a time.
const UNTIMED_LINES: [&str; 4] = [
    "",
    "Stack trace follows:",
    "  at 0x0000c3f4 in gnss_task+0x54",
    "  ... 3 frames omitted ...",
];

/// One in this many lines opens a run of lines carrying no timestamp.
const UNTIMED_LINE_ONE_IN: usize = 50;

/// Lines one such run can be long, covering both runs and lone lines.
const MAX_UNTIMED_RUN_LINES: usize = 3;

/// One in this many lines is a reboot marker, after which the clock restarts
/// behind where it left off, as it does on a device that has not set its clock
/// yet.
const REBOOT_ONE_IN: usize = 512;

const REBOOT_MARKER: &str = "--- Device reboot ---";

/// Seconds a reboot can set the clock back by.
const MAX_REBOOT_CLOCK_STEP_BACK_SECS: usize = 60;

/// One in this many lines is preceded by a clock correction: the device syncs
/// against a time server mid-session and journald says so on the next line.
const CLOCK_ADJUSTMENT_ONE_IN: usize = 1024;

/// Seconds a mid-session clock correction can set the clock back by, always
/// larger than [`MAX_LINE_INTERVAL_MILLIS`]: every correction steps the clock
/// backwards.
const MAX_ADJUSTMENT_CLOCK_STEP_BACK_SECS: usize = 30;

const CLOCK_ADJUSTMENT_UNIT: &str = "systemd-journald";

const CLOCK_ADJUSTMENT_MESSAGE: &str = "Time jumped backwards, rotating.";

const SUMMARY_BLOCK_HEADER: &str = "----------- Journal summary -----------";

const SUMMARY_DEVICE_TYPE: &str = "nav-devkit-mk2";

/// `Fri 29-May-2026 18:48:25 UTC`, how the exporter writes the log's span.
const SUMMARY_TIME_FORMAT: &str = "%a %d-%b-%Y %H:%M:%S UTC";

/// `2026-05-29 18:48:25`, the ISO form carrying the year.
const ISO_8601_SPACE_FORMAT: &str = "%Y-%m-%d %H:%M:%S";

/// The head of the per-service tables of a real export.
const SUMMARY_ERROR_ROWS: [(&str, u32); 3] =
    [("hal-powerd", 56429), ("ofonod", 1092), ("hal-gnssd", 1027)];

const SUMMARY_WARNING_ROWS: [(&str, u32); 2] = [("core-appd", 29562), ("kernel", 315)];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_generated_log_is_the_same_text_for_the_same_seed() {
        assert_eq!(
            syslog_journald_log(8 * 1024, 3),
            syslog_journald_log(8 * 1024, 3)
        );
        assert_ne!(
            syslog_journald_log(8 * 1024, 3),
            syslog_journald_log(8 * 1024, 4)
        );
    }

    /// The ISO form carries the year, so a test naming absolute times reads the
    /// same log whenever it runs.
    #[test]
    fn the_iso_form_dates_every_entry_it_writes() {
        let text = synthetic_journald_log(SyntheticLogSpec {
            approx_bytes: 8 * 1024,
            seed: 1,
            timestamps: SyntheticLogTimestamps::Iso8601Space,
        });
        assert_eq!(
            text.lines().next(),
            Some(
                "2026-05-29 18:48:25 systemd[1]: systemd-journald: file /var/log/journal rotated \
                 rc=-110 retries=3 backoff=250ms"
            )
        );
    }

    #[test]
    fn the_syslog_micro_form_writes_six_fractional_digits() {
        let text = synthetic_journald_log(SyntheticLogSpec {
            approx_bytes: 8 * 1024,
            seed: 1,
            timestamps: SyntheticLogTimestamps::SyslogShortMicro,
        });
        assert_eq!(
            text.lines().next(),
            Some(
                "May 29 18:48:25.235000 systemd[1]: systemd-journald: file /var/log/journal \
                 rotated rc=-110 retries=3 backoff=250ms"
            )
        );
    }

    #[test]
    fn syslog_journald_log_with_hostnames_alternates_synthetic_hostnames() {
        let text = syslog_journald_log_with_hostnames(8 * 1024, 1);
        let mut lines = text.lines();
        assert_eq!(
            lines.next(),
            Some(
                "May 29 18:48:25 node-a systemd[1]: systemd-journald: file /var/log/journal \
                 rotated rc=-110 retries=3 backoff=250ms"
            )
        );
        assert!(lines.any(|line| line.contains(" node-b ")));
    }

    #[test]
    fn a_generated_log_fills_the_requested_size_with_journald_shaped_lines() {
        let approx_bytes = 256 * 1024;
        let text = syslog_journald_log(approx_bytes, 1);
        assert!(text.len() >= approx_bytes);

        let lines: Vec<&str> = text.lines().collect();
        let timestamped = lines
            .iter()
            .filter(|line| line.starts_with("May ") || line.starts_with("Apr "))
            .count();
        assert!(
            timestamped > lines.len() * 9 / 10,
            "{timestamped} of {} lines carry a timestamp",
            lines.len()
        );
        assert!(lines.iter().any(|line| line.starts_with("  at 0x")));
        assert!(lines.contains(&REBOOT_MARKER));
        assert!(lines.contains(&SUMMARY_BLOCK_HEADER));
        assert!(
            lines
                .iter()
                .any(|line| line.ends_with(CLOCK_ADJUSTMENT_MESSAGE)),
            "the clock is corrected mid-session at least once"
        );
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with("  ") || line.is_empty()),
            "some lines carry no timestamp at all"
        );
        assert!(
            lines
                .windows(2)
                .any(|pair| pair.iter().all(|line| line.starts_with("  "))),
            "untimestamped lines come in runs, not only one at a time"
        );
    }
}
