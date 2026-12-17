//! SQLite storage: schema, hosts, and the append-only run log.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{Connection, params};

pub type Result<T> = std::result::Result<T, Box<dyn Error>>;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS hosts (
    id INTEGER PRIMARY KEY,
    hostname TEXT NOT NULL,
    username TEXT NOT NULL,
    first_seen TEXT NOT NULL,
    UNIQUE(hostname, username)
);

-- One row per time a command was run. Rows are never changed or removed.
CREATE TABLE IF NOT EXISTS runs (
    id INTEGER PRIMARY KEY,
    host_id INTEGER NOT NULL REFERENCES hosts(id),
    command TEXT NOT NULL,
    started_at TEXT NOT NULL,
    finished_at TEXT,
    exit_code INTEGER,
    cwd TEXT,
    session TEXT,
    source TEXT NOT NULL,
    recorded_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS runs_command ON runs(command);
CREATE INDEX IF NOT EXISTS runs_started ON runs(started_at, id);
CREATE INDEX IF NOT EXISTS runs_host ON runs(host_id, started_at);

-- History files already imported, so an import isn't repeated by accident.
CREATE TABLE IF NOT EXISTS imports (
    host_id INTEGER NOT NULL REFERENCES hosts(id),
    path TEXT NOT NULL,
    imported_at TEXT NOT NULL,
    entries INTEGER NOT NULL,
    PRIMARY KEY(host_id, path)
);

CREATE TRIGGER IF NOT EXISTS runs_no_update BEFORE UPDATE ON runs
BEGIN
    SELECT RAISE(ABORT, 'bash-hist runs are append-only');
END;

CREATE TRIGGER IF NOT EXISTS runs_no_delete BEFORE DELETE ON runs
BEGIN
    SELECT RAISE(ABORT, 'bash-hist runs are append-only');
END;
";

/// The machine and account this program is running as.
pub struct Host {
    pub hostname: String,
    pub username: String,
}

/// How a run came to be in the database.
// Commands run from the menu go back through the prompt and are recorded
// as Shell; Run and Edited are kept for databases shared with other tools.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Typed at the prompt and recorded by the shell hook.
    Shell,
    /// Run unchanged from the bash-hist list.
    Run,
    /// Changed in bash-hist, then run.
    Edited,
    /// Read from a history file that had a timestamp for it.
    Imported,
    /// Read from a history file with no timestamp; the time only keeps order.
    ImportedUndated,
}

/// Source label of runs whose start time is made up.
pub const UNDATED: &str = "import (undated)";

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Shell => "shell",
            Source::Run => "bash-hist (run)",
            Source::Edited => "bash-hist (edited)",
            Source::Imported => "import",
            Source::ImportedUndated => UNDATED,
        }
    }
}

/// One command run, as handed to record().
pub struct NewRun<'a> {
    pub command: &'a str,
    pub started: DateTime<Utc>,
    pub finished: Option<DateTime<Utc>>,
    pub exit_code: Option<i32>,
    pub cwd: Option<&'a str>,
    pub session: Option<&'a str>,
    pub source: Source,
}

/// One row of the run log, as read back.
// Not every field is shown yet.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct Run {
    pub id: i64,
    pub command: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub exit_code: Option<i32>,
    pub cwd: Option<String>,
    pub session: Option<String>,
    pub source: String,
    pub hostname: String,
}

/// ISO 8601 UTC with whole seconds, e.g. 2026-12-16T22:31:00Z.
pub fn stamp(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Secs, true)
}

pub fn now_stamp() -> String {
    stamp(Utc::now())
}

/// $BASH_HIST_DB, else $XDG_DATA_HOME/bash-hist/history.sqlite3,
/// else ~/.local/share/bash-hist/history.sqlite3.
pub fn default_database() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("BASH_HIST_DB").filter(|p| !p.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    let data = match std::env::var_os("XDG_DATA_HOME").filter(|p| !p.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => {
            let home = std::env::var_os("HOME")
                .filter(|p| !p.is_empty())
                .ok_or("HOME is not set; pass --db with a database path")?;
            PathBuf::from(home).join(".local").join("share")
        }
    };
    Ok(data.join("bash-hist").join("history.sqlite3"))
}

