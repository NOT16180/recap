use chrono::Datelike;
use chrono::Timelike;
use dirs::data_dir;
use rusqlite::{Connection, Result};
use std::collections::HashMap;
use std::fs;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::sync::OnceLock;

const EDITORS: &[&str] = &["nvim", "vim", "nano", "hx", "helix", "emacs", "vi"];
const VIEWERS: &[&str] = &["cat", "bat", "less", "more", "head", "tail", "fzf"];

const HOOKS_ZSH_CONTENT: &str = r#"
__recap_preexec() {
    __RECAP_CMD="$1"
    __RECAP_START=$(date +%s%3N)
    __RECAP_PWD="$PWD"
}

__recap_precmd() {
    local exit_code=$?
    if [[ -n "$__RECAP_CMD" ]]; then
        local end=$(date +%s%3N)
        local duration=$(( end - __RECAP_START ))
        printf '%s\t%s\t%s\t%d\t%d\n' \
            "$__RECAP_START" \
            "$__RECAP_PWD" \
            "$__RECAP_CMD" \
            "$exit_code" \
            "$duration" \
            >> "${XDG_DATA_HOME:-$HOME/.local/share}/recap/events.tsv"
        unset __RECAP_CMD
    fi
}

autoload -Uz add-zsh-hook
add-zsh-hook preexec __recap_preexec
add-zsh-hook precmd __recap_precmd
"#;

const HOOKS_BASH_CONTENT: &str = r#"
__recap_preexec() {
    if [[ "$BASH_COMMAND" == __recap_precmd* ]]; then
        return
    fi
    __RECAP_CMD="$BASH_COMMAND"
    __RECAP_START=$(date +%s%3N)
    __RECAP_PWD="$PWD"
}

__recap_precmd() {
    local exit_code=$?
    if [[ -n "${__RECAP_CMD:-}" ]]; then
        local end
        end=$(date +%s%3N)
        local duration=$(( end - __RECAP_START ))
        printf '%s\t%s\t%s\t%d\t%d\n' \
            "$__RECAP_START" \
            "$__RECAP_PWD" \
            "$__RECAP_CMD" \
            "$exit_code" \
            "$duration" \
            >> "${XDG_DATA_HOME:-$HOME/.local/share}/recap/events.tsv"
        unset __RECAP_CMD
    fi
}

trap '__recap_preexec' DEBUG
PROMPT_COMMAND="${PROMPT_COMMAND:+$PROMPT_COMMAND;}__recap_precmd"
"#;

const HOOKS_FISH_CONTENT: &str = r#"
function __recap_preexec --on-event fish_preexec
    set -g __recap_cmd $argv[1]
    set -g __recap_start (date +%s%3N)
    set -g __recap_pwd $PWD
end

function __recap_postexec --on-event fish_postexec
    set -l exit_code $status
    if set -q __recap_cmd
        set -l end_time (date +%s%3N)
        set -l duration (math $end_time - $__recap_start)
        set -l data_home (set -q XDG_DATA_HOME; and echo $XDG_DATA_HOME; or echo "$HOME/.local/share")
        printf "%s\t%s\t%s\t%d\t%d\n" \
            $__recap_start \
            $__recap_pwd \
            $__recap_cmd \
            $exit_code \
            $duration \
            >> "$data_home/recap/events.tsv"
        set -e __recap_cmd
    end
end
"#;

// Regex patterns compiled once for the lifetime of the process.
type SanitizePatterns = Vec<(regex::Regex, &'static str)>;
static SANITIZE_PATTERNS: OnceLock<SanitizePatterns> = OnceLock::new();

fn sanitize_patterns() -> &'static SanitizePatterns {
    SANITIZE_PATTERNS.get_or_init(|| {
        [
            (r"--password[= ]\S+", "--password=***"),
            (r"--token[= ]\S+", "--token=***"),
            (r"--secret-key[= ]\S+", "--secret-key=***"),
            (r"--aws-secret[= ]\S+", "--aws-secret=***"),
            // curl -u user:pass  /  curl --user user:pass
            (r"(-u|--user)[= ]\S+:\S+", "$1=***:***"),
            // wget --password=xxx
            (r"(wget\s.*?)--password[= ]\S+", "$1--password=***"),
        ]
        .iter()
        .filter_map(|(pat, rep)| regex::Regex::new(pat).ok().map(|r| (r, *rep)))
        .collect()
    })
}

fn should_filter_command(cmd: &str) -> bool {
    let words: Vec<&str> = cmd.split_whitespace().collect();

    if let Some(first) = words.first() {
        if matches!(*first, "passwd" | "ssh-add" | "gpg" | "kinit" | "vault") {
            return true;
        }
    }

    // Inline env-var assignment with a sensitive name: TOKEN=xxx cargo run
    // Matches: SECRET_KEY=… API_KEY=… GITHUB_TOKEN=… AWS_SECRET_ACCESS_KEY=… etc.
    static INLINE_ENV: OnceLock<regex::Regex> = OnceLock::new();
    let inline_env = INLINE_ENV.get_or_init(|| {
        regex::Regex::new(
            r"(?i)^[A-Z][A-Z0-9_]*(SECRET|TOKEN|KEY|PASS(WORD)?|PWD|API)[A-Z0-9_]*=\S+",
        )
        .unwrap()
    });
    if inline_env.is_match(cmd) {
        return true;
    }

    let lower = cmd.to_lowercase();

    // git remote set-url with embedded credentials (http://user:pass@host)
    if lower.contains("git remote set-url") && lower.contains("http") && lower.contains('@') {
        return true;
    }

    false
}

