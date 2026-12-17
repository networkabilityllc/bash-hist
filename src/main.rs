mod app;
mod db;
mod highlight;
mod input;
mod ui;

use std::ffi::OsString;
use std::io::{IsTerminal, Read};
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use clap::{Parser, Subcommand};

/// Browse, search, and run commands from bash history.
#[derive(Parser)]
#[command(name = "bash-hist", version)]
struct Args {
    /// SQLite database path (default: $BASH_HIST_DB, else ~/.local/share/bash-hist/history.sqlite3)
    #[arg(long, global = true)]
    db: Option<PathBuf>,

    /// With no subcommand, open the history browser.
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Print the shell integration; load it with: eval "$(bash-hist init bash)"
    Init {
        /// Shell to print the integration for (only bash for now)
        #[arg(value_parser = ["bash"])]
        shell: String,
    },

    /// Record commands (called by the shell integration)
    Record {
        /// Exit code of the (last) command
        #[arg(long)]
        exit: Option<i32>,

        /// Directory the command was typed in
        #[arg(long)]
        cwd: Option<OsString>,

        /// Shell session identifier
        #[arg(long)]
        session: Option<String>,

        /// When the command started, in seconds since 1970 (default: now)
        #[arg(long)]
        started: Option<i64>,

        /// When the (last) command finished, in seconds since 1970
        #[arg(long)]
        finished: Option<i64>,

        /// Read `history N` output from stdin (HISTTIMEFORMAT=$'\x1f%s\x1f ')
        /// and record every entry in it
        #[arg(long, conflicts_with = "started")]
        stdin: bool,

        /// The command line, exactly as run
        #[arg(last = true, required_unless_present = "stdin")]
        command: Vec<OsString>,
    },

    /// Import a bash history file (default: ~/.bash_history) into the database
    Import {
        /// History file to read (default: $HISTFILE, else ~/.bash_history)
        file: Option<PathBuf>,

        /// Import a file again even though it was imported before. Commands
        /// with timestamps that are already in the database are skipped;
        /// commands without timestamps can't be matched and are skipped too.
        #[arg(long)]
        again: bool,

        /// Remove everything imported for this user and host before importing,
        /// then import fresh. Commands recorded by the shell are kept.
        #[arg(long, conflicts_with = "again")]
        redo: bool,
    },

    /// Print the most recent runs as plain text
    List {
        /// How many runs to show
        #[arg(short = 'n', long, default_value_t = 20)]
        limit: i64,
    },

    /// Open the history browser (the default)
    Menu {
        /// Start with this search (the shell passes what is on the prompt)
        #[arg(long, default_value = "")]
        query: String,

        /// Directory for the "this directory" filter (default: current directory)
        #[arg(long)]
        cwd: Option<OsString>,

        /// Write the choice here as "run" or "insert", a newline, then the
        /// command, instead of printing it (used by the shell integration)
        #[arg(long)]
        result: Option<PathBuf>,

        /// Write commands deleted in the browser here, each ended by a NUL
        /// byte, so the shell can drop them from its memory too
        #[arg(long)]
        deleted: Option<PathBuf>,

        /// Bash history file to delete lines from (default: $HISTFILE, else ~/.bash_history)
        #[arg(long)]
        histfile: Option<PathBuf>,
    },

    /// Remove deleted commands from a bash history file (used by the shell
    /// integration after it has saved the session's lines)
    #[command(hide = true)]
    Scrub {
        /// Bash history file to clean
        #[arg(long)]
        histfile: PathBuf,

        /// File of NUL-terminated commands, as written by `menu --deleted`
        #[arg(long)]
        commands: PathBuf,
    },

    /// Print the history numbers of entries matching deleted commands
    /// (used by the shell integration)
    #[command(hide = true)]
    HistoryMatch {
        /// File of NUL-terminated commands, as written by `menu --deleted`
        #[arg(long)]
        commands: PathBuf,
    },
}

