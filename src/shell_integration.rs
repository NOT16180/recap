use dirs::data_dir;
use lazy_static::lazy_static;
use regex::Regex;
use std::fs;
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::{Arc, Mutex};

pub fn generate_shell_integration(shell: &str) -> Result<String, Box<dyn std::error::Error>> {
    match shell {
        "bash" => Ok(generate_bash_integration()),
        "zsh" => Ok(generate_zsh_integration()),
        "fish" => Ok(generate_fish_integration()),
        _ => Err("Unsupported shell".into()),
    }
}

fn generate_bash_integration() -> String {
    r#"
# recap bash integration
RECAP_START_TIME=0

recap_preexec() {
    RECAP_START_TIME=$(date +%s%3N)
}

recap_precmd() {
    local exit_code=$?
    local end_time=$(date +%s%3N)
    local duration=$((end_time - RECAP_START_TIME))
    
    if [ $RECAP_START_TIME -ne 0 ] && [ $duration -ge 100 ]; then
        # Resolve aliases to actual commands before logging
        local resolved_cmd=$(resolve_alias "$BASH_COMMAND")
        # Write directly to TSV file
        "$RECAP_BIN" --tsv-write "$resolved_cmd" "$PWD" $exit_code $duration &
    fi
    RECAP_START_TIME=0
}

trap 'recap_preexec' DEBUG
PROMPT_COMMAND="recap_precmd;$PROMPT_COMMAND"

# Resolve bash aliases
resolve_alias() {
    local cmd="$1"
    local first_word="${cmd%% *}"
    local rest="${cmd#$first_word}"
    
    # Check if it's an alias
    if type -t "$first_word" 2>/dev/null | grep -q alias; then
        local aliased_cmd=$(alias "$first_word" | sed "s/^alias $first_word='\(.*\)'$/\\1/")
        echo "$aliased_cmd$rest"
    else
        echo "$cmd"
    fi
}

# Find recap binary
RECAP_BIN="$(which recap 2>/dev/null || echo recap)"
export RECAP_BIN
"#
    .to_string()
}

fn generate_zsh_integration() -> String {
    r#"
# recap zsh integration
recap_preexec() {
    local cmd="$1"
    local start=$(date +%s%3N)
    eval "$cmd"
    local exit_code=$?
    local end=$(date +%s%3N)
    local duration=$((end - start))
    
    if [ $duration -ge 100 ]; then
        # Resolve zsh aliases before logging
        local resolved_cmd=$(resolve_zsh_alias "$cmd")
        "$RECAP_BIN" --tsv-write "$resolved_cmd" "$PWD" $exit_code $duration &
    fi
}

# Resolve zsh aliases
resolve_zsh_alias() {
    local cmd="$1"
    local first_word="${cmd%% *}"
    local rest="${cmd#$first_word}"
    
    # Check if it's an alias
    if [[ "$(type -w $first_word)" == *"alias"* ]]; then
        local aliased_cmd="${$(alias $first_word)#*=}"
        aliased_cmd="${aliased_cmd%\"}"
        aliased_cmd="${aliased_cmd#\"}"
        aliased_cmd="${aliased_cmd%\'}"
        aliased_cmd="${aliased_cmd#\'}"
        echo "$aliased_cmd$rest"
    else
        echo "$cmd"
    fi
}

# Find recap binary
RECAP_BIN="$(which recap 2>/dev/null || echo recap)"
export RECAP_BIN

autoload -Uz add-zsh-hook
add-zsh-hook preexec recap_preexec
"#
    .to_string()
}