fn sanitize_command(cmd: &str) -> String {
    let mut out = cmd.to_string();
    for (re, rep) in sanitize_patterns() {
        out = re.replace_all(&out, *rep).to_string();
    }
    out
}


#[derive(Debug)]
struct Event {
    ts: i64,
    pwd: String,
    cmd: String,
    exit_code: i32,
    duration: i64,
}

fn recap_dir() -> std::path::PathBuf {
    let mut path = data_dir().expect("no data dir");
    path.push("recap");
    fs::create_dir_all(&path).ok();
    path
}

fn init_db(dir: &std::path::Path) -> Result<Connection> {
    let conn = Connection::open(dir.join("recap.db"))?;
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS events (
            id        INTEGER PRIMARY KEY AUTOINCREMENT,
            ts        INTEGER NOT NULL,
            pwd       TEXT    NOT NULL,
            cmd       TEXT    NOT NULL,
            exit_code INTEGER NOT NULL,
            duration  INTEGER NOT NULL,
            CONSTRAINT no_break UNIQUE (ts, cmd)
        );
        CREATE INDEX IF NOT EXISTS idx_ts  ON events(ts);
        CREATE INDEX IF NOT EXISTS idx_pwd ON events(pwd);
    ",
    )?;
    Ok(conn)
}

