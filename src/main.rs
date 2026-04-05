use chrono::Datelike;
use chrono::Timelike;
use dirs::data_dir;
use rusqlite::{Connection, Result};
use std::collections::HashMap;
use std::fs;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};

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

fn should_filter_command(cmd: &str) -> bool {
    let words: Vec<&str> = cmd.split_whitespace().collect();

    if let Some(first_word) = words.first() {
        if matches!(
            *first_word,
            "passwd" | "ssh-add" | "gpg" | "kinit" | "vault"
        ) {
            return true;
        }
    }

    let lower_cmd = cmd.to_lowercase();
    if lower_cmd.contains("--password")
        || lower_cmd.contains("--token")
        || lower_cmd.contains("--secret-key")
        || lower_cmd.contains("--aws-secret")
    {
        return true;
    }

    if lower_cmd.contains("git remote set-url")
        && lower_cmd.contains("http://")
        && lower_cmd.contains("@")
    {
        return true;
    }

    false
}

fn sanitize_command(cmd: &str) -> String {
    let mut sanitized = cmd.to_string();

    let patterns = [
        (r"--password[= ]\S+", "--password=***"),
        (r"--token[= ]\S+", "--token=***"),
        (r"--secret-key[= ]\S+", "--secret-key=***"),
    ];

    for (pattern, replacement) in patterns {
        if let Ok(regex) = regex::Regex::new(pattern) {
            sanitized = regex.replace_all(&sanitized, replacement).to_string();
        }
    }

    sanitized
}

fn write_to_tsv(
    cmd: &str,
    pwd: &str,
    exit_code: i32,
    duration: i64,
) -> Result<(), Box<dyn std::error::Error>> {
    if should_filter_command(cmd) {
        return Ok(());
    }

    let events_dir = recap_dir();
    let tsv_path = events_dir.join("events.tsv");

    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(tsv_path)?;

    let timestamp = chrono::Local::now().timestamp_millis();
    let safe_cmd = sanitize_command(cmd);

    writeln!(
        &mut file,
        "{}\t{}\t{}\t{}\t{}",
        timestamp, pwd, safe_cmd, exit_code, duration
    )?;

    Ok(())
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

    let file = File::open(&tsv_path)?;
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
            let sanitized_cmd = sanitize_command(parts[2]);

            if stmt
                .execute(rusqlite::params![ts, parts[1], sanitized_cmd, exit, dur])
                .is_ok()
            {
                count += 1;
            }
        }
    }

    tx.commit()?;
    fs::write(&tsv_path, "").ok();
    Ok(count)
}