fn generate_fish_integration() -> String {
    r#"
# recap fish integration
function recap_preexec --on-event fish_preexec
    set -g recap_start_time (date +%s%3N)
end

function recap_postexec --on-event fish_postexec
    set exit_code $status
    set end_time (date +%s%3N)
    set duration (math $end_time - $recap_start_time)
    
    if test $recap_start_time -ne 0 -a $duration -ge 100
        # Resolve fish aliases before logging
        set resolved_cmd (resolve_fish_alias "$argv")
        "$RECAP_BIN" --tsv-write "$resolved_cmd" "$PWD" $exit_code $duration &
    end
    set -e recap_start_time
end

# Resolve fish aliases
function resolve_fish_alias
    set cmd "$argv"
    set first_word (echo "$cmd" | cut -d' ' -f1)
    set rest (echo "$cmd" | cut -d' ' -f2-)
    
    # Check if it's an alias
    if functions -q "$first_word"
        set aliased_cmd (functions "$first_word" | grep "^function" | head -1 | sed 's/.* \(.*\)$/\\1/' | tr -d '\n')
        echo "$aliased_cmd $rest"
    else
        echo "$cmd"
    end
end

# Find recap binary
set -gx RECAP_BIN (which recap 2>/dev/null; or echo recap)
"#
    .to_string()
}

pub fn install_shell_integration(shell: &str) -> Result<(), Box<dyn std::error::Error>> {
    let integration = generate_shell_integration(shell)?;

    let shell_config = match shell {
        "bash" => dirs::home_dir().unwrap().join(".bashrc"),
        "zsh" => dirs::home_dir().unwrap().join(".zshrc"),
        "fish" => dirs::config_dir().unwrap().join("fish/config.fish"),
        _ => return Err("Unsupported shell".into()),
    };

    // Check if already installed
    let existing_content = std::fs::read_to_string(&shell_config).unwrap_or_default();
    if existing_content.contains("recap") {
        println!("recap integration already installed for {}", shell);
        return Ok(());
    }

    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(shell_config)?;

    std::io::Write::write_all(&mut file, integration.as_bytes())?;

    println!(
        "recap integration installed for {}. Please restart your shell.",
        shell
    );
    Ok(())
}

fn should_filter_command(cmd: &str) -> bool {
    let sensitive_patterns = [
        // Credentials and secrets
        "password",
        "passwd",
        "pwd=",
        "-p ",
        "--password",
        "secret",
        "token",
        "key",
        "credential",
        "auth",
        "api[_-]?key",
        "access[_-]?key",
        "secret[_-]?key",
        "aws_access",
        "aws_secret",
        "azure",
        "gcp",
        "google",
        // Database connections
        "database",
        "mysql",
        "psql",
        "postgres",
        "mongo",
        "redis",
        "-h ",
        "--host",
        "-u ",
        "--user",
        "-d ",
        "--database",
        // Security operations
        "ssh-add",
        "ssh-keygen",
        "gpg",
        "openssl",
        "certificate",
        "ssl",
        "tls",
        "private[_-]?key",
        // Network with auth
        "curl.*--user",
        "wget.*--user",
        "--user",
        "--auth",
        "ftp.*user",
        "scp.*user",
        // Cloud provider secrets
        "kubeconfig",
        "kubectl.*config",
        "docker.*login",
        "heroku.*api[_-]?key",
        "digitalocean.*token",
        // Environment variables with sensitive data
        "export.*=",
        "set.*=",
        "pass|token|key|secret",
        // File operations with sensitive files
        "cat.*(env|key|pem|ppk|pkcs|p12|pfx)",
        "less.*(env|key|pem)",
        "vim.*(env|key|pem)",
        "nano.*(env|key|pem)",
        // Git with credentials
        "git.*config.*--global",
        "git.*credential",
        "git.*remote.*set-url.*http[s]?://.*@",
        // System credentials
        "su ",
        "sudo ",
        "passwd",
        "chpasswd",
        "vault",
        "kinit",
        "keychain",
        // Cryptocurrency
        "wallet",
        "bitcoin",
        "ethereum",
        "crypto",
        "private[_-]?key",
        "seed[_-]?phrase",
    ];

    let lower_cmd = cmd.to_lowercase();

    // First check exact matches for common sensitive commands
    let first_word = lower_cmd.split_whitespace().next().unwrap_or("");
    let sensitive_commands = [
        "passwd",
        "ssh-add",
        "gpg",
        "kinit",
        "vault",
        "aws",
        "az",
        "gcloud",
        "kubectl",
        "docker-login",
    ];

    if sensitive_commands.contains(&first_word) {
        return true;
    }

    // Then check for patterns in the full command
    sensitive_patterns.iter().any(|pattern| {
        if pattern.contains('*') || pattern.contains(".*") {
            // Use regex for complex patterns
            Regex::new(pattern).unwrap().is_match(&lower_cmd)
        } else {
            lower_cmd.contains(pattern)
        }
    })
}

