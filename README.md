# bash-hist

Interactive Bash history: a full-screen, DOS-style browser for every command
you've run, kept in a SQLite database that is only ever appended to.

Press **Ctrl+R** at the prompt to scroll, search, re-run, edit, or delete
commands, and see when, where, and how each one ran.

```
╔══════════════════════ tom@fedora ═══════════════════════╗
║  1 │ 2026-12-17 05:21 │    2 │   bash-hist import       ║
║  2 │ 2026-12-17 05:19 │    1 │   uptime                 ║
║  3 │ 2026-12-17 05:18 │    3 │   sudo dnf update        ║
║  4 │ 2026-12-17 04:56 │    5 │ ✗ false                  ║
╚═ 1 of 4 ════════════════════════════════════════════════╝
 ↑↓ Move  / Search  Enter Run  E Edit  D Dates  F Filter  Del Delete  Esc Exit
```

## What it records

Every command that reaches bash's history is stored when the next prompt
appears, with:

- start and finish time (so you get run time to the second)
- exit code
- the directory it was typed in
- host, user, and shell session

Pasting several lines at once records each command separately. Commands bash
keeps out of history (`HISTCONTROL=ignorespace`, `ignoredups`) are not
recorded either.

Each user has their own database at
`~/.local/share/bash-hist/history.sqlite3` (override with `BASH_HIST_DB` or
`--db`). Root's history stays in root's home.

## Build

The release binary is a single static Linux executable (musl), so one build
runs on Fedora, Ubuntu, and other distributions.

With Docker, from the project folder (PowerShell or bash):

```
docker run --rm -v "${PWD}:/src" -w /src rust:latest bash -c "apt-get update -qq && apt-get install -y -qq musl-tools && rustup target add x86_64-unknown-linux-musl && cargo build --locked --release --target x86_64-unknown-linux-musl"
```

The binary is written to
`target/x86_64-unknown-linux-musl/release/bash-hist`.

With Rust installed on Linux, `cargo build --release` works too.

## Install

1. Copy the binary to `/usr/local/bin/bash-hist` and make it executable.
2. Add this line to the end of `~/.bashrc` (for root too, if wanted):

   ```bash
   eval "$(bash-hist init bash)"
   ```

   Put it after anything else that binds Ctrl+R (fzf's key bindings, for
   example), since the last one loaded wins.
3. Optionally, also add timestamps to bash's own history file:

   ```bash
   export HISTTIMEFORMAT='%F %T  '
   ```

4. Open a new shell.

To bring in history from before bash-hist was installed:

```bash
bash-hist import
```

## Keys

| Key | Action |
| --- | --- |
| `↑` `↓` `PgUp` `PgDn` `Home` `End` | Move |
| `/` | Search: every word you type must appear |
| `Enter` | Run, Edit, or Insert the command |
| `E` | Edit the command, then run it |
| `D` or right-click | Every run of the command: date, time taken, exit code, host, directory |
| `F` | Filter: this host, this directory, all hosts |
| `Del` | Delete the command everywhere (asks first) |
| `Esc` | Clear the search, or exit |

The mouse works too: click to select, double-click to open Run, scroll with
the wheel, click the status-bar keys.

Whatever is on the prompt when you press Ctrl+R becomes the starting search.
**Run** puts the command on the prompt and runs it; **Insert** puts it on the
prompt for you to change first.

## Importing history

`bash-hist import` reads `$HISTFILE`, or `~/.bash_history`, or a file you name.

- Commands with timestamps in the file keep their real dates.
- Commands without timestamps keep their order in the file and show as
  `no date (import)`.
- Each file is imported once per user and host. `--again` adds only
  timestamped commands that aren't already there. `--redo` removes everything
  previously imported for this user and host and imports fresh; commands
  recorded at the prompt are never touched.

## Deleting a command

Typed a password at the prompt by mistake? Select it and press `Del`, then
`D` to confirm. That removes it from:

- **the database**: every run of that exact command, on every host. Freed
  space is overwritten and SQLite's write-ahead log is emptied, so no copy is
  left in either file.
- **the history file**: every matching line and its timestamp.
- **this shell's memory**: the shell saves its session to the history file,
  cleans it, and reloads from it, so bash doesn't write the line back on exit.

It can't reach other shells that already have the line in memory (close them,
or delete there too), part of a longer command (delete the whole command), or
your terminal's scrollback.

Apart from `import --redo`, deleting is the only way rows leave the database.

## Settings

| Variable | Effect |
| --- | --- |
| `BASH_HIST_KEY` | Key that opens the browser, as a readline key sequence, set before the `eval` line. Default `\C-r` (Ctrl+R); `'\eh'` is Alt+H. |
| `BASH_HIST_COLORS` | `16` uses the terminal's own 16-colour palette instead of exact DOS colours. The Linux text console gets this automatically. |
| `BASH_HIST_DB` | Database path. |

## Other commands

| Command | Purpose |
| --- | --- |
| `bash-hist` | Open the browser without the key binding (prints the chosen command) |
| `bash-hist list [-n N]` | Print the most recent runs as plain text |
| `bash-hist import [FILE] [--again \| --redo]` | Import a bash history file |
| `bash-hist init bash` | Print the shell integration |

## License

MIT. See [LICENSE](LICENSE).
