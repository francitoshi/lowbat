use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::thread;
use std::time::Duration;

use rodio::{Decoder, OutputStream, Sink};

const CHECK_INTERVAL: u64 = 10; // seconds between checks (and between beeps)

/// Alert sound embedded in the binary (OGG Vorbis, mono 44.1 kHz). https://pixabay.com/ MusicNation782 "Critical alert Sound"
const ALERT_OGG: &[u8] = include_bytes!("assets/alert.ogg");

const USAGE: &str = "Usage: lowbat <shutdown_level> [low_alarm_level] [high_alarm_level]

  shutdown_level     Battery level (1-99) at which 'shutdown -h now' is executed.
  low_alarm_level    Level (1-99) at which it starts beeping every 10 seconds
                     (only while the battery is discharging).
  high_alarm_level   Level (1-99) at which the alert sounds ABOVE it
                     (nearly-full battery warning; sounds once when crossing
                     the threshold upward and rearms if it drops below it).

With 2 parameters: the lower one is shutdown and the higher one the low alarm.
Levels must be distinct and increasing: shutdown < low_alarm < high_alarm.

Examples:
  batteryshutdown 5         # shuts down at 5%, no alarms
  batteryshutdown 5 20      # beeps when reaching 20% or less, shuts down at 5%
  batteryshutdown 5 20 90   # same, and sounds an alert when passing 90%
";

struct Args {
    shutdown_level: u8,
    low_alarm_level: Option<u8>,
    high_alarm_level: Option<u8>,
}

fn parse_level(s: &str) -> Result<u8, String> {
    let n: u8 = s
        .parse()
        .map_err(|_| format!("'{}' is not a valid number", s))?;
    if !(1..=99).contains(&n) {
        return Err(format!("'{}' out of range: must be between 1 and 99", s));
    }
    Ok(n)
}

fn parse_args() -> Args {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let fail = |e: String| -> ! {
        eprintln!("Error: {}", e);
        eprint!("{}", USAGE);
        process::exit(1)
    };
    match argv.len() {
        1 => {
            let shutdown_level = parse_level(&argv[0]).unwrap_or_else(|e| fail(e));
            Args {
                shutdown_level,
                low_alarm_level: None,
                high_alarm_level: None,
            }
        }
        2 => {
            let shutdown_level = parse_level(&argv[0]).unwrap_or_else(|e| fail(e));
            let low_alarm_level = parse_level(&argv[1]).unwrap_or_else(|e| fail(e));
            if low_alarm_level <= shutdown_level {
                fail(format!(
                    "the alarm level ({}) must be GREATER than the shutdown level ({}).",
                    low_alarm_level, shutdown_level
                ));
            }
            Args {
                shutdown_level,
                low_alarm_level: Some(low_alarm_level),
                high_alarm_level: None,
            }
        }
        3 => {
            let shutdown_level = parse_level(&argv[0]).unwrap_or_else(|e| fail(e));
            let low_alarm_level = parse_level(&argv[1]).unwrap_or_else(|e| fail(e));
            let high_alarm_level = parse_level(&argv[2]).unwrap_or_else(|e| fail(e));
            if !(shutdown_level < low_alarm_level && low_alarm_level < high_alarm_level) {
                fail(format!(
                    "levels must be increasing: shutdown ({}) < low alarm ({}) < high alarm ({}).",
                    shutdown_level, low_alarm_level, high_alarm_level
                ));
            }
            Args {
                shutdown_level,
                low_alarm_level: Some(low_alarm_level),
                high_alarm_level: Some(high_alarm_level),
            }
        }
        _ => {
            eprint!("{}", USAGE);
            process::exit(1);
        }
    }
}

/// Locates the battery: BAT* first, then any supply with `capacity`.
fn find_battery() -> Option<PathBuf> {
    let base = Path::new("/sys/class/power_supply");
    let mut entries: Vec<PathBuf> = match fs::read_dir(base) {
        Ok(rd) => rd.filter_map(|e| e.ok()).map(|e| e.path()).collect(),
        Err(e) => {
            eprintln!("Error: cannot read {}: {}", base.display(), e);
            return None;
        }
    };
    // Prefer BAT* names
    entries.sort_by_key(|p| {
        let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
        (!name.starts_with("BAT"), name)
    });
    for p in entries {
        if p.join("capacity").exists() {
            return Some(p);
        }
    }
    None
}

/// Reads the battery level as a percentage (0-100).
fn read_level(bat: &Path) -> Option<u8> {
    let raw = fs::read_to_string(bat.join("capacity")).ok()?;
    raw.trim().parse().ok()
}

/// true if the battery is discharging (does nothing if it is plugged in).
fn is_discharging(bat: &Path) -> bool {
    let status = fs::read_to_string(bat.join("status"))
        .map(|s| s.trim().to_uppercase())
        .unwrap_or_default();
    matches!(status.as_str(), "DISCHARGING" | "UNKNOWN" | "")
}

/// Beeps by playing the alert sound embedded in the binary (blocks until it finishes).
fn beep() {
    // The stream must stay alive for the duration of the playback.
    let (_stream, stream_handle) = match OutputStream::try_default() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Error: could not open the audio output: {}", e);
            return;
        }
    };
    let sink = match Sink::try_new(&stream_handle) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Error: could not create the audio sink: {}", e);
            return;
        }
    };
    match Decoder::new_vorbis(Cursor::new(ALERT_OGG)) {
        Ok(source) => {
            sink.append(source);
            sink.sleep_until_end();
        }
        Err(e) => eprintln!("Error decoding the embedded alert sound (OGG): {}", e),
    }
}

fn main() {
    let args = parse_args();

    let bat = match find_battery() {
        Some(b) => b,
        None => {
            eprintln!("Error: no battery found in /sys/class/power_supply.");
            process::exit(2);
        }
    };

    match (args.low_alarm_level, args.high_alarm_level) {
        (Some(low), Some(high)) => println!(
            "Monitoring {}: shut down at {}%, beep at {}% or less (every {} s), alert above {}%.",
            bat.display(),
            args.shutdown_level,
            low,
            CHECK_INTERVAL,
            high
        ),
        (Some(low), None) => println!(
            "Monitoring {}: shut down at {}%, beep at {}% or less (every {} s).",
            bat.display(),
            args.shutdown_level,
            low,
            CHECK_INTERVAL
        ),
        (None, _) => println!(
            "Monitoring {}: shut down at {}%, no alarms (every {} s).",
            bat.display(),
            args.shutdown_level,
            CHECK_INTERVAL
        ),
    }

    // High alarm state: armed until the threshold is crossed upward.
    let mut high_alarm_armed = true;

    loop {
        let level = read_level(&bat);
        let discharging = is_discharging(&bat);

        if let Some(level) = level {
            // High alarm: also works while charging (nearly-full battery).
            if let Some(high) = args.high_alarm_level {
                if high_alarm_armed && level >= high {
                    println!(
                        "Battery at {}% (>= {}%): nearly-full battery alert.",
                        level, high
                    );
                    high_alarm_armed = false;
                    beep();
                } else if level < high {
                    // Rearms when dropping back below the threshold.
                    if !high_alarm_armed {
                        println!("Battery below {}%: high alarm rearmed.", high);
                    }
                    high_alarm_armed = true;
                }
            }

            if !discharging {
                println!("Battery at {}%: charging or full; no shutdown or low beep.", level);
            } else if level <= args.shutdown_level {
                println!(
                    "Battery at {}% (<= {}%): shutting down the system...",
                    level, args.shutdown_level
                );
                let _ = std::io::stdout().flush();
                match process::Command::new("shutdown").arg("-h").arg("now").status() {
                    Ok(_) => {
                        println!("'shutdown -h now' executed.");
                        // Shutdown takes a few seconds; we exit cleanly.
                        return;
                    }
                    Err(e) => {
                        eprintln!("Error: could not run 'shutdown -h now' (are you root?): {}",e);
                        process::exit(3);
                    }
                }
            } else if args.low_alarm_level.is_some_and(|lp| level <= lp) {
                println!("Battery at {}%: beep.", level);
                beep();
            } else {
                println!("Battery at {}%.", level);
            }
        } else {
            eprintln!("Warning: could not read the battery level.");
        }

        thread::sleep(Duration::from_secs(CHECK_INTERVAL));
    }
}
