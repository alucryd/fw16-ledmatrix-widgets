//! Show Claude and Codex plan usage and activity on a Framework LED matrix.
//!
//!   frontier-ai-matrix run <serial-dev>          daemon, e.g. /dev/serial/by-path/pci-..._1.0
//!   frontier-ai-matrix busy | idle claude|codex  agent hooks, read the hook JSON on stdin
//!   frontier-ai-matrix statusline                Claude Code status line, saves the plan limits
//!   frontier-ai-matrix cycle-brightness          next brightness level for all matrices, then off
//!
//! Layout (9x34): Claude on the left half (cols 0-3), Codex on the right (cols 5-8).
//! In each half, rows 0-3 hold a label, A for Anthropic and o for OpenAI. Rows 5-26 hold the
//! session bar (2 cols) and the weekly bar (2 cols). Bright = % used, dim = time elapsed in
//! the window. Rows 28-33 hold an activity tile like local-ai-matrix's agent tiles: dim
//! outline when idle, bouncing bar while the agent works. When a limit is used up, that
//! half shows the time until it resets instead.

use chrono::{DateTime, Utc};
use fw16_ledmatrix_widgets::font;
use fw16_ledmatrix_widgets::matrix::{self, Frame, HEIGHT, WIDTH};
use serde_json::Value;
use std::error::Error;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use std::{env, fs};

const HALF: usize = 4;
/// A for Anthropic and o for OpenAI, `#` = lit, as wide as a half.
const LABELS: [[&str; LABEL_ROWS]; 2] = [
    [" ## ", "#  #", "####", "#  #"],
    [" ## ", "#  #", "#  #", " ## "],
];
const LABEL_ROWS: usize = 4;
/// Calibration knob: label brightness, between dim outlines and bright bars.
const LABEL: u8 = 80;
const BAR_TOP: usize = LABEL_ROWS + 1;
const TILE_ROWS: usize = 6;
const TILE_TOP: usize = HEIGHT - TILE_ROWS;
const BAR_ROWS: usize = TILE_TOP - 1 - BAR_TOP;
const USED: u8 = 255;
/// Elapsed time and tile outlines; see matrix::LEVELS for how bright that ends up.
const ELAPSED: u8 = matrix::DIM;
/// Fallback polling of Claude's usage endpoint, only while Claude Code's status line hasn't
/// reported for this long. The endpoint rate-limits frequent polling.
const POLL: Duration = Duration::from_secs(600);
/// How often Codex's session logs are checked for new limits.
const CODEX_READ: Duration = Duration::from_secs(5);
// shortcut: Stop doesn't fire on Esc interrupts, so busy markers expire instead.
// A single tool call running longer than this will show idle early.
const BUSY_STALE: Duration = Duration::from_secs(600);
const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
/// Codex logs other limit ids too, like "premium" with no windows.
const CODEX_LIMIT: &str = r#""limit_id":"codex""#;

/// Session and weekly limits.
type Limits = [Option<Limit>; 2];
/// When the limits were observed, and the limits.
type Report = (SystemTime, Limits);

#[derive(Clone, Copy)]
struct Limit {
    used: f64,
    resets_at: DateTime<Utc>,
    window_secs: f64,
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["run", dev] => run(dev),
        ["cycle-brightness"] => {
            println!("brightness {}", matrix::cycle_brightness()?);
            Ok(())
        }
        ["busy", ai @ ("claude" | "codex")] => hook(ai, true),
        ["idle", ai @ ("claude" | "codex")] => hook(ai, false),
        ["statusline"] => statusline(),
        _ => {
            eprintln!(
                "usage: frontier-ai-matrix run <serial-dev> | busy <ai> | idle <ai> | statusline | cycle-brightness"
            );
            eprintln!("       <ai> is claude or codex");
            std::process::exit(2)
        }
    }
}