fn main() -> db::Result<()> {
    let args = Args::parse();
    let command = args.command.unwrap_or(Command::Menu {
        query: String::new(),
        cwd: None,
        result: None,
        deleted: None,
        histfile: None,
    });
    match command {
        Command::Init { .. } => {
            print!("{}", init_bash()?);
            Ok(())
        }
        Command::Record {
            exit,
            cwd,
            session,
            started,
            finished,
            stdin,
            command,
        } => {
            let finished = finished.map(epoch).transpose()?;
            let cwd = cwd.map(|dir| dir.to_string_lossy().into_owned());

            // (start time, command) for each run to record, oldest first.
            let mut entries: Vec<(DateTime<Utc>, String)> = Vec::new();
            if stdin {
                let mut text = Vec::new();
                std::io::stdin().read_to_end(&mut text)?;
                let text = String::from_utf8_lossy(&text);
                for entry in db::parse_history(&text) {
                    entries.push((epoch(entry.started)?, entry.command));
                }
            } else {
                // Everything after -- is one command line; join extra words with spaces.
                let text = command
                    .iter()
                    .map(|part| part.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join(" ");
                let started = match started {
                    Some(secs) => epoch(secs)?,
                    None => Utc::now(),
                };
                entries.push((started, text));
            }
            entries.retain(|(_, text)| !text.trim().is_empty());
            if entries.is_empty() {
                return Ok(());
            }

            let mut conn = db::open(&database(args.db)?)?;
            let host_id = db::register_host(&conn, &db::current_host())?;
            let tx = conn.transaction()?;
            let last = entries.len() - 1;
            for (i, (started, text)) in entries.iter().enumerate() {
                // Bash reports only the last command's exit code and finish time.
                let is_last = i == last;
                db::record(
                    &tx,
                    host_id,
                    &db::NewRun {
                        command: text,
                        started: *started,
                        finished: if is_last { finished } else { None },
                        exit_code: if is_last { exit } else { None },
                        cwd: cwd.as_deref(),
                        session: session.as_deref(),
                        source: db::Source::Shell,
                    },
                )?;
            }
            tx.commit()?;
            Ok(())
        }
        Command::Import { file, again, redo } => import(args.db, file, again, redo),
        Command::Scrub { histfile, commands } => {
            for command in read_commands(&commands)? {
                db::remove_from_history_file(&histfile, &command)?;
            }
            Ok(())
        }
        Command::HistoryMatch { commands } => {
            let commands = read_commands(&commands)?;
            let mut history = Vec::new();
            std::io::stdin().read_to_end(&mut history)?;
            let history = String::from_utf8_lossy(&history);
            for number in db::matching_entries(&history, &commands) {
                println!("{number}");
            }
            Ok(())
        }
        Command::List { limit } => {
            let conn = db::open(&database(args.db)?)?;
            for run in db::recent_runs(&conn, limit)?.iter().rev() {
                let exit = run
                    .exit_code
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "-".to_string());
                println!(
                    "{:>6}  {}  exit {:>3}  {:<24}  {}",
                    run.id,
                    run.started_at,
                    exit,
                    run.cwd.as_deref().unwrap_or("-"),
                    run.command.replace('\n', "↵")
                );
            }
            Ok(())
        }
        Command::Menu {
            query,
            cwd,
            result,
            deleted,
            histfile,
        } => {
            if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
                return Err("the history browser needs a terminal".into());
            }
            let cwd = match cwd {
                Some(dir) => dir.to_string_lossy().into_owned(),
                None => std::env::var("PWD")
                    .ok()
                    .filter(|dir| !dir.is_empty())
                    .or_else(|| {
                        std::env::current_dir()
                            .ok()
                            .map(|dir| dir.to_string_lossy().into_owned())
                    })
                    .unwrap_or_default(),
            };
            let conn = db::open(&database(args.db)?)?;
            let host = db::current_host();
            let host_id = db::register_host(&conn, &host)?;
            let label = format!("{}@{}", host.username, host.hostname);
            let histfile = histfile.or_else(default_histfile);
            let (outcome, removed) =
                app::App::new(conn, host_id, label, cwd, histfile).run(query)?;
            if let Some(path) = deleted {
                let mut bytes = Vec::new();
                for command in &removed {
                    bytes.extend_from_slice(command.as_bytes());
                    bytes.push(0);
                }
                std::fs::write(path, bytes)?;
            }

            match (outcome, result) {
                (None, _) => {}
                (Some(outcome), Some(path)) => {
                    let (action, text) = match outcome {
                        app::Outcome::Run(text) => ("run", text),
                        app::Outcome::Insert(text) => ("insert", text),
                    };
                    std::fs::write(path, format!("{action}\n{text}"))?;
                }
                // Run on its own (not from the key binding): the program can't
                // type into the shell, so show the command to copy.
                (Some(app::Outcome::Run(text) | app::Outcome::Insert(text)), None) => {
                    println!("{text}");
                }
            }
            Ok(())
        }
    }
}

