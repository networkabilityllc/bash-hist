# bash-hist shell integration. Load it from ~/.bashrc with:
#   eval "$(bash-hist init bash)"
#
# Recording: every command that reaches bash's history is stored in the
# bash-hist database when the next prompt appears, with its exit code, the
# directory it was typed in, and when it started and finished.
#
# Browsing: Ctrl+R opens the history browser. To use another key, set
# BASH_HIST_KEY to a readline key sequence before loading, e.g. '\eh' for Alt+H.

# Interactive shells only.
[[ $- == *i* ]] || return 0

__bash_hist_bin=@BIN@

# The newest history entry, with its start time between \x1f markers:
#   "  503  \x1f1734400000\x1f git status"
__bash_hist_newest() {
    HISTTIMEFORMAT=$'\x1f%s\x1f ' builtin history 1
}

__bash_hist_record() {
    local ec=$? newest num count batch now
    newest=$(__bash_hist_newest)
    num=${newest#"${newest%%[![:space:]]*}"}
    num=${num%%[!0-9]*}

    # The first prompt only notes where history stands: bash loads
    # ~/.bash_history after .bashrc, so its newest entry is from an old session.
    if [[ -z ${__bash_hist_seen+set} ]]; then
        __bash_hist_seen=$newest
        __bash_hist_num=$num
        __bash_hist_pwd=$PWD
        return $ec
    fi

    # An empty Enter, or a command bash kept out of history (ignorespace,
    # ignoredups), leaves the newest entry unchanged: nothing new to record.
    if [[ -n $num && $newest != "$__bash_hist_seen" ]]; then
        # Everything added since the last prompt: one command, or several
        # when a block of lines was pasted.
        count=$(( num - ${__bash_hist_num:-0} ))
        (( count < 1 )) && count=1
        (( count > 500 )) && count=500
        batch=$(HISTTIMEFORMAT=$'\x1f%s\x1f ' builtin history "$count")
        printf -v now '%(%s)T' -1
        # The subshell keeps job control quiet ("[1] 12345").
        ( printf '%s\n' "$batch" | "$__bash_hist_bin" record --stdin \
            --exit "$ec" \
            --cwd "$__bash_hist_pwd" \
            --session "$__bash_hist_session" \
            --finished "$now" >/dev/null 2>&1 & )
    fi
    __bash_hist_seen=$newest
    __bash_hist_num=$num
    # The directory a command was typed in is the one at the previous prompt.
    __bash_hist_pwd=$PWD
    return $ec
}

# Open the browser. Whatever is on the prompt becomes the starting search.
# The choice comes back through a file, because the browser draws on the
# terminal itself and so can't use its output for the answer.
__bash_hist_menu() {
    local file deleted action="" cmd="" n
    file=$(mktemp "${TMPDIR:-/tmp}/bash-hist.XXXXXX") || return
    deleted=$(mktemp "${TMPDIR:-/tmp}/bash-hist.XXXXXX") || { rm -f -- "$file"; return; }
    "$__bash_hist_bin" menu --result "$file" --deleted "$deleted" \
        --histfile "${HISTFILE:-$HOME/.bash_history}" \
        --query "$READLINE_LINE" --cwd "$PWD" \
        </dev/tty >/dev/tty
    # Back from the full-screen view the cursor sits after the old prompt;
    # return to column 1 so bash redraws the prompt in place.
    printf '\r' >/dev/tty
    if [[ -s $file ]]; then
        { IFS= read -r action; cmd=$(cat); } <"$file"
    fi
    # Commands deleted in the browser: drop them from this shell's memory as
    # well, or bash would write them back to the history file on exit.
    # With a history file: save this session's lines to it, clean it, and
    # reload memory from it. (Deleting entries one by one with history -d
    # makes bash 5.2 lose count of the session's lines and drop some of them
    # from the file when the shell exits.)
    if [[ -s $deleted ]]; then
        if [[ -n ${HISTFILE-} ]]; then
            builtin history -a
            "$__bash_hist_bin" scrub --histfile "$HISTFILE" --commands "$deleted"
            builtin history -c
            builtin history -r
        else
            for n in $(HISTTIMEFORMAT=$'\x1f%s\x1f ' builtin history |
                "$__bash_hist_bin" history-match --commands "$deleted"); do
                builtin history -d "$n"
            done
        fi
        # History numbers have shifted; start tracking again from here so
        # nothing is taken for a new command and recorded twice.
        __bash_hist_seen=$(__bash_hist_newest)
        __bash_hist_num=${__bash_hist_seen#"${__bash_hist_seen%%[![:space:]]*}"}
        __bash_hist_num=${__bash_hist_num%%[!0-9]*}
    fi
    rm -f -- "$file" "$deleted"
    if [[ $action == run || $action == insert ]]; then
        READLINE_LINE=$cmd
        READLINE_POINT=${#cmd}
    fi
    # The key runs this function, redraws the prompt (\C-x\C-b3), then presses
    # \C-x\C-b2: point that at accept-line to run the command now.
    if [[ $action == run ]]; then
        bind '"\C-x\C-b2": accept-line'
    else
        bind '"\C-x\C-b2": redraw-current-line'
    fi
}

unset __bash_hist_seen
printf -v __bash_hist_session '%s-%(%s)T' "$$" -1

# Run first, so $? is still the exit code of the user's command.
if [[ $(declare -p PROMPT_COMMAND 2>/dev/null) == "declare -a"* ]]; then
    [[ " ${PROMPT_COMMAND[*]} " == *" __bash_hist_record "* ]] ||
        PROMPT_COMMAND=(__bash_hist_record "${PROMPT_COMMAND[@]}")
else
    [[ ";${PROMPT_COMMAND};" == *";__bash_hist_record;"* ]] ||
        PROMPT_COMMAND="__bash_hist_record${PROMPT_COMMAND:+;$PROMPT_COMMAND}"
fi

# Key bindings, only where line editing is on.
if [[ -o emacs || -o vi ]]; then
    bind -x '"\C-x\C-b1": __bash_hist_menu'
    bind '"\C-x\C-b2": redraw-current-line'
    bind '"\C-x\C-b3": redraw-current-line'
    bind "\"${BASH_HIST_KEY:-\\C-r}\": \"\\C-x\\C-b1\\C-x\\C-b3\\C-x\\C-b2\""
    if [[ -o vi ]]; then
        bind -m vi-command "\"${BASH_HIST_KEY:-\\C-r}\": \"i\\C-x\\C-b1\\C-x\\C-b3\\C-x\\C-b2\""
    fi
fi