fn run(dev: &str) -> Result<(), Box<dyn Error>> {
    let mut polled: Option<Report> = None;
    let mut last_poll: Option<Instant> = None;
    let mut logged = String::new();
    let mut codex: Limits = [None, None];
    let mut codex_seen = None;
    let mut last_codex_read: Option<Instant> = None;
    matrix::run(dev, |t| {
        let reported = read_reported();
        let recent = |r: &Report| r.0.elapsed().is_ok_and(|age| age < POLL);
        if !reported.as_ref().is_some_and(recent) && last_poll.is_none_or(|p| p.elapsed() >= POLL) {
            last_poll = Some(Instant::now());
            match fetch() {
                Ok(l) => {
                    polled = Some((SystemTime::now(), l));
                    logged.clear();
                }
                // A rate-limited token keeps failing the same way, only log changes.
                Err(e) if e.to_string() == logged => {}
                Err(e) => {
                    eprintln!("usage fetch failed: {e}");
                    logged = e.to_string();
                }
            }
        }
        if last_codex_read.is_none_or(|r| r.elapsed() >= CODEX_READ) {
            last_codex_read = Some(Instant::now());
            let files = rollouts();
            // Only re-read the logs once one of them changed.
            if files.first() != codex_seen.as_ref() {
                codex_seen = files.first().cloned();
                codex = read_codex(&files).unwrap_or(codex);
            }
        }
        let claude = newest(reported, polled).map_or([None, None], |r| r.1);
        render(
            &[claude, codex],
            [is_busy("claude"), is_busy("codex")],
            t,
            Utc::now(),
        )
    })
}

fn newest(a: Option<Report>, b: Option<Report>) -> Option<Report> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if a.0 >= b.0 { a } else { b }),
        (a, b) => a.or(b),
    }
}

/// `limits` and `busy` are Claude's then Codex's.
fn render(limits: &[Limits; 2], busy: [bool; 2], t: f64, now: DateTime<Utc>) -> Frame {
    let mut f = [[0; HEIGHT]; WIDTH];
    let (left, right) = f.split_at_mut(HALF + 1);
    for (side, half) in [&mut left[..HALF], right].into_iter().enumerate() {
        draw_half(half, side, &limits[side], busy[side], t, now);
    }
    f
}

fn draw_half(
    half: &mut [[u8; HEIGHT]],
    side: usize,
    limits: &Limits,
    busy: bool,
    t: f64,
    now: DateTime<Utc>,
) {
    let blocked_until = limits
        .iter()
        .flatten()
        .filter(|l| l.used >= 100.0 && l.resets_at > now)
        .map(|l| l.resets_at)
        .max();
    if let Some(reset) = blocked_until {
        // Up to 5 glyphs need 29 rows, so the countdown takes the whole half. Locked out
        // means not working, and the side still tells which agent it is.
        let text = fmt_remaining((reset - now).num_seconds());
        // Glyphs hug the centre column, so the display stays symmetric.
        let glyph_left = if side == 0 { HALF - font::WIDTH } else { 0 };
        let pitch = font::HEIGHT + 1;
        let top = (HEIGHT - (text.len() * pitch - 1)) / 2;
        for (i, c) in text.chars().enumerate() {
            draw_glyph(half, glyph_left, top + i * pitch, c, USED);
        }
        return;
    }
    for (y, row) in LABELS[side].iter().enumerate() {
        for (x, px) in row.bytes().enumerate() {
            if px == b'#' {
                half[x][y] = LABEL;
            }
        }
    }
    for (i, l) in limits.iter().enumerate() {
        // A window that already reset shows empty until the next report says otherwise.
        let Some(l) = l.filter(|l| l.resets_at > now) else {
            continue;
        };
        let used = (l.used / 100.0 * BAR_ROWS as f64).ceil() as usize;
        let left = (l.resets_at - now).num_seconds() as f64 / l.window_secs;
        let elapsed = ((1.0 - left).clamp(0.0, 1.0) * BAR_ROWS as f64).round() as usize;
        for k in 0..BAR_ROWS {
            let v = if k < used {
                USED
            } else if k < elapsed {
                ELAPSED
            } else {
                0
            };
            for col in &mut half[i * 2..i * 2 + 2] {
                col[BAR_TOP + BAR_ROWS - 1 - k] = v;
            }
        }
    }
    // Same look as local-ai-matrix's agent tiles.
    let bar = (TILE_ROWS - 1) as f64 * (0.5 - 0.5 * (t * 3.0).cos());
    for (x, col) in half.iter_mut().enumerate() {
        for y in 0..TILE_ROWS {
            let edge = x == 0 || x == HALF - 1 || y == 0 || y == TILE_ROWS - 1;
            let mut v = if edge { ELAPSED } else { 0 };
            if busy {
                let near = 1.0 - (y as f64 - bar).abs() / 1.5;
                v = v.max((near.max(0.0) * 255.0) as u8);
            }
            col[TILE_TOP + y] = v;
        }
    }
}

fn draw_glyph(half: &mut [[u8; HEIGHT]], left: usize, top: usize, c: char, v: u8) {
    let glyph = font::glyph(c);
    for y in 0..font::HEIGHT {
        for x in 0..font::WIDTH {
            if glyph[x + y * font::WIDTH] == 1 {
                half[left + x][top + y] = v;
            }
        }
    }
}

/// At most 5 characters: 5 glyphs and their gaps take 29 of the 34 rows.
fn fmt_remaining(secs: i64) -> String {
    let m = (secs.max(0) + 59) / 60;
    let (d, h, mm) = (m / 1440, m / 60 % 24, m % 60);
    let options = if d > 0 {
        [format!("{d}D{h}H"), format!("{d}D")]
    } else if h > 0 {
        [format!("{h}H{mm:02}"), format!("{h}H")]
    } else {
        [format!("{mm}M"), String::new()]
    };
    // Only a window longer than 9 days would need the short form.
    options.into_iter().find(|s| s.len() <= 5).unwrap()
}

fn fetch() -> Result<Limits, Box<dyn Error>> {
    // Re-read every time: Claude Code refreshes the token and rewrites this file.
    // shortcut: undocumented endpoint, the same one Claude Code's /usage uses.
    let creds: Value =
        serde_json::from_str(&fs::read_to_string(config_dir().join(".credentials.json"))?)?;
    let token = creds["claudeAiOauth"]["accessToken"]
        .as_str()
        .ok_or("no OAuth token in credentials, log in with Claude Code")?;
    let body = ureq::get(USAGE_URL)
        .set("Authorization", &format!("Bearer {token}"))
        .set("anthropic-beta", "oauth-2025-04-20")
        .timeout(Duration::from_secs(10))
        .call()?
        .into_string()?;
    let v: Value = serde_json::from_str(&body)?;
    Ok([
        limit(&v["five_hour"], 5.0),
        limit(&v["seven_day"], 7.0 * 24.0),
    ])
}

fn limit(v: &Value, window_hours: f64) -> Option<Limit> {
    Some(Limit {
        used: v["utilization"].as_f64()?,
        resets_at: DateTime::parse_from_rfc3339(v["resets_at"].as_str()?)
            .ok()?
            .with_timezone(&Utc),
        window_secs: window_hours * 3600.0,
    })
}

/// Codex session logs, sessions/YYYY/MM/DD/rollout-*.jsonl, newest first. Resumed
/// sessions append to their old file, so this goes by modification time, not by path.
fn rollouts() -> Vec<(SystemTime, PathBuf)> {
    fn walk(dir: &Path, out: &mut Vec<(SystemTime, PathBuf)>) {
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = e.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|x| x == "jsonl")
                && let Ok(t) = e.metadata().and_then(|m| m.modified())
            {
                out.push((t, path));
            }
        }
    }
    let home = env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env::var_os("HOME").unwrap_or_default()).join(".codex"));
    let mut files = vec![];
    walk(&home.join("sessions"), &mut files);
    files.sort_by(|a, b| b.cmp(a));
    files
}

/// The latest limits Codex logged. A session without a response yet has none, so a few
/// older sessions are tried too.
fn read_codex(files: &[(SystemTime, PathBuf)]) -> Option<Limits> {
    files.iter().take(5).find_map(|(_, path)| {
        let text = fs::read_to_string(path).ok()?;
        text.lines()
            .rev()
            .filter(|l| l.contains(CODEX_LIMIT))
            .find_map(|l| Some(codex_limits(&serde_json::from_str::<Value>(l).ok()?)))
    })
}