/// Commands from a file of NUL-terminated strings.
fn read_commands(path: &std::path::Path) -> db::Result<Vec<String>> {
    let bytes = std::fs::read(path)?;
    Ok(bytes
        .split(|&b| b == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect())
}

/// $HISTFILE, else ~/.bash_history.
fn default_histfile() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("HISTFILE").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(path));
    }
    std::env::var_os("HOME")
        .filter(|p| !p.is_empty())
        .map(|home| PathBuf::from(home).join(".bash_history"))
}

/// Read a history file into the database, once per host and file.
fn import(
    db_arg: Option<PathBuf>,
    file: Option<PathBuf>,
    again: bool,
    redo: bool,
) -> db::Result<()> {
    let path = match file {
        Some(path) => path,
        None => match std::env::var_os("HISTFILE").filter(|p| !p.is_empty()) {
            Some(path) => PathBuf::from(path),
            None => {
                let home = std::env::var_os("HOME")
                    .filter(|p| !p.is_empty())
                    .ok_or("HOME is not set; give the history file's path")?;
                PathBuf::from(home).join(".bash_history")
            }
        },
    };
    let path = std::fs::canonicalize(&path)
        .map_err(|e| format!("{}: {}", path.display(), e))?;
    let key = path.to_string_lossy().into_owned();

    let mut conn = db::open(&database(db_arg)?)?;
    let host_id = db::register_host(&conn, &db::current_host())?;
    if redo {
        let removed = db::remove_imported(&conn, host_id)?;
        println!("Removed {removed} previously imported commands.");
    }
    let previous = db::previous_import(&conn, host_id, &key)?;
    if let Some((when, entries)) = &previous
        && !again
    {
        println!(
            "{} was already imported on {} ({} commands); nothing done.",
            key, when, entries
        );
        println!("Use --again to import it anyway.");
        return Ok(());
    }

    let text = String::from_utf8_lossy(&std::fs::read(&path)?).into_owned();
    let entries = db::parse_history_file(&text);

    // Commands without a timestamp get made-up times next to the dated ones
    // around them, so the file's order is kept. With no dates at all, they end
    // just before the earliest run already recorded.
    let now = Utc::now();
    let fallback = db::earliest_start(&conn, host_id)?
        .map(|t| t.min(now))
        .unwrap_or(now)
        .timestamp();
    let times = db::import_times(&entries, fallback);

    let (mut dated, mut undated, mut skipped) = (0i64, 0i64, 0i64);
    let tx = conn.transaction()?;
    for (entry, secs) in entries.iter().zip(times) {
        let started = epoch(secs)?;
        let source = if entry.started.is_some() {
            if db::run_exists(&tx, host_id, &entry.command, started)? {
                skipped += 1;
                continue;
            }
            db::Source::Imported
        } else {
            // Undated commands can't be matched against what is already
            // there, so a repeat import leaves them out.
            if previous.is_some() {
                skipped += 1;
                continue;
            }
            db::Source::ImportedUndated
        };
        db::record(
            &tx,
            host_id,
            &db::NewRun {
                command: &entry.command,
                started,
                finished: None,
                exit_code: None,
                cwd: None,
                session: None,
                source,
            },
        )?;
        match source {
            db::Source::Imported => dated += 1,
            _ => undated += 1,
        }
    }
    let previously = previous.map(|(_, n)| n).unwrap_or(0);
    db::mark_import(&tx, host_id, &key, previously + dated + undated)?;
    tx.commit()?;

    println!("Imported {} commands from {}", dated + undated, key);
    println!("  {dated} with dates, {undated} without dates, {skipped} skipped as already present");
    Ok(())
}

fn database(arg: Option<PathBuf>) -> db::Result<PathBuf> {
    match arg {
        Some(path) => Ok(path),
        None => db::default_database(),
    }
}

fn epoch(secs: i64) -> db::Result<DateTime<Utc>> {
    DateTime::from_timestamp(secs, 0).ok_or_else(|| format!("bad timestamp: {secs}").into())
}

/// The hook script, pointed at this executable.
fn init_bash() -> db::Result<String> {
    let exe = std::env::current_exe()?;
    let exe = exe.to_string_lossy();
    // Single-quote the path for bash: ' becomes '\''.
    let quoted = format!("'{}'", exe.replace('\'', r"'\''"));
    Ok(include_str!("hook.bash").replace("@BIN@", &quoted))
}