fn sanitize_command(cmd: &str) -> String {
    let mut sanitized = cmd.to_string();

    let patterns = [
        (r"--password[= ]\S+", "--password=***"),
        (r"-p[= ]\S+", "-p ***"),
        (r"--user[= ]\S+", "--user=***"),
        (r"-u[= ]\S+", "-u ***"),
        (r"--token[= ]\S+", "--token=***"),
        (r"--key[= ]\S+", "--key=***"),
    ];

    for (pattern, replacement) in patterns {
        sanitized = Regex::new(pattern)
            .unwrap()
            .replace_all(&sanitized, replacement)
            .to_string();
    }

    sanitized
}

pub fn write_to_tsv(
    cmd: &str,
    pwd: &str,
    exit_code: i32,
    duration: i64,
) -> Result<(), Box<dyn std::error::Error>> {
    if should_filter_command(cmd) {
        return Ok(());
    }

    let events_dir = recap_data_dir();
    let tsv_path = events_dir.join("events.tsv");

    // Acquire lock for concurrent access
    let _lock = TSV_LOCK.lock().unwrap();

    let mut file = OpenOptions::new()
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

lazy_static! {
    static ref TSV_LOCK: Arc<Mutex<()>> = Arc::new(Mutex::new(()));
}

fn recap_data_dir() -> std::path::PathBuf {
    let mut path = data_dir().expect("no data dir");
    path.push("recap");
    fs::create_dir_all(&path).ok();
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_filter_sensitive_commands() {
        // Test password-related commands
        assert!(should_filter_command("mysql -u root -p mypassword"));
        assert!(should_filter_command("curl --user admin:secret"));
        assert!(should_filter_command("export PASSWORD=123"));
        assert!(should_filter_command("aws configure --secret-key abc"));

        // Test database connections
        assert!(should_filter_command("psql -h localhost -U user"));
        assert!(should_filter_command("mysql --host=db --user=admin"));

        // Test security operations
        assert!(should_filter_command("ssh-add ~/.ssh/id_rsa"));
        assert!(should_filter_command("gpg --import key.pem"));

        // Test sensitive file operations
        assert!(should_filter_command("cat .env"));
        assert!(should_filter_command("vim config.key"));
        assert!(should_filter_command("nano secrets.pem"));

        // Test git with credentials
        assert!(should_filter_command(
            "git config --global credential.helper"
        ));

        // Test normal commands (should not filter)
        assert!(!should_filter_command("ls -la"));
        assert!(!should_filter_command("git status"));
        assert!(!should_filter_command("cargo build"));
        assert!(!should_filter_command("echo hello"));
    }

    #[test]
    fn test_sanitize_command() {
        // Test password sanitization
        assert_eq!(
            sanitize_command("mysql -u root -p mypassword"),
            "mysql -u *** -p ***"
        );
        assert_eq!(
            sanitize_command("curl --user=admin:secret"),
            "curl --user=***"
        );
        assert_eq!(
            sanitize_command("psql --password=123 --host=localhost"),
            "psql --password=*** --host=localhost"
        );

        // Test token sanitization
        assert_eq!(sanitize_command("curl --token=abc123"), "curl --token=***");
        assert_eq!(sanitize_command("wget --key=secret"), "wget --key=***");

        // Test normal commands (should not change)
        assert_eq!(
            sanitize_command("git commit -m 'message'"),
            "git commit -m 'message'"
        );
        assert_eq!(sanitize_command("ls -la"), "ls -la");
    }
}