/// A `token_count` event's rate limits: percentages, window minutes, Unix-seconds resets.
fn codex_limits(event: &Value) -> Limits {
    let window = |w: &Value| {
        Some(Limit {
            used: w["used_percent"].as_f64()?,
            resets_at: DateTime::from_timestamp(w["resets_at"].as_i64()?, 0)?,
            window_secs: w["window_minutes"].as_f64()? * 60.0,
        })
    };
    let v = &event["payload"]["rate_limits"];
    [window(&v["primary"]), window(&v["secondary"])]
}

/// Claude Code status line command. Saves the plan limits Claude Code reports, which the
/// daemon prefers over polling, and prints them. Never fails, like the hooks.
fn statusline() -> Result<(), Box<dyn Error>> {
    let mut input = String::new();
    let _ = io::stdin().read_to_string(&mut input);
    let v: Value = serde_json::from_str(&input).unwrap_or_default();
    let limits = &v["rate_limits"];
    // Absent until the session's first API response, keep the last report meanwhile.
    if limits.is_object() {
        let path = usage_file();
        // Per process, so parallel sessions never rename each other's half-written file.
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        let _ = fs::write(&tmp, limits.to_string()).and_then(|_| fs::rename(&tmp, &path));
    }
    println!("{}", status_text(limits));
    Ok(())
}

fn status_text(limits: &Value) -> String {
    [("five_hour", "session"), ("seven_day", "week")]
        .into_iter()
        .filter_map(|(window, label)| {
            let used = limits[window]["used_percentage"].as_f64()?;
            Some(format!("{label} {used:.0}%"))
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

fn read_reported() -> Option<Report> {
    let path = usage_file();
    let at = fs::metadata(&path).ok()?.modified().ok()?;
    let v: Value = serde_json::from_str(&fs::read_to_string(&path).ok()?).ok()?;
    Some((at, reported_limits(&v)))
}

/// The status line's `rate_limits`: percentages and Unix-seconds reset times.
fn reported_limits(v: &Value) -> Limits {
    let limit = |window: &str, hours: f64| {
        Some(Limit {
            used: v[window]["used_percentage"].as_f64()?,
            resets_at: DateTime::from_timestamp(v[window]["resets_at"].as_f64()? as i64, 0)?,
            window_secs: hours * 3600.0,
        })
    };
    [limit("five_hour", 5.0), limit("seven_day", 7.0 * 24.0)]
}

fn config_dir() -> PathBuf {
    env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env::var_os("HOME").unwrap_or_default()).join(".claude"))
}

fn runtime_dir() -> PathBuf {
    env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(env::temp_dir)
}

/// One marker file per agent session, so parallel sessions don't clear each other.
fn busy_dir(ai: &str) -> PathBuf {
    runtime_dir().join("frontier-ai-matrix").join(ai)
}

/// Outside the busy dirs, where every entry counts as a working session.
fn usage_file() -> PathBuf {
    runtime_dir().join("frontier-ai-matrix-claude-usage.json")
}

fn is_busy(ai: &str) -> bool {
    let Ok(entries) = fs::read_dir(busy_dir(ai)) else {
        return false;
    };
    entries.flatten().any(|e| {
        e.metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().is_ok_and(|age| age < BUSY_STALE))
    })
}