/// Open (or create) the database and make sure the schema exists.
pub fn open(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let conn = Connection::open(path)?;
    // Several open shells may record at the same moment: wait for the lock
    // instead of failing, and use WAL so readers never block the writer.
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.execute_batch(SCHEMA)?;
    Ok(conn)
}

/// The machine and user this program is running as.
pub fn current_host() -> Host {
    let hostname = gethostname::gethostname().to_string_lossy().into_owned();
    let username = std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| "unknown".to_string());
    Host { hostname, username }
}

/// Add the host if it is new, and return its id either way.
pub fn register_host(conn: &Connection, host: &Host) -> Result<i64> {
    conn.execute(
        "INSERT INTO hosts(hostname, username, first_seen) VALUES (?1, ?2, ?3)
         ON CONFLICT(hostname, username) DO NOTHING",
        params![host.hostname, host.username, now_stamp()],
    )?;
    let id = conn.query_row(
        "SELECT id FROM hosts WHERE hostname = ?1 AND username = ?2",
        params![host.hostname, host.username],
        |row| row.get(0),
    )?;
    Ok(id)
}

/// Append one run to the log and return its id.
pub fn record(conn: &Connection, host_id: i64, run: &NewRun) -> Result<i64> {
    conn.execute(
        "INSERT INTO runs(host_id, command, started_at, finished_at, exit_code,
                          cwd, session, source, recorded_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            host_id,
            run.command,
            stamp(run.started),
            run.finished.map(stamp),
            run.exit_code,
            run.cwd,
            run.session,
            run.source.label(),
            now_stamp(),
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Which runs the browser shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Every host in the database.
    All,
    /// Only this host.
    Host(i64),
    /// Only this host, and only commands typed in this directory.
    Directory(i64, String),
}

impl Scope {
    fn host(&self) -> Option<i64> {
        match self {
            Scope::All => None,
            Scope::Host(id) | Scope::Directory(id, _) => Some(*id),
        }
    }

    fn directory(&self) -> Option<&str> {
        match self {
            Scope::Directory(_, dir) => Some(dir),
            _ => None,
        }
    }
}

/// One distinct command as shown in the browser, described by its latest run.
#[derive(Clone, Debug)]
pub struct CommandRow {
    pub command: String,
    pub last_started: String,
    pub runs: i64,
    pub last_exit: Option<i32>,
    pub hostname: String,
    pub last_source: String,
}

/// `%term%` with LIKE wildcards escaped.
fn like_pattern(term: &str) -> String {
    format!(
        "%{}%",
        term.replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    )
}

/// Distinct commands in `scope` whose text contains every word of `query`
/// (case-insensitive), most recently run first. An empty query matches all.
pub fn visible_commands(conn: &Connection, query: &str, scope: &Scope) -> Result<Vec<CommandRow>> {
    let terms: Vec<String> = query.split_whitespace().map(like_pattern).collect();
    let mut filter = String::new();
    for i in 0..terms.len() {
        filter.push_str(&format!(" AND r.command LIKE ?{} ESCAPE '\\'", i + 3));
    }
    let sql = format!(
        "WITH matching AS (
             SELECT r.id, r.command, r.started_at, r.exit_code, h.hostname, r.source
             FROM runs r
             JOIN hosts h ON h.id = r.host_id
             WHERE (?1 IS NULL OR r.host_id = ?1)
               AND (?2 IS NULL OR r.cwd = ?2){filter}
         ),
         ranked AS (
             SELECT *,
                    ROW_NUMBER() OVER (PARTITION BY command ORDER BY started_at DESC, id DESC) AS rn,
                    COUNT(*) OVER (PARTITION BY command) AS runs
             FROM matching
         )
         SELECT command, started_at, runs, exit_code, hostname, source
         FROM ranked
         WHERE rn = 1
         ORDER BY started_at DESC, id DESC"
    );
    let mut values: Vec<Box<dyn rusqlite::ToSql>> = vec![
        Box::new(scope.host()),
        Box::new(scope.directory().map(str::to_string)),
    ];
    for term in terms {
        values.push(Box::new(term));
    }
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(
        rusqlite::params_from_iter(values.iter().map(|v| v.as_ref())),
        |row| {
            Ok(CommandRow {
                command: row.get(0)?,
                last_started: row.get(1)?,
                runs: row.get(2)?,
                last_exit: row.get(3)?,
                hostname: row.get(4)?,
                last_source: row.get(5)?,
            })
        },
    )?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn run_from_row(row: &rusqlite::Row) -> rusqlite::Result<Run> {
    Ok(Run {
        id: row.get(0)?,
        command: row.get(1)?,
        started_at: row.get(2)?,
        finished_at: row.get(3)?,
        exit_code: row.get(4)?,
        cwd: row.get(5)?,
        session: row.get(6)?,
        source: row.get(7)?,
        hostname: row.get(8)?,
    })
}

const RUN_COLUMNS: &str = "r.id, r.command, r.started_at, r.finished_at, r.exit_code,
                r.cwd, r.session, r.source, h.hostname";

/// Every run of exactly `command` in `scope`, newest first.
pub fn runs_of(conn: &Connection, command: &str, scope: &Scope) -> Result<Vec<Run>> {
    let sql = format!(
        "SELECT {RUN_COLUMNS}
         FROM runs r
         JOIN hosts h ON h.id = r.host_id
         WHERE r.command = ?1
           AND (?2 IS NULL OR r.host_id = ?2)
           AND (?3 IS NULL OR r.cwd = ?3)
         ORDER BY r.started_at DESC, r.id DESC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(
        params![command, scope.host(), scope.directory()],
        run_from_row,
    )?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// The newest `limit` runs, newest first.
pub fn recent_runs(conn: &Connection, limit: i64) -> Result<Vec<Run>> {
    let sql = format!(
        "SELECT {RUN_COLUMNS}
         FROM runs r
         JOIN hosts h ON h.id = r.host_id
         ORDER BY r.started_at DESC, r.id DESC
         LIMIT ?1"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![limit], run_from_row)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// How many hosts have recorded anything.
pub fn host_count(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COUNT(DISTINCT host_id) FROM runs",
        [],
        |row| row.get(0),
    )?)
}

/// When `path` was imported for this host, and how many entries it gave.
pub fn previous_import(conn: &Connection, host_id: i64, path: &str) -> Result<Option<(String, i64)>> {
    let mut stmt =
        conn.prepare("SELECT imported_at, entries FROM imports WHERE host_id = ?1 AND path = ?2")?;
    let mut rows = stmt.query(params![host_id, path])?;
    match rows.next()? {
        Some(row) => Ok(Some((row.get(0)?, row.get(1)?))),
        None => Ok(None),
    }
}

/// Note that `path` has been imported for this host.
pub fn mark_import(conn: &Connection, host_id: i64, path: &str, entries: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO imports(host_id, path, imported_at, entries) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(host_id, path) DO UPDATE
         SET imported_at = excluded.imported_at, entries = excluded.entries",
        params![host_id, path, now_stamp(), entries],
    )?;
    Ok(())
}

/// The earliest start time recorded for this host, if any.
pub fn earliest_start(conn: &Connection, host_id: i64) -> Result<Option<DateTime<Utc>>> {
    let stamp: Option<String> = conn.query_row(
        "SELECT MIN(started_at) FROM runs WHERE host_id = ?1",
        params![host_id],
        |row| row.get(0),
    )?;
    Ok(stamp
        .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
        .map(|t| t.with_timezone(&Utc)))
}

/// Whether this host already has a run of `command` that started at `started`.
pub fn run_exists(
    conn: &Connection,
    host_id: i64,
    command: &str,
    started: DateTime<Utc>,
) -> Result<bool> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM runs WHERE host_id = ?1 AND command = ?2 AND started_at = ?3",
        params![host_id, command, stamp(started)],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

/// One command read from a history file, with its timestamp if the file had one.
#[derive(Debug, PartialEq, Eq)]
pub struct FileEntry {
    pub started: Option<i64>,
    pub command: String,
}

/// Split a bash history file (~/.bash_history) into commands, the way bash
/// reads it back: every non-empty line is one command, and a "#1734400000"
/// line gives the time of the command on the line after it. Files often mix
/// both, because bash writes timestamps only from sessions where
/// HISTTIMEFORMAT was set.
pub fn parse_history_file(text: &str) -> Vec<FileEntry> {
    let is_stamp = |line: &str| {
        line.len() > 1
            && line.starts_with('#')
            && line[1..].bytes().all(|b| b.is_ascii_digit())
    };
    let mut entries: Vec<FileEntry> = Vec::new();
    let mut pending: Option<i64> = None;
    for line in text.lines() {
        if is_stamp(line) {
            pending = line[1..].parse().ok();
            continue;
        }
        if line.trim().is_empty() {
            continue;
        }
        entries.push(FileEntry {
            started: pending.take(),
            command: line.to_string(),
        });
    }
    entries
}

/// Start times for imported entries, in file order.
///
/// Dated entries keep their own time. An undated entry is placed one second
/// after the dated entry before it (two seconds after for the next undated
/// one, and so on), so the file's order is kept. Undated entries before the
/// first dated one end just before it, or just before `fallback` if the file
/// has no dates at all.
pub fn import_times(entries: &[FileEntry], fallback: i64) -> Vec<i64> {
    let first_dated = entries.iter().find_map(|e| e.started).unwrap_or(fallback);
    let leading = entries.iter().take_while(|e| e.started.is_none()).count() as i64;
    let mut times = Vec::with_capacity(entries.len());
    let mut last: Option<i64> = None;
    let mut step = 0i64;
    for (i, entry) in entries.iter().enumerate() {
        match entry.started {
            Some(secs) => {
                last = Some(secs);
                step = 0;
                times.push(secs);
            }
            None => match last {
                Some(secs) => {
                    step += 1;
                    times.push(secs + step);
                }
                None => times.push(first_dated - leading + i as i64),
            },
        }
    }
    times
}

/// Remove every imported run (dated or not) for this host, and forget which
/// files were imported. Runs recorded by the shell hook are not touched.
/// This is the one place rows leave the run log, so the guard against
/// deletes is lifted for this statement only.
pub fn remove_imported(conn: &Connection, host_id: i64) -> Result<usize> {
    conn.execute_batch("DROP TRIGGER IF EXISTS runs_no_delete;")?;
    let removed = conn.execute(
        "DELETE FROM runs WHERE host_id = ?1 AND source IN ('import', 'import (undated)')",
        params![host_id],
    );
    conn.execute_batch(
        "CREATE TRIGGER IF NOT EXISTS runs_no_delete BEFORE DELETE ON runs
         BEGIN
             SELECT RAISE(ABORT, 'bash-hist runs are append-only');
         END;",
    )?;
    let removed = removed?;
    conn.execute("DELETE FROM imports WHERE host_id = ?1", params![host_id])?;
    Ok(removed)
}

/// One entry of `history` output: when it started and the command text.
#[derive(Debug, PartialEq, Eq)]
pub struct HistoryEntry {
    pub number: u64,
    pub started: i64,
    pub command: String,
}

/// Split the output of `HISTTIMEFORMAT=$'\x1f%s\x1f ' history N` into entries.
///
/// Each entry starts with a line like "  503  \x1f1734400000\x1f git status"
/// (a `*` may follow the number for an edited entry). Lines without that
/// prefix continue the previous entry's command (multi-line commands).
pub fn parse_history(text: &str) -> Vec<HistoryEntry> {
    let mut entries: Vec<HistoryEntry> = Vec::new();
    for line in text.lines() {
        match entry_start(line) {
            Some((number, started, command)) => entries.push(HistoryEntry {
                number,
                started,
                command: command.to_string(),
            }),
            None => {
                if let Some(last) = entries.last_mut() {
                    last.command.push('\n');
                    last.command.push_str(line);
                }
            }
        }
    }
    entries
}

fn entry_start(line: &str) -> Option<(u64, i64, &str)> {
    let rest = line.trim_start_matches(' ');
    let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    if digits == 0 {
        return None;
    }
    let number = rest[..digits].parse().ok()?;
    let rest = &rest[digits..];
    let rest = rest.strip_prefix('*').unwrap_or(rest);
    let rest = rest.trim_start_matches(' ');
    let rest = rest.strip_prefix('\x1f')?;
    let (stamp, command) = rest.split_once('\x1f')?;
    let started = stamp.parse().ok()?;
    Some((number, started, command.strip_prefix(' ').unwrap_or(command)))
}

/// History numbers of the entries whose command is exactly one of
/// `commands`, highest first (the order `history -d` needs, since deleting
/// an entry renumbers the ones after it).
pub fn matching_entries(history: &str, commands: &[String]) -> Vec<u64> {
    let mut numbers: Vec<u64> = parse_history(history)
        .into_iter()
        .filter(|entry| commands.contains(&entry.command))
        .map(|entry| entry.number)
        .collect();
    numbers.sort_unstable_by(|a, b| b.cmp(a));
    numbers
}

/// Delete every run of exactly `command`, on every host, so a secret typed
/// by mistake is gone from the database. Freed pages are overwritten
/// (secure_delete) and the write-ahead log is emptied, so no old copy is
/// left in either file. Returns how many runs were removed.
pub fn delete_command(conn: &Connection, command: &str) -> Result<usize> {
    conn.pragma_update(None, "secure_delete", "ON")?;
    conn.execute_batch("DROP TRIGGER IF EXISTS runs_no_delete;")?;
    let removed = conn.execute("DELETE FROM runs WHERE command = ?1", params![command]);
    conn.execute_batch(
        "CREATE TRIGGER IF NOT EXISTS runs_no_delete BEFORE DELETE ON runs
         BEGIN
             SELECT RAISE(ABORT, 'bash-hist runs are append-only');
         END;",
    )?;
    let removed = removed?;
    // Copy the WAL into the database (where secure_delete has zeroed the old
    // rows) and truncate it, so its older page images are gone too.
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
    Ok(removed)
}

/// Number of runs of exactly `command`, on every host.
pub fn command_runs(conn: &Connection, command: &str) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COUNT(*) FROM runs WHERE command = ?1",
        params![command],
        |row| row.get(0),
    )?)
}