fn flush_events(
    conn: &Connection,
    dir: &std::path::Path,
) -> Result<usize, Box<dyn std::error::Error>> {
    let tsv_path = dir.join("events.tsv");
    if !tsv_path.exists() {
        return Ok(0);
    }

    // Rename before reading so any events written by the shell after this point
    // land in a fresh events.tsv and are not lost when we remove the tmp file.
    let tmp_path = dir.join("events.tsv.flushing");
    fs::rename(&tsv_path, &tmp_path)?;

    let file = File::open(&tmp_path)?;
    let reader = BufReader::new(file);

    let mut stmt = conn.prepare(
        "INSERT OR IGNORE INTO events (ts, pwd, cmd, exit_code, duration)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;

    let mut count = 0;
    let tx = conn.unchecked_transaction()?;

    for line in reader.lines().flatten() {
        let parts: Vec<&str> = line.splitn(5, '\t').collect();
        if parts.len() == 5 {
            let ts: i64 = parts[0].parse().unwrap_or(0);
            let exit: i32 = parts[3].parse().unwrap_or(0);
            let dur: i64 = parts[4].parse().unwrap_or(0);
            let sanitized = sanitize_command(parts[2]);
            if stmt
                .execute(rusqlite::params![ts, parts[1], sanitized, exit, dur])
                .is_ok()
            {
                count += 1;
            }
        }
    }

    tx.commit()?;
    fs::remove_file(&tmp_path).ok();
    Ok(count)
}

// ── Core query ────────────────────────────────────────────────────────────────

fn load_events(conn: &Connection, start_ms: i64, end_ms: i64) -> Result<Vec<Event>> {
    let mut stmt = conn.prepare(
        "SELECT ts, pwd, cmd, exit_code, duration FROM events
         WHERE ts >= ?1 AND ts <= ?2
         ORDER BY ts ASC",
    )?;
    let events = stmt
        .query_map([start_ms, end_ms], |row| {
            Ok(Event {
                ts: row.get(0)?,
                pwd: row.get(1)?,
                cmd: row.get(2)?,
                exit_code: row.get(3)?,
                duration: row.get(4)?,
            })
        })?
        .flatten()
        .collect();
    Ok(events)
}

fn day_bounds(date: chrono::NaiveDate) -> (i64, i64) {
    let start = date
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_local_timezone(chrono::Local)
        .unwrap()
        .timestamp_millis();
    let end = date
        .and_hms_opt(23, 59, 59)
        .unwrap()
        .and_local_timezone(chrono::Local)
        .unwrap()
        .timestamp_millis();
    (start, end)
}

fn load_yesterday(conn: &Connection) -> Result<Vec<Event>> {
    let yesterday = chrono::Local::now().date_naive().pred_opt().unwrap();
    let (start, end) = day_bounds(yesterday);
    load_events(conn, start, end)
}

fn load_today(conn: &Connection) -> Result<Vec<Event>> {
    let (start, end) = day_bounds(chrono::Local::now().date_naive());
    load_events(conn, start, end)
}

fn load_date(conn: &Connection, date: chrono::NaiveDate) -> Result<Vec<Event>> {
    let (start, end) = day_bounds(date);
    load_events(conn, start, end)
}

fn load_week_offset(conn: &Connection, weeks_ago: i64) -> Result<Vec<Event>> {
    let now = chrono::Local::now();
    let start = (now - chrono::Duration::days(weeks_ago * 7 + 6))
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_local_timezone(chrono::Local)
        .unwrap()
        .timestamp_millis();
    let end = (now - chrono::Duration::days(weeks_ago * 7))
        .date_naive()
        .and_hms_opt(23, 59, 59)
        .unwrap()
        .and_local_timezone(chrono::Local)
        .unwrap()
        .timestamp_millis();
    load_events(conn, start, end)
}

fn load_project(conn: &Connection, project: &str) -> Result<Vec<Event>> {
    // Pre-filter with LIKE for performance, then exact-match on the git project root name.
    let mut stmt = conn.prepare(
        "SELECT ts, pwd, cmd, exit_code, duration FROM events
         WHERE pwd LIKE '%' || ?1 || '%'
         ORDER BY ts DESC",
    )?;
    let project_lower = project.to_lowercase();
    let candidates: Vec<Event> = stmt
        .query_map([project], |row| {
            Ok(Event {
                ts: row.get(0)?,
                pwd: row.get(1)?,
                cmd: row.get(2)?,
                exit_code: row.get(3)?,
                duration: row.get(4)?,
            })
        })?
        .flatten()
        .collect();
    let events = candidates
        .into_iter()
        .filter(|e| {
            find_project_root(&e.pwd)
                .and_then(|r| {
                    std::path::Path::new(&r)
                        .file_name()
                        .map(|f| f.to_string_lossy().to_lowercase() == project_lower)
                })
                .unwrap_or(false)
        })
        .collect();
    Ok(events)
}

fn load_search(conn: &Connection, query: &str) -> Result<Vec<Event>> {
    let mut stmt = conn.prepare(
        "SELECT ts, pwd, cmd, exit_code, duration FROM events
         WHERE cmd LIKE '%' || ?1 || '%'
         ORDER BY ts DESC
         LIMIT 50",
    )?;
    let events = stmt
        .query_map([query], |row| {
            Ok(Event {
                ts: row.get(0)?,
                pwd: row.get(1)?,
                cmd: row.get(2)?,
                exit_code: row.get(3)?,
                duration: row.get(4)?,
            })
        })?
        .flatten()
        .collect();
    Ok(events)
}

// ── Display ───────────────────────────────────────────────────────────────────

fn extract_files(cmd: &str) -> Vec<String> {
    let mut words = cmd.split_whitespace();
    words.next(); // skip binary name
    words
        .filter(|s| !s.starts_with('-'))
        .map(|s| s.to_string())
        .collect()
}

fn fmt_duration(secs: i64) -> String {
    if secs >= 3600 {
        format!("{}h{:02}", secs / 3600, (secs % 3600) / 60)
    } else if secs >= 60 {
        format!("{}m", secs / 60)
    } else {
        format!("{}s", secs)
    }
}

fn compact(cmds: &[String]) -> String {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for c in cmds {
        *counts.entry(c.as_str()).or_insert(0) += 1;
    }
    let mut parts: Vec<(&str, usize)> = counts.into_iter().collect();
    // Sort by frequency descending, then alphabetically within same count
    parts.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    parts
        .iter()
        .map(|(cmd, n)| {
            if *n > 1 {
                format!("{} ×{}", cmd, n)
            } else {
                cmd.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

fn print_recap(events: &[Event]) {
    let aliases = load_aliases();
    if events.is_empty() {
        println!("No activity recorded.");
        return;
    }

    let date = chrono::DateTime::from_timestamp_millis(events[0].ts)
        .unwrap()
        .with_timezone(&chrono::Local)
        .format("%B %d");
    println!("── {} ─────────────────────────────────────\n", date);

    let mut blocks: HashMap<(i64, &str), Vec<&Event>> = HashMap::new();
    for e in events {
        let local_dt = chrono::DateTime::from_timestamp_millis(e.ts)
            .unwrap()
            .with_timezone(&chrono::Local);
        // Use local date+hour as key to avoid UTC epoch hour boundaries splitting
        // blocks incorrectly in non-UTC timezones.
        let hour_key = local_dt.date_naive().num_days_from_ce() as i64 * 24
            + local_dt.hour() as i64;
        blocks.entry((hour_key, &e.pwd)).or_default().push(e);
    }

    let mut keys: Vec<(i64, &str)> = blocks.keys().cloned().collect();
    keys.sort();

    for (hour, pwd) in keys {
        let block = &blocks[&(hour, pwd)];
        let local_hour = chrono::DateTime::from_timestamp_millis(block[0].ts)
            .unwrap()
            .with_timezone(&chrono::Local)
            .hour();
        let duration: i64 = block.iter().map(|e| e.duration).sum::<i64>() / 1000;

        let mut edited: Vec<String> = vec![];
        let mut viewed: Vec<String> = vec![];
        let mut ran: Vec<String> = vec![];
        let mut errors: usize = 0;

        for e in block.iter() {
            if e.exit_code != 0 {
                errors += 1;
            }
            match classify(&e.cmd, &aliases) {
                "edit" => edited.extend(extract_files(&e.cmd)),
                "view" => viewed.extend(extract_files(&e.cmd)),
                _ => {
                    ran.push(e.cmd.split_whitespace().next().unwrap_or("").to_string());
                }
            }
        }

        let short_pwd = pwd.replace(&std::env::var("HOME").unwrap_or_default(), "~");
        let project = find_project_root(pwd).map(|root| {
            std::path::Path::new(&root)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .to_string()
        });
        match &project {
            Some(name) => print!(
                "  {:02}h  {}  {}  ({})",
                local_hour, name, short_pwd, fmt_duration(duration)
            ),
            None => print!("  {:02}h  {}  ({})", local_hour, short_pwd, fmt_duration(duration)),
        }
        if errors > 0 {
            print!("  [{} error{}]", errors, if errors > 1 { "s" } else { "" });
        }
        println!();

        if !edited.is_empty() {
            println!("    [edit]  {}", compact(&edited));
        }
        if !viewed.is_empty() {
            println!("    [view]  {}", compact(&viewed));
        }
        if !ran.is_empty() {
            println!("    [run]   {}", compact(&ran));
        }
        println!();
    }
}

fn print_search(events: &[Event], query: &str) {
    if events.is_empty() {
        println!("No results for \"{}\".", query);
        return;
    }
    println!(
        "── search: {} ({} results) ─────────────────\n",
        query,
        events.len()
    );
    let home = std::env::var("HOME").unwrap_or_default();
    for e in events {
        let date = chrono::DateTime::from_timestamp_millis(e.ts)
            .unwrap()
            .with_timezone(&chrono::Local)
            .format("%b %d %H:%M");
        let short_pwd = e.pwd.replace(&home, "~");
        let status = if e.exit_code != 0 { " [err]" } else { "" };
        println!("  {}  {}  {}{}", date, short_pwd, e.cmd, status);
    }
    println!();
}

fn print_stats(events: &[Event], weeks_ago: i64) {
    if events.is_empty() {
        let label = if weeks_ago == 0 {
            "this week".to_string()
        } else {
            format!("{} week{} ago", weeks_ago, if weeks_ago == 1 { "" } else { "s" })
        };
        println!("No activity recorded {}.", label);
        return;
    }

    let header_label = if weeks_ago == 0 {
        "This week".to_string()
    } else {
        format!("{} week{} ago", weeks_ago, if weeks_ago == 1 { "" } else { "s" })
    };
    println!("── recap stats: {} ─────────────────────────────\n", header_label);

    let mut by_day: HashMap<i32, i64> = HashMap::new();
    for e in events {
        let day = chrono::DateTime::from_timestamp_millis(e.ts)
            .unwrap()
            .with_timezone(&chrono::Local)
            .date_naive()
            .num_days_from_ce();
        *by_day.entry(day).or_insert(0) += e.duration;
    }

    println!("  {}", header_label);
    let days = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    let now = chrono::Local::now();
    let offset = weeks_ago * 7;
    for i in (0..7).rev() {
        let day = now - chrono::Duration::days(i + offset);
        let day_key = day.date_naive().num_days_from_ce();
        let secs = by_day.get(&day_key).cloned().unwrap_or(0) / 1000;
        let hours = secs / 3600;
        let mins = (secs % 3600) / 60;
        let bar_len = (hours as usize * 2).min(12);
        let bar = format!("{}{}", "█".repeat(bar_len), "░".repeat(12 - bar_len));
        let label = days[day.weekday().num_days_from_monday() as usize];
        let today = if weeks_ago == 0 && i == 0 { "  ← today" } else { "" };
        println!("  {}  {}  {:01}h{:02}{}", label, bar, hours, mins, today);
    }

    println!("\n  Top projects");
    let mut by_project: HashMap<String, i64> = HashMap::new();
    for e in events {
        let name = find_project_root(&e.pwd)
            .map(|r| {
                std::path::Path::new(&r)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .to_string()
            })
            .unwrap_or_else(|| "other".to_string());
        *by_project.entry(name).or_insert(0) += e.duration;
    }
    let max_proj = by_project.values().cloned().max().unwrap_or(1);
    let mut proj_sorted: Vec<_> = by_project.iter().collect();
    proj_sorted.sort_by(|a, b| b.1.cmp(a.1));
    for (name, dur) in proj_sorted.iter().take(5) {
        let secs = *dur / 1000;
        let hours = secs / 3600;
        let mins = (secs % 3600) / 60;
        let bar_len = (*dur * 12 / max_proj) as usize;
        let bar = format!("{}{}", "█".repeat(bar_len), "░".repeat(12 - bar_len));
        println!("  {:<12}  {}  {:01}h{:02}", name, bar, hours, mins);
    }

    println!("\n  Top commands");
    let aliases = load_aliases();
    let mut by_cmd: HashMap<String, usize> = HashMap::new();
    for e in events {
        let bin = e.cmd.split_whitespace().next().unwrap_or("").to_string();
        let resolved = aliases.get(&bin).cloned().unwrap_or_else(|| bin.clone());
        *by_cmd.entry(resolved).or_insert(0) += 1;
    }
    let max_cmd = by_cmd.values().cloned().max().unwrap_or(1);
    let mut cmd_sorted: Vec<_> = by_cmd.iter().collect();
    cmd_sorted.sort_by(|a, b| b.1.cmp(a.1));
    for (cmd, count) in cmd_sorted.iter().take(5) {
        let bar_len = (*count * 12 / max_cmd).min(12);
        let bar = format!("{}{}", "█".repeat(bar_len), "░".repeat(12 - bar_len));
        println!("  {:<12}  {}  {}x", cmd, bar, count);
    }

    let mut by_hour: HashMap<u32, usize> = HashMap::new();
    for e in events {
        let h = chrono::DateTime::from_timestamp_millis(e.ts)
            .unwrap()
            .with_timezone(&chrono::Local)
            .hour();
        *by_hour.entry(h).or_insert(0) += 1;
    }
    if let Some((peak_hour, _)) = by_hour.iter().max_by_key(|(_, v)| *v) {
        println!(
            "\n  Most active hour:  {:02}h – {:02}h",
            peak_hour,
            peak_hour + 1
        );
    }

    let errors: usize = events.iter().filter(|e| e.exit_code != 0).count();
    if errors > 0 {
        let top_err = {
            let mut err_cmds: HashMap<String, usize> = HashMap::new();
            for e in events.iter().filter(|e| e.exit_code != 0) {
                let bin = e.cmd.split_whitespace().next().unwrap_or("").to_string();
                *err_cmds.entry(bin).or_insert(0) += 1;
            }
            err_cmds
                .into_iter()
                .max_by_key(|(_, v)| *v)
                .map(|(k, _)| k)
                .unwrap_or_default()
        };
        println!("  Errors:  {}  (mostly {})", errors, top_err);
    }

    println!();
}

fn print_timeline(events: &[Event]) {
    if events.is_empty() {
        println!("No activity recorded.");
        return;
    }

    let date = chrono::DateTime::from_timestamp_millis(events[0].ts)
        .unwrap()
        .with_timezone(&chrono::Local)
        .format("%B %d");
    println!("── {} timeline ───────────────────────────────────────\n", date);

    let first_hour = chrono::DateTime::from_timestamp_millis(events.first().unwrap().ts)
        .unwrap()
        .with_timezone(&chrono::Local)
        .hour();
    let last_hour = chrono::DateTime::from_timestamp_millis(events.last().unwrap().ts)
        .unwrap()
        .with_timezone(&chrono::Local)
        .hour();

    // Per-hour: (total active ms, ms per project)
    let mut hours: HashMap<u32, (i64, HashMap<String, i64>)> = HashMap::new();
    for e in events {
        let h = chrono::DateTime::from_timestamp_millis(e.ts)
            .unwrap()
            .with_timezone(&chrono::Local)
            .hour();
        let entry = hours.entry(h).or_insert((0, HashMap::new()));
        entry.0 += e.duration;
        let project = find_project_root(&e.pwd)
            .map(|r| {
                std::path::Path::new(&r)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .to_string()
            })
            .unwrap_or_else(|| {
                std::path::Path::new(&e.pwd)
                    .file_name()
                    .map(|f| f.to_string_lossy().to_string())
                    .unwrap_or_else(|| "other".to_string())
            });
        *entry.1.entry(project).or_insert(0) += e.duration;
    }

    const BAR_WIDTH: usize = 30; // 1 char = 2 min

    for h in first_hour..=last_hour {
        if let Some((active_ms, by_project)) = hours.get(&h) {
            let active_secs = active_ms / 1000;
            let mins = (active_secs / 60).min(60) as usize;
            let filled = (mins * BAR_WIDTH / 60).min(BAR_WIDTH);
            let bar = format!("{}{}", "█".repeat(filled), "░".repeat(BAR_WIDTH - filled));

            let top_project = by_project
                .iter()
                .max_by_key(|(_, v)| *v)
                .map(|(k, _)| k.as_str())
                .unwrap_or("other");
            let total_mins = active_secs / 60;
            let duration_str = if total_mins >= 60 {
                format!("{}h{:02}", total_mins / 60, total_mins % 60)
            } else {
                format!("{}m", total_mins)
            };
            println!("  {:02}  {}  {} ({})", h, bar, top_project, duration_str);
        } else {
            println!("  {:02}  {}  idle", h, "░".repeat(BAR_WIDTH));
        }
    }
    println!();
}

fn print_help() {
    println!("Usage: recap [options]");
    println!();
    println!("Options:");
    println!("  (no args)              Show yesterday's activity (default)");
    println!("  --yesterday            Show yesterday's activity");
    println!("  --today                Show today's activity");
    println!("  --date <YYYY-MM-DD>    Show activity for a specific date");
    println!("  --timeline             Hour-by-hour timeline for yesterday");
    println!("  --timeline --today     Hour-by-hour timeline for today");
    println!("  --timeline --date X    Hour-by-hour timeline for a specific date");
    println!("  --stats                Show this week's stats");
    println!("  --week <n>             Show stats for n weeks ago");
    println!("  --search <query>       Search command history");
    println!("  --project <name>       Filter by project");
    println!("  --prune <days>         Delete events older than N days (default: 90)");
    println!("  --import               Import from ~/.zsh_history");
    println!("  --install              Auto-setup shell integration (zsh, bash, fish)");
    println!("  --help, -h             Show this help");
}

// ── Aliases ───────────────────────────────────────────────────────────────────

fn load_aliases() -> HashMap<String, String> {
    let home = std::env::var("HOME").unwrap_or_default();
    let path = std::path::Path::new(&home).join(".config/recap/aliases.toml");

    if !path.exists() {
        return default_aliases();
    }

    let content = fs::read_to_string(&path).unwrap_or_default();
    let parsed: toml::Value = content
        .parse()
        .unwrap_or(toml::Value::Table(Default::default()));

    let mut map = default_aliases();
    if let Some(aliases) = parsed.get("aliases").and_then(|v| v.as_table()) {
        for (k, v) in aliases {
            if let Some(s) = v.as_str() {
                map.insert(k.clone(), s.to_string());
            }
        }
    }
    map
}

fn default_aliases() -> HashMap<String, String> {
    let mut m = HashMap::new();
    for (k, v) in [
        ("g", "git"),
        ("ga", "git add"),
        ("gc", "git commit"),
        ("gp", "git push"),
        ("gl", "git pull"),
        ("gst", "git status"),
        ("gd", "git diff"),
        ("gco", "git checkout"),
        ("gb", "git branch"),
        ("nv", "nvim"),
        ("v", "vim"),
        ("cb", "cargo build"),
        ("cr", "cargo run"),
        ("ct", "cargo test"),
    ] {
        m.insert(k.to_string(), v.to_string());
    }
    m
}

fn classify<'a>(cmd: &'a str, aliases: &'a HashMap<String, String>) -> &'a str {
    let bin = cmd.split_whitespace().next().unwrap_or("");
    let resolved = aliases.get(bin).map(|s| s.as_str()).unwrap_or(bin);
    if EDITORS.contains(&resolved) {
        "edit"
    } else if VIEWERS.contains(&resolved) {
        "view"
    } else {
        "run"
    }
}

// ── Shell integration ─────────────────────────────────────────────────────────

fn install_shell_integration_auto() -> Result<(), Box<dyn std::error::Error>> {
    let shell = std::env::var("SHELL").unwrap_or_default();

    if shell.contains("zsh") {
        install_zsh()
    } else if shell.contains("bash") {
        install_bash()
    } else if shell.contains("fish") {
        install_fish()
    } else {
        println!("Shell not recognised: {}", shell);
        println!("Supported shells: zsh, bash, fish");
        Ok(())
    }
}

fn install_zsh() -> Result<(), Box<dyn std::error::Error>> {
    let config_dir = dirs::config_dir().unwrap().join("recap");
    fs::create_dir_all(&config_dir)?;
    let hooks_path = config_dir.join("hooks.zsh");
    fs::write(&hooks_path, HOOKS_ZSH_CONTENT)?;
    println!("✓ Hooks written to {}", hooks_path.display());

    let zshrc = dirs::home_dir().unwrap().join(".zshrc");
    if !zshrc.exists() {
        fs::write(&zshrc, "")?;
    }
    let existing = fs::read_to_string(&zshrc)?;
    let line = "source ~/.config/recap/hooks.zsh";
    if existing.contains(line) {
        println!("✓ Already present in ~/.zshrc");
    } else {
        let mut f = fs::OpenOptions::new().append(true).open(&zshrc)?;
        writeln!(&mut f, "\n{}", line)?;
        println!("✓ Added to ~/.zshrc");
        println!("→ Run: source ~/.zshrc");
    }
    Ok(())
}

fn install_bash() -> Result<(), Box<dyn std::error::Error>> {
    let config_dir = dirs::config_dir().unwrap().join("recap");
    fs::create_dir_all(&config_dir)?;
    let hooks_path = config_dir.join("hooks.bash");
    fs::write(&hooks_path, HOOKS_BASH_CONTENT)?;
    println!("✓ Hooks written to {}", hooks_path.display());

    let bashrc = dirs::home_dir().unwrap().join(".bashrc");
    if !bashrc.exists() {
        fs::write(&bashrc, "")?;
    }
    let existing = fs::read_to_string(&bashrc)?;
    let line = "source ~/.config/recap/hooks.bash";
    if existing.contains(line) {
        println!("✓ Already present in ~/.bashrc");
    } else {
        let mut f = fs::OpenOptions::new().append(true).open(&bashrc)?;
        writeln!(&mut f, "\n{}", line)?;
        println!("✓ Added to ~/.bashrc");
        println!("→ Run: source ~/.bashrc");
    }
    Ok(())
}

fn install_fish() -> Result<(), Box<dyn std::error::Error>> {
    let fish_conf_d = dirs::config_dir().unwrap().join("fish/conf.d");
    fs::create_dir_all(&fish_conf_d)?;
    let hooks_path = fish_conf_d.join("recap.fish");
    fs::write(&hooks_path, HOOKS_FISH_CONTENT)?;
    println!("✓ Hooks written to {}", hooks_path.display());
    println!("→ Restart fish or run: source {}", hooks_path.display());
    Ok(())
}

// ── Import / prune ────────────────────────────────────────────────────────────

fn import_zsh_history(conn: &Connection) -> Result<usize> {
    let home = std::env::var("HOME").unwrap_or_default();
    let path = std::path::Path::new(&home).join(".zsh_history");
    if !path.exists() {
        println!("No ~/.zsh_history found.");
        return Ok(0);
    }

    let file = File::open(&path).unwrap();
    let reader = BufReader::new(file);

    let mut stmt = conn.prepare(
        "INSERT OR IGNORE INTO events (ts, pwd, cmd, exit_code, duration)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;

    let mut count = 0;
    for line in reader.lines().flatten() {
        if let Some(rest) = line.strip_prefix(": ") {
            let parts: Vec<&str> = rest.splitn(2, ';').collect();
            if parts.len() == 2 {
                let meta: Vec<&str> = parts[0].splitn(2, ':').collect();
                let ts: i64 = meta[0].trim().parse::<i64>().unwrap_or(0) * 1000;
                let cmd = parts[1].trim();
                if ts > 0 && !cmd.is_empty() && !should_filter_command(cmd) {
                    stmt.execute(rusqlite::params![ts, home.as_str(), sanitize_command(cmd), 0, 0])?;
                    count += 1;
                }
            }
        }
    }

    Ok(count)
}

fn import_bash_history(conn: &Connection) -> Result<usize> {
    let home = std::env::var("HOME").unwrap_or_default();
    let path = std::path::Path::new(&home).join(".bash_history");
    if !path.exists() {
        println!("No ~/.bash_history found.");
        return Ok(0);
    }

    let file = File::open(&path).unwrap();
    let reader = BufReader::new(file);

    let mut stmt = conn.prepare(
        "INSERT OR IGNORE INTO events (ts, pwd, cmd, exit_code, duration)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;

    let mut count = 0;
    // Bash history may have optional `#<timestamp>` lines before each command
    // (set via HISTTIMEFORMAT). If absent, ts stays 0 for that entry.
    let mut pending_ts: i64 = 0;

    for line in reader.lines().flatten() {
        if let Some(ts_str) = line.strip_prefix('#') {
            if let Ok(ts) = ts_str.trim().parse::<i64>() {
                pending_ts = ts * 1000;
                continue;
            }
        }
        let cmd = line.trim();
        if !cmd.is_empty() && !should_filter_command(cmd) {
            stmt.execute(rusqlite::params![pending_ts, home.as_str(), sanitize_command(cmd), 0, 0])?;
            count += 1;
        }
        pending_ts = 0;
    }

    Ok(count)
}

fn import_fish_history(conn: &Connection) -> Result<usize> {
    let home = std::env::var("HOME").unwrap_or_default();
    // Fish stores history at ~/.local/share/fish/fish_history (XDG_DATA_HOME/fish/fish_history)
    let path = dirs::data_dir()
        .unwrap_or_else(|| std::path::PathBuf::from(format!("{}/.local/share", home)))
        .join("fish/fish_history");

    if !path.exists() {
        println!("No fish history found at {}.", path.display());
        return Ok(0);
    }

    let file = File::open(&path).unwrap();
    let reader = BufReader::new(file);

    let mut stmt = conn.prepare(
        "INSERT OR IGNORE INTO events (ts, pwd, cmd, exit_code, duration)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;

    // Fish history YAML-ish format:
    //   - cmd: git status
    //     when: 1712345678
    let mut count = 0;
    let mut current_cmd: Option<String> = None;
    let mut current_ts: i64 = 0;

    for line in reader.lines().flatten() {
        if let Some(cmd) = line.strip_prefix("- cmd: ") {
            if let Some(c) = current_cmd.take() {
                if !should_filter_command(&c) {
                    stmt.execute(rusqlite::params![current_ts, home.as_str(), sanitize_command(&c), 0, 0])?;
                    count += 1;
                }
            }
            current_cmd = Some(cmd.trim().to_string());
            current_ts = 0;
        } else if let Some(ts_str) = line.strip_prefix("  when: ").or_else(|| line.strip_prefix("   when: ")) {
            if let Ok(ts) = ts_str.trim().parse::<i64>() {
                current_ts = ts * 1000;
            }
        }
    }
    if let Some(c) = current_cmd {
        if !should_filter_command(&c) {
            stmt.execute(rusqlite::params![current_ts, home.as_str(), sanitize_command(&c), 0, 0])?;
            count += 1;
        }
    }

    Ok(count)
}

fn import_history(conn: &Connection) -> Result<usize, Box<dyn std::error::Error>> {
    let shell = std::env::var("SHELL").unwrap_or_default();
    let n = if shell.contains("zsh") {
        import_zsh_history(conn)?
    } else if shell.contains("bash") {
        import_bash_history(conn)?
    } else if shell.contains("fish") {
        import_fish_history(conn)?
    } else {
        // Unknown shell: try all three
        import_zsh_history(conn).unwrap_or(0)
            + import_bash_history(conn).unwrap_or(0)
            + import_fish_history(conn).unwrap_or(0)
    };
    Ok(n)
}

fn prune_events(conn: &Connection, days: i64) -> Result<usize, Box<dyn std::error::Error>> {
    let cutoff =
        (chrono::Local::now() - chrono::Duration::days(days)).timestamp_millis();
    let deleted = conn.execute("DELETE FROM events WHERE ts < ?1", [cutoff])?;
    Ok(deleted)
}

// ── Utilities ─────────────────────────────────────────────────────────────────

fn find_project_root(pwd: &str) -> Option<String> {
    let mut path = std::path::Path::new(pwd);
    loop {
        if path.join(".git").exists() {
            return Some(path.to_string_lossy().to_string());
        }
        path = path.parent()?;
    }
}

fn is_database_empty(conn: &Connection) -> Result<bool, Box<dyn std::error::Error>> {
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM events", [], |row| row.get(0))?;
    Ok(count == 0)
}

fn print_first_run_message() {
    println!("  Welcome to recap!");
    println!();
    println!("  To get started, run:");
    println!("    recap --install");
    println!();
    println!("  Then import your existing shell history:");
    println!("    recap --import");
    println!();
    println!("  recap will silently record your terminal activity.");
    println!("  Run \"recap\" tomorrow morning to see your first summary.");
}

// ── Main ──────────────────────────────────────────────────────────────────────

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = recap_dir();
    let conn = init_db(&dir)?;
    let imported = flush_events(&conn, &dir)?;
    if imported > 0 {
        eprintln!("✓ {} new commands recorded", imported);
    }

    let args: Vec<String> = std::env::args().collect();

    match args.get(1).map(|s| s.as_str()) {
        Some("--stats") => {
            let events = load_week_offset(&conn, 0)?;
            print_stats(&events, 0);
        }
        Some("--import") => {
            let n = import_history(&conn)?;
            println!("✓ {} commands imported", n);
        }
        Some("--timeline") => {
            let events = match args.get(2).map(|s| s.as_str()) {
                Some("--today") => load_today(&conn)?,
                Some("--date") => match args.get(3) {
                    Some(s) => match chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d") {
                        Ok(date) => load_date(&conn, date)?,
                        Err(_) => {
                            println!("Invalid date format. Expected YYYY-MM-DD.");
                            return Ok(());
                        }
                    },
                    None => {
                        println!("Usage: recap --timeline --date <YYYY-MM-DD>");
                        return Ok(());
                    }
                },
                _ => load_yesterday(&conn)?,
            };
            print_timeline(&events);
        }
        Some("--today") => {
            let events = load_today(&conn)?;
            print_recap(&events);
        }
        Some("--yesterday") => {
            let events = load_yesterday(&conn)?;
            print_recap(&events);
        }
        Some("--date") => match args.get(2) {
            Some(s) => match chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d") {
                Ok(date) => {
                    let events = load_date(&conn, date)?;
                    print_recap(&events);
                }
                Err(_) => println!("Invalid date format. Expected YYYY-MM-DD."),
            },
            None => println!("Usage: recap --date <YYYY-MM-DD>"),
        },
        Some("--week") => {
            let weeks: i64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1);
            let events = load_week_offset(&conn, weeks)?;
            print_stats(&events, weeks);
        }
        Some("--search") => {
            if let Some(query) = args.get(2) {
                let events = load_search(&conn, query)?;
                print_search(&events, query);
            } else {
                println!("Usage: recap --search <query>");
            }
        }
        Some("--project") => {
            if let Some(project) = args.get(2) {
                let events = load_project(&conn, project)?;
                print_recap(&events);
            } else {
                println!("Usage: recap --project <name>");
            }
        }
        Some("--prune") => {
            let days: i64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(90);
            let deleted = prune_events(&conn, days)?;
            println!("✓ Deleted {} events older than {} days", deleted, days);
        }
        Some("--install") => {
            install_shell_integration_auto()?;
        }
        Some("--help") | Some("-h") => {
            print_help();
        }
        _ => {
            if is_database_empty(&conn)? {
                print_first_run_message();
            } else {
                let events = load_yesterday(&conn)?;
                print_recap(&events);
            }
        }
    }

    Ok(())
}