/// Never fails: a broken hook must not get in the agent's way.
fn hook(ai: &str, busy: bool) -> Result<(), Box<dyn Error>> {
    let mut input = String::new();
    let _ = io::stdin().read_to_string(&mut input);
    let v: Value = serde_json::from_str(&input).unwrap_or_default();
    let id = v["session_id"].as_str().unwrap_or("unknown");
    // The id becomes a file name, so refuse anything that could escape the directory.
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Ok(());
    }
    let dir = busy_dir(ai);
    if busy {
        let _ = fs::create_dir_all(&dir).and_then(|_| fs::write(dir.join(id), ""));
    } else {
        let _ = fs::remove_file(dir.join(id));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(now: DateTime<Utc>, used: f64, left_secs: i64, window_hours: f64) -> Option<Limit> {
        Some(Limit {
            used,
            resets_at: now + chrono::Duration::seconds(left_secs),
            window_secs: window_hours * 3600.0,
        })
    }

    const NONE: Limits = [None, None];

    fn lit_rows(f: &Frame, cols: std::ops::Range<usize>) -> Vec<usize> {
        (0..HEIGHT)
            .filter(|&y| cols.clone().any(|x| f[x][y] != 0))
            .collect()
    }

    #[test]
    fn countdown_fills_only_its_half() {
        let now = Utc::now();
        // Claude blocked for "2H05": 4 glyphs and 3 gaps make 23 rows, 5 above and 6 below.
        let claude = [at(now, 100.0, 2 * 3600 + 5 * 60, 5.0), None];
        let f = render(&[claude, NONE], [false, true], 0.0, now);
        let rows = lit_rows(&f, 0..HALF);
        assert_eq!((rows[0], rows[rows.len() - 1]), (5, 27));
        assert!(f[0].iter().all(|&v| v == 0), "glyphs in cols 1-3");
        // Codex keeps its own half: label and busy tile.
        assert_eq!(f[5][1], LABEL);
        assert_eq!(f[5][TILE_TOP], 255);

        // Codex blocked for "3D14H": 5 glyphs make 29 rows, 2 above and 3 below, cols 5-7.
        let codex = [None, at(now, 100.0, 3 * 86400 + 14 * 3600, 168.0)];
        let f = render(&[NONE, codex], [false, false], 0.0, now);
        let rows = lit_rows(&f, HALF + 1..WIDTH);
        assert_eq!((rows[0], rows[rows.len() - 1]), (2, 30));
        assert!(f[8].iter().all(|&v| v == 0));
    }

    #[test]
    fn status_line_limits_are_parsed_and_printed() {
        let v: Value = serde_json::from_str(
            r#"{"five_hour": {"used_percentage": 23.5, "resets_at": 1738425600},
                "seven_day": {"used_percentage": 41.2, "resets_at": 1738857600}}"#,
        )
        .unwrap();
        let [session, week] = reported_limits(&v);
        let (session, week) = (session.unwrap(), week.unwrap());
        assert_eq!((session.used, week.used), (23.5, 41.2));
        assert_eq!(session.resets_at.timestamp(), 1738425600);
        assert_eq!(week.window_secs, 7.0 * 24.0 * 3600.0);
        assert_eq!(status_text(&v), "session 24% · week 41%");

        // Claude Code drops a window once it resets.
        let v: Value = serde_json::from_str(
            r#"{"seven_day": {"used_percentage": 5, "resets_at": 1738857600}}"#,
        )
        .unwrap();
        assert!(reported_limits(&v)[0].is_none());
        assert_eq!(status_text(&v), "week 5%");
        assert_eq!(status_text(&Value::Null), "");
    }

    #[test]
    fn codex_log_limits_are_parsed() {
        let line = r#"{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"limit_id":"codex","primary":{"used_percent":98.0,"window_minutes":300,"resets_at":1797643062},"secondary":{"used_percent":15.0,"window_minutes":10080,"resets_at":1798229862}}}}"#;
        assert!(line.contains(CODEX_LIMIT));
        let [session, week] = codex_limits(&serde_json::from_str(line).unwrap());
        let (session, week) = (session.unwrap(), week.unwrap());
        assert_eq!((session.used, week.used), (98.0, 15.0));
        assert_eq!(
            (session.window_secs, week.window_secs),
            (5.0 * 3600.0, 7.0 * 86400.0)
        );
        assert_eq!(session.resets_at.timestamp(), 1797643062);
        // Other limit ids carry null windows.
        let premium = r#"{"payload":{"rate_limits":{"limit_id":"premium","primary":null}}}"#;
        assert!(
            codex_limits(&serde_json::from_str(premium).unwrap())
                .iter()
                .all(Option::is_none)
        );
    }

    #[test]
    fn the_newest_report_wins() {
        let now = Utc::now();
        let early = (SystemTime::UNIX_EPOCH, [at(now, 10.0, 60, 5.0), None]);
        let late = (SystemTime::now(), [at(now, 20.0, 60, 5.0), None]);
        let used = |r: Option<Report>| r.unwrap().1[0].unwrap().used;
        assert_eq!(used(newest(Some(early), Some(late))), 20.0);
        assert_eq!(used(newest(Some(late), Some(early))), 20.0);
        assert_eq!(used(newest(None, Some(early))), 10.0);
        assert!(newest(None, None).is_none());
    }

    #[test]
    fn remaining_fits_five_glyphs() {
        assert_eq!(fmt_remaining(45 * 60), "45M");
        assert_eq!(fmt_remaining(2 * 3600 + 5 * 60), "2H05");
        assert_eq!(fmt_remaining(14 * 3600 + 5 * 60), "14H05");
        assert_eq!(fmt_remaining(3 * 86400 + 4 * 3600), "3D4H");
        assert_eq!(fmt_remaining(3 * 86400 + 14 * 3600), "3D14H");
        assert_eq!(fmt_remaining(12 * 86400 + 14 * 3600), "12D");
    }

    #[test]
    fn bars_show_used_and_elapsed() {
        let now = Utc::now();
        // Claude session: 50% used, 4 of 5 hours elapsed. Codex weekly: 25%, nothing elapsed.
        let claude = [at(now, 50.0, 3600, 5.0), None];
        let codex = [None, at(now, 25.0, 7 * 86400, 168.0)];
        let f = render(&[claude, codex], [false, false], 0.0, now);
        let bars = BAR_TOP..BAR_TOP + BAR_ROWS;
        let lit = |x: usize, v| bars.clone().filter(|&y| f[x][y] == v).count();
        // 22 rows: 50% is 11, 4/5 elapsed rounds to 18, 25% rounds up to 6.
        assert_eq!((lit(0, USED), lit(1, USED)), (11, 11));
        assert_eq!(lit(0, ELAPSED), 18 - 11);
        assert_eq!(f[0][bars.end - 1], USED, "bars fill from the bottom");
        assert_eq!(f[0][BAR_TOP - 1], 0, "gap under the label");
        assert_eq!((lit(7, USED), lit(8, USED), lit(8, ELAPSED)), (6, 6, 0));
        for x in [2, 3, 4, 5, 6] {
            assert!(bars.clone().all(|y| f[x][y] == 0), "col {x} is empty");
        }
    }

    #[test]
    fn labels_on_top_and_tiles_at_the_bottom() {
        let now = Utc::now();
        let frame = |busy, t| render(&[NONE, NONE], busy, t, now);
        let idle = frame([false, false], 5.0);
        // A has a crossbar, o doesn't, both 4x4.
        assert_eq!(
            (idle[0][0], idle[1][0], idle[1][2], idle[0][3]),
            (0, LABEL, LABEL, LABEL)
        );
        assert_eq!(
            (idle[5][0], idle[6][0], idle[6][2], idle[5][3]),
            (0, LABEL, 0, 0)
        );
        assert!(
            (0..WIDTH).all(|x| idle[x][LABEL_ROWS] == 0),
            "gap under the labels"
        );
        // Idle tiles: still dim outlines.
        assert_eq!(idle, frame([false, false], 0.3), "idle is still");
        assert_eq!((idle[0][TILE_TOP], idle[1][TILE_TOP + 1]), (ELAPSED, 0));
        assert_eq!((idle[8][HEIGHT - 1], idle[6][HEIGHT - 2]), (ELAPSED, 0));
        assert!(
            idle[4].iter().all(|&v| v == 0),
            "the centre column stays dark"
        );
        // Busy: a bar bounces in that agent's tile only, starting at the top.
        let f = frame([true, false], 0.0);
        assert_eq!((f[1][TILE_TOP], f[1][HEIGHT - 2]), (255, 0));
        assert_ne!(f, frame([true, false], 0.5), "bar moves");
        assert_eq!(f[6][TILE_TOP + 1], 0);
    }

    #[test]
    fn expired_limits_show_empty_bars() {
        let now = Utc::now();
        let expired = [at(now, 100.0, -5, 5.0), None];
        let f = render(&[expired, expired], [false, false], 0.0, now);
        assert!((0..WIDTH).all(|x| f[x][BAR_TOP..BAR_TOP + BAR_ROWS].iter().all(|&v| v == 0)));
    }
}