/// Remove every line that is exactly `command` from a bash history file,
/// together with the "#1734400000" timestamp line just before it. The file
/// is rewritten through a temporary file in the same folder, keeping its
/// permissions. Returns how many commands were removed (0 leaves the file
/// untouched).
pub fn remove_from_history_file(path: &Path, command: &str) -> Result<usize> {
    let text = match std::fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e.into()),
    };
    let (kept, removed) = without_command(&text, command);
    if removed == 0 {
        return Ok(0);
    }
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "history".to_string());
    let temp = dir.join(format!(".{name}.bash-hist-{}", std::process::id()));
    std::fs::write(&temp, kept)?;
    if let Ok(meta) = std::fs::metadata(path) {
        let _ = std::fs::set_permissions(&temp, meta.permissions());
    }
    if let Err(e) = std::fs::rename(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(e.into());
    }
    Ok(removed)
}

/// The history file text with every line equal to `command` (and its
/// timestamp line) taken out, and how many were taken out.
fn without_command(text: &str, command: &str) -> (String, usize) {
    let is_stamp = |line: &str| {
        line.len() > 1
            && line.starts_with('#')
            && line[1..].bytes().all(|b| b.is_ascii_digit())
    };
    let mut kept: Vec<&str> = Vec::new();
    let mut removed = 0;
    for line in text.lines() {
        if line == command {
            removed += 1;
            if kept.last().is_some_and(|prev| is_stamp(prev)) {
                kept.pop();
            }
            continue;
        }
        kept.push(line);
    }
    let mut out = kept.join("\n");
    if !kept.is_empty() {
        out.push('\n');
    }
    (out, removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn memory() -> (Connection, i64) {
        let conn = open(Path::new(":memory:")).unwrap();
        let id = register_host(
            &conn,
            &Host {
                hostname: "box1".to_string(),
                username: "tom".to_string(),
            },
        )
        .unwrap();
        (conn, id)
    }

    fn run(command: &str, secs: i64) -> NewRun<'_> {
        NewRun {
            command,
            started: Utc.timestamp_opt(secs, 0).unwrap(),
            finished: Some(Utc.timestamp_opt(secs + 2, 0).unwrap()),
            exit_code: Some(0),
            cwd: Some("/home/tom"),
            session: Some("123-1700000000"),
            source: Source::Shell,
        }
    }

    #[test]
    fn newest_first_by_start_time() {
        let (conn, host) = memory();
        // Recorded out of order, as background writers can be.
        record(&conn, host, &run("second", 1_700_000_010)).unwrap();
        record(&conn, host, &run("first", 1_700_000_000)).unwrap();
        record(&conn, host, &run("third", 1_700_000_020)).unwrap();
        let rows = recent_runs(&conn, 10).unwrap();
        let commands: Vec<&str> = rows.iter().map(|r| r.command.as_str()).collect();
        assert_eq!(commands, ["third", "second", "first"]);
        assert_eq!(rows[0].started_at, "2023-11-14T22:13:40Z");
        assert_eq!(rows[0].finished_at.as_deref(), Some("2023-11-14T22:13:42Z"));
        assert_eq!(rows[0].hostname, "box1");
    }

    #[test]
    fn runs_cannot_be_changed_or_deleted() {
        let (conn, host) = memory();
        record(&conn, host, &run("ls", 1_700_000_000)).unwrap();
        assert!(conn.execute("UPDATE runs SET command = 'rm -rf /'", []).is_err());
        assert!(conn.execute("DELETE FROM runs", []).is_err());
        assert_eq!(recent_runs(&conn, 10).unwrap().len(), 1);
    }

    #[test]
    fn hosts_are_registered_once() {
        let (conn, first) = memory();
        let again = register_host(
            &conn,
            &Host {
                hostname: "box1".to_string(),
                username: "tom".to_string(),
            },
        )
        .unwrap();
        assert_eq!(first, again);
    }

    #[test]
    fn distinct_commands_with_counts() {
        let (conn, host) = memory();
        record(&conn, host, &run("ls", 10)).unwrap();
        record(&conn, host, &run("git status", 20)).unwrap();
        let mut failed = run("ls", 30);
        failed.exit_code = Some(2);
        record(&conn, host, &failed).unwrap();
        let rows = visible_commands(&conn, "", &Scope::All).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].command, "ls");
        assert_eq!(rows[0].runs, 2);
        assert_eq!(rows[0].last_exit, Some(2));
        assert_eq!(rows[1].command, "git status");
        assert_eq!(runs_of(&conn, "ls", &Scope::Host(host)).unwrap().len(), 2);
    }

    #[test]
    fn search_needs_every_word() {
        let (conn, host) = memory();
        record(&conn, host, &run("git push origin main", 1)).unwrap();
        record(&conn, host, &run("git pull", 2)).unwrap();
        record(&conn, host, &run("echo 100%_done", 3)).unwrap();
        let found = |q: &str| -> Vec<String> {
            visible_commands(&conn, q, &Scope::All)
                .unwrap()
                .into_iter()
                .map(|r| r.command)
                .collect()
        };
        assert_eq!(found("git"), ["git pull", "git push origin main"]);
        assert_eq!(found("GIT main"), ["git push origin main"]);
        assert_eq!(found("%_"), ["echo 100%_done"]);
        assert!(found("nothing").is_empty());
    }

    #[test]
    fn directory_scope() {
        let (conn, host) = memory();
        let mut elsewhere = run("make", 1);
        elsewhere.cwd = Some("/src");
        record(&conn, host, &elsewhere).unwrap();
        record(&conn, host, &run("ls", 2)).unwrap();
        let scope = Scope::Directory(host, "/src".to_string());
        let rows = visible_commands(&conn, "", &scope).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].command, "make");
    }

    #[test]
    fn history_output_is_split_into_entries() {
        let text = "  501  \x1f1700000000\x1f cd /tmp\n  502* \x1f1700000005\x1f for i in 1 2; do\necho $i\ndone\n  503  \x1f1700000009\x1f   indented\n";
        let entries = parse_history(text);
        assert_eq!(
            entries,
            [
                HistoryEntry { number: 501, started: 1700000000, command: "cd /tmp".to_string() },
                HistoryEntry { number: 502, started: 1700000005, command: "for i in 1 2; do\necho $i\ndone".to_string() },
                HistoryEntry { number: 503, started: 1700000009, command: "  indented".to_string() },
            ]
        );
        assert!(parse_history("").is_empty());
    }

    #[test]
    fn history_file_lines_are_separate_commands() {
        // Plain lines, then a session that wrote timestamps, then plain again.
        let text = "sudo dnf update\ncd /tmp\n#1700000000\nls -l\n#1700000060\ngit pull\nexit\n\nclear\n# a comment is a command too\n";
        let entries = parse_history_file(text);
        let commands: Vec<&str> = entries.iter().map(|e| e.command.as_str()).collect();
        assert_eq!(
            commands,
            ["sudo dnf update", "cd /tmp", "ls -l", "git pull", "exit", "clear", "# a comment is a command too"]
        );
        let stamps: Vec<Option<i64>> = entries.iter().map(|e| e.started).collect();
        assert_eq!(stamps, [None, None, Some(1700000000), Some(1700000060), None, None, None]);
    }

    #[test]
    fn undated_entries_keep_file_order() {
        let entry = |started: Option<i64>| FileEntry { started, command: "x".to_string() };
        let entries = [entry(None), entry(None), entry(Some(1000)), entry(None), entry(Some(2000)), entry(None), entry(None)];
        assert_eq!(import_times(&entries, 5000), [998, 999, 1000, 1001, 2000, 2001, 2002]);
        let undated = [entry(None), entry(None), entry(None)];
        assert_eq!(import_times(&undated, 5000), [4997, 4998, 4999]);
    }

    #[test]
    fn removing_imports_spares_shell_runs() {
        let (conn, host) = memory();
        record(&conn, host, &run("typed", 10)).unwrap();
        let mut imported = run("from file", 5);
        imported.source = Source::ImportedUndated;
        record(&conn, host, &imported).unwrap();
        mark_import(&conn, host, "/f", 1).unwrap();
        assert_eq!(remove_imported(&conn, host).unwrap(), 1);
        let rows = recent_runs(&conn, 10).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].command, "typed");
        assert!(previous_import(&conn, host, "/f").unwrap().is_none());
        // The guard is back.
        assert!(conn.execute("DELETE FROM runs", []).is_err());
    }

    #[test]
    fn imports_are_remembered() {
        let (conn, host) = memory();
        assert!(previous_import(&conn, host, "/home/tom/.bash_history").unwrap().is_none());
        mark_import(&conn, host, "/home/tom/.bash_history", 42).unwrap();
        let (_, entries) = previous_import(&conn, host, "/home/tom/.bash_history").unwrap().unwrap();
        assert_eq!(entries, 42);
    }

    #[test]
    fn matching_entries_highest_first() {
        let history = "  10  \x1f1\x1f ls\n  11  \x1f2\x1f hunter2\n  12  \x1f3\x1f ls\n  13  \x1f4\x1f hunter2\n";
        assert_eq!(matching_entries(history, &["hunter2".to_string()]), [13, 11]);
        assert!(matching_entries(history, &["hunter".to_string()]).is_empty());
    }

    #[test]
    fn deleting_a_command_removes_all_its_runs() {
        let (conn, host) = memory();
        record(&conn, host, &run("hunter2", 1)).unwrap();
        record(&conn, host, &run("ls", 2)).unwrap();
        record(&conn, host, &run("hunter2", 3)).unwrap();
        assert_eq!(command_runs(&conn, "hunter2").unwrap(), 2);
        assert_eq!(delete_command(&conn, "hunter2").unwrap(), 2);
        let rows = recent_runs(&conn, 10).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].command, "ls");
        assert!(conn.execute("DELETE FROM runs", []).is_err());
    }

    #[test]
    fn history_file_lines_and_timestamps_are_removed() {
        let text = "ls\nhunter2\n#1700000000\nhunter2\n#1700000010\nhunter2 extra\ngit pull\n";
        let (kept, removed) = without_command(text, "hunter2");
        assert_eq!(removed, 2);
        assert_eq!(kept, "ls\n#1700000010\nhunter2 extra\ngit pull\n");
    }

    #[test]
    fn history_file_is_rewritten_in_place() {
        let dir = std::env::temp_dir().join(format!("bash-hist-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(".bash_history");
        std::fs::write(&file, "ls\nhunter2\ngit pull\n").unwrap();
        assert_eq!(remove_from_history_file(&file, "hunter2").unwrap(), 1);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "ls\ngit pull\n");
        assert_eq!(remove_from_history_file(&file, "nothing").unwrap(), 0);
        assert_eq!(remove_from_history_file(&dir.join("missing"), "x").unwrap(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn multiline_commands_survive() {
        let (conn, host) = memory();
        record(&conn, host, &run("for f in *; do\n  echo \"$f\"\ndone", 1)).unwrap();
        let rows = recent_runs(&conn, 1).unwrap();
        assert_eq!(rows[0].command, "for f in *; do\n  echo \"$f\"\ndone");
    }
}