fn load_search(conn: &Connection, query: &str) -> Result<Vec<Event>> {
    let mut stmt = conn.prepare(
        "SELECT ts, pwd, cmd, exit_code, duration FROM events
         WHERE cmd LIKE '%' || ?1 || '%'
         ORDER BY ts DESC
         LIMIT 50",
    )?;

    let events = stmt
        .query_map([query], |row: &rusqlite::Row| {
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

fn load_yesterday(conn: &Connection) -> Result<Vec<Event>> {
    let now = chrono::Local::now();
    let yesterday = now.date_naive().pred_opt().unwrap();
    let start = yesterday
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_local_timezone(chrono::Local)
        .unwrap()
        .timestamp_millis();
    let end = yesterday
        .and_hms_opt(23, 59, 59)
        .unwrap()
        .and_local_timezone(chrono::Local)
        .unwrap()
        .timestamp_millis();

    let mut stmt = conn.prepare(
        "SELECT ts, pwd, cmd, exit_code, duration FROM events
         WHERE ts >= ?1 AND ts <= ?2
         ORDER BY ts ASC",
    )?;

    let events = stmt
        .query_map([start, end], |row: &rusqlite::Row| {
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

fn load_today(conn: &Connection) -> Result<Vec<Event>> {
    let now = chrono::Local::now();
    let today = now.date_naive();
    let start = today
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_local_timezone(chrono::Local)
        .unwrap()
        .timestamp_millis();
    let end = today
        .and_hms_opt(23, 59, 59)
        .unwrap()
        .and_local_timezone(chrono::Local)
        .unwrap()
        .timestamp_millis();

    let mut stmt = conn.prepare(
        "SELECT ts, pwd, cmd, exit_code, duration FROM events
         WHERE ts >= ?1 AND ts <= ?2
         ORDER BY ts ASC",
    )?;

    let events = stmt
        .query_map([start, end], |row: &rusqlite::Row| {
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

fn load_week(conn: &Connection) -> Result<Vec<Event>> {
    let now = chrono::Local::now();
    let week_ago = now - chrono::Duration::days(7);
    let start = week_ago.timestamp_millis();
    let end = now.timestamp_millis();

    let mut stmt = conn.prepare(
        "SELECT ts, pwd, cmd, exit_code, duration FROM events
         WHERE ts >= ?1 AND ts <= ?2
         ORDER BY ts ASC",
    )?;

    let events = stmt
        .query_map([start, end], |row: &rusqlite::Row| {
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

fn load_week_offset(conn: &Connection, weeks_ago: i64) -> Result<Vec<Event>> {
    let now = chrono::Local::now();
    let week_start = (now - chrono::Duration::days(weeks_ago * 7 + 6))
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_local_timezone(chrono::Local)
        .unwrap();
    let week_end = (now - chrono::Duration::days(weeks_ago * 7))
        .date_naive()
        .and_hms_opt(23, 59, 59)
        .unwrap()
        .and_local_timezone(chrono::Local)
        .unwrap();
    let start = week_start.timestamp_millis();
    let end = week_end.timestamp_millis();

    let mut stmt = conn.prepare(
        "SELECT ts, pwd, cmd, exit_code, duration FROM events
         WHERE ts >= ?1 AND ts <= ?2
         ORDER BY ts ASC",
    )?;

    let events = stmt
        .query_map([start, end], |row: &rusqlite::Row| {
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

fn load_project(conn: &Connection, project: &str) -> Result<Vec<Event>> {
    let mut stmt = conn.prepare(
        "SELECT ts, pwd, cmd, exit_code, duration FROM events
         WHERE pwd LIKE '%' || ?1 || '%'
         ORDER BY ts DESC",
    )?;

    let events = stmt
        .query_map([project], |row: &rusqlite::Row| {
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

fn extract_file(cmd: &str) -> Option<String> {
    let parts: Vec<&str> = cmd.splitn(2, ' ').collect();
    if parts.len() == 2 && !parts[1].starts_with('-') {
        Some(parts[1].to_string())
    } else {
        None
    }
}

fn compact(cmds: &[String]) -> String {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for c in cmds {
        *counts.entry(c.as_str()).or_insert(0) += 1;
    }
    let mut parts: Vec<String> = counts
        .iter()
        .map(|(cmd, n)| {
            if *n > 1 {
                format!("{} ×{}", cmd, n)
            } else {
                cmd.to_string()
            }
        })
        .collect();
    parts.sort();
    parts.join(" · ")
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
        let hour = e.ts / 3_600_000;
        blocks.entry((hour, &e.pwd)).or_default().push(e);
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
                "edit" => {
                    if let Some(f) = extract_file(&e.cmd) {
                        edited.push(f);
                    }
                }
                "view" => {
                    if let Some(f) = extract_file(&e.cmd) {
                        viewed.push(f);
                    }
                }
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
                "  {:02}h  {}  {}  ({} sec)",
                local_hour, name, short_pwd, duration
            ),
            None => print!("  {:02}h  {}  ({} sec)", local_hour, short_pwd, duration),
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

fn print_stats(events: &[Event]) {
    if events.is_empty() {
        println!("No activity recorded this week.");
        return;
    }

    println!("── recap stats ─────────────────────────────────\n");

    let mut by_day: HashMap<i32, i64> = HashMap::new();
    for e in events {
        let day = chrono::DateTime::from_timestamp_millis(e.ts)
            .unwrap()
            .with_timezone(&chrono::Local)
            .date_naive()
            .num_days_from_ce();
        *by_day.entry(day).or_insert(0) += e.duration;
    }

    println!("  This week");
    let days = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    let now = chrono::Local::now();
    for i in (0..7).rev() {
        let day = now - chrono::Duration::days(i);
        let day_key = day.date_naive().num_days_from_ce();
        let secs = by_day.get(&day_key).cloned().unwrap_or(0) / 1000;
        let hours = secs / 3600;
        let mins = (secs % 3600) / 60;
        let bar_len = (hours as usize * 2).min(12);
        let bar = format!("{}{}", "█".repeat(bar_len), "░".repeat(12 - bar_len));
        let label = days[day.weekday().num_days_from_monday() as usize];
        let today = if i == 0 { "  ← today" } else { "" };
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
        println!("  Errors this week:  {}  (mostly {})", errors, top_err);
    }

    println!();
}

fn print_help() {
    println!("Usage: recap [options]");
    println!();
    println!("Options:");
    println!("                      Show yesterday's activity (default)");
    println!("  --today           Show today's activity");
    println!("  --stats           Show this week's stats");
    println!("  --week <n>        Show stats for n weeks ago");
    println!("  --search <query>  Search command history");
    println!("  --project <name>  Filter by project");
    println!("  --import          Import from ~/.zsh_history");
    println!("  --install         Auto-setup shell integration");
    println!("  --help            Show this help");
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
                if ts > 0 && !cmd.is_empty() {
                    stmt.execute(rusqlite::params![ts, home.as_str(), cmd, 0, 0])?;
                    count += 1;
                }
            }
        }
    }

    Ok(count)
}

fn find_project_root(pwd: &str) -> Option<String> {
    let mut path = std::path::Path::new(pwd);
    loop {
        if path.join(".git").exists() {
            return Some(path.to_string_lossy().to_string());
        }
        path = path.parent()?;
    }
}

fn install_shell_integration_auto() -> Result<(), Box<dyn std::error::Error>> {
    let shell = std::env::var("SHELL").unwrap_or_default();

    if !shell.contains("zsh") {
        println!("Only zsh is supported for now.");
        return Ok(());
    }

    let config_dir = dirs::config_dir().unwrap().join("recap");
    fs::create_dir_all(&config_dir)?;

    let hooks_path = config_dir.join("hooks.zsh");
    fs::write(&hooks_path, HOOKS_ZSH_CONTENT)?;
    println!("✓ Hooks copied to {}", hooks_path.display());

    let zshrc_path = dirs::home_dir().unwrap().join(".zshrc");
    if !zshrc_path.exists() {
        fs::write(&zshrc_path, "")?;
    }

    let existing_content = fs::read_to_string(&zshrc_path)?;
    let source_line = "source ~/.config/recap/hooks.zsh";

    if existing_content.contains(source_line) {
        println!("✓ Already present in ~/.zshrc");
    } else {
        let mut file = fs::OpenOptions::new().append(true).open(&zshrc_path)?;
        writeln!(&mut file, "\n{}", source_line)?;
        println!("✓ Added to ~/.zshrc");
        println!("→ Run: source ~/.zshrc");
    }

    Ok(())
}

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
            let events = load_week(&conn)?;
            print_stats(&events);
        }
        Some("--import") => {
            let n = import_zsh_history(&conn)?;
            println!("✓ {} commands imported from ~/.zsh_history", n);
        }
        Some("--tsv-write") => {
            if args.len() >= 6 {
                let cmd = &args[2];
                let pwd = &args[3];
                let exit_code: i32 = args[4].parse().unwrap_or(0);
                let duration: i64 = args[5].parse().unwrap_or(0);
                if let Err(e) = write_to_tsv(cmd, pwd, exit_code, duration) {
                    eprintln!("Error writing to TSV: {}", e);
                }
            }
        }
        Some("--today") => {
            let events = load_today(&conn)?;
            print_recap(&events);
        }
        Some("--yesterday") => {
            let events = load_yesterday(&conn)?;
            print_recap(&events);
        }
        Some("--week") => {
            let weeks: i64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1);
            let events = load_week_offset(&conn, weeks)?;
            print_stats(&events);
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
