# recap

A command-line terminal session recorder and productivity analyzer. Tracks your shell commands, analyzes your workflow patterns, and provides insights about your coding habits.

## Features

- **Session Recording**: Automatically logs terminal commands with timestamps, working directory, exit codes, and duration
- **Daily Recap**: Shows a structured summary of your day's work grouped by project and time blocks
- **Search History**: Search through your command history by keyword
- **Weekly Stats**: Visual statistics showing your most active hours, top projects, and frequently used commands
- **Project Tracking**: Automatically detects projects using `.git` directories
- **Smart Classification**: Identifies editor vs viewer vs execution commands
- **ZSH History Import**: Optionally import existing history from `~/.zsh_history`

## Installation

```bash
# Clone the repository
git clone https://github.com/your-username/recap.git
cd recap

# Build and install
cargo build --release
cargo install --path .
```

## Usage

```bash
# Default: view yesterday's activities
recap

# View today's activities
recap --today

# View weekly statistics
recap --stats
# Or for a specific week ago
recap --week 2

# Search command history
recap --search "git commit"

# Import from ZSH history
recap --import

# Manually import from TSV file
recap --import-tsv

# View activities for a specific project
recap --project my-project-name

# Install shell integration
recap --install-shell bash  # or zsh, fish

# View shell integration code
recap --shell-integration zsh
```

## Configuration

Create `~/.config/recap/aliases.toml` to define command aliases for better classification:

```toml
[aliases]
g = "git"
nv = "nvim"
v = "vim"
cb = "cargo build"
cr = "cargo run"
ct = "cargo test"
```

## Data Storage

The application stores data in:
- `~/.local/share/recap/recap.db` - SQLite database with all historical data
- `~/.local/share/recap/events.tsv` - TSV file for command recording (automatically imported to SQLite)

Data flows from shell integration → TSV file → SQLite database on each recap command execution

## Shell Integration (Optional)

Recap provides built-in shell integration that automatically resolves aliases and handles command recording. Install it with:

```bash
recap --install-shell bash  # or zsh, fish
```

Or manually add the generated integration to your shell profile:

```bash
# View the integration code for your shell
recap --shell-integration bash
```

The integration automatically:
- Records commands with timestamps, working directory, exit codes, and duration
- Resolves shell aliases to their actual commands
- Filters sensitive commands (passwords, tokens, etc.)
- Writes directly to the TSV file without requiring a background daemon

## Dependencies

- Rust 2024 edition or later
- SQLite3 (via `rusqlite` crate)
- System data directory support (`dirs` crate)
- Chrono for timestamp handling
- Serde for configuration parsing

## License

MIT License - see LICENSE file for details

## Contributing

1. Fork the repository
2. Create a feature branch (`git checkout -b feature/amazing-feature`)
3. Commit your changes (`git commit -m 'Add amazing feature'`)
4. Push to the branch (`git push origin feature/amazing-feature`)
5. Open a Pull Request

## Roadmap

- [ ] Support for more shell types (fish, PowerShell)
- [ ] Web interface for historical data visualization
- [ ] Plugin system for custom analyzers
- [ ] Export functionality (CSV, JSON)
- [ ] Machine learning insights for productivity optimization