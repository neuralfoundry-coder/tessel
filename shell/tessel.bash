# Tessel shell integration for bash (WSL, Git Bash).
#
# The host passes this text in TESSEL_SHELL_INTEGRATION and sets PROMPT_COMMAND to
#   eval "$TESSEL_SHELL_INTEGRATION"
# in the environment, so it runs at the first prompt, after every startup file,
# whatever kind of shell was started. Other shells ignore both variables. Lines
# that hold only a comment are stripped.
#
# Marks: OSC 133 A (prompt), B (input), C (output), D;<exit>; OSC 633;E;<command>;
# OSC 7 or 9;9 for the cwd. C and E need PS0, that is bash 4.4 or later.

__tessel_status=$?
unset TESSEL_SHELL_INTEGRATION
export -n PROMPT_COMMAND

__tessel_restore_status() { return "$__tessel_status"; }

__tessel_cwd() {
    [[ $PWD == "$__tessel_pwd" ]] && return
    __tessel_pwd=$PWD
    local path
    if [[ -n $MSYSTEM ]] && path=$(builtin pwd -W 2>/dev/null); then
        __tessel_cwd_mark=$'\e]9;9;"'${path//\//\\}$'"\a'
    elif [[ -n $WSL_DISTRO_NAME ]] && path=$(wslpath -w "$PWD" 2>/dev/null); then
        __tessel_cwd_mark=$'\e]9;9;"'$path$'"\a'
    else
        local LC_ALL=C i c out=
        for ((i = 0; i < ${#PWD}; i++)); do
            c=${PWD:i:1}
            case $c in
                [a-zA-Z0-9/._~-]) out+=$c ;;
                *) printf -v c '%%%02X' "'$c"; out+=%${c: -2} ;;
            esac
        done
        __tessel_cwd_mark=$'\e]7;file://'$HOSTNAME$out$'\a'
    fi
}

__tessel_prompt_start() {
    __tessel_status=$?
    if [[ $__tessel_ran == 1 ]]; then
        printf '\e]133;D;%s\a' "$__tessel_status"
        __tessel_ran=0
    fi
    __tessel_cwd
    printf '%s' "$__tessel_cwd_mark"
    # The history number the next command will get.
    local number='\!'
    __tessel_next=${number@P}
    return "$__tessel_status"
}

# Last, because prompt frameworks rebuild PS1 on every prompt.
__tessel_prompt_end() {
    if [[ $PS1 != *'133;A'* ]]; then
        PS1='\[\e]133;A\a\]'$PS1'\[\e]133;B\a\]'
    fi
    if [[ $PS0 != *__tessel_ran* ]]; then
        # The subscript assigns in this shell; the substitution runs in a subshell.
        PS0='$(__tessel_preexec)${__tessel_none[__tessel_ran=1]}'$PS0
    fi
    return "$__tessel_status"
}

__tessel_preexec() {
    local entry cmd c i out=
    entry=$(HISTTIMEFORMAT='' builtin history 1)
    # An older entry means this command was kept out of the history, perhaps on
    # purpose, so it is not reported.
    if [[ $entry =~ ^\ *([0-9]+)[\ *]\ (.*)$ ]] && ((BASH_REMATCH[1] >= __tessel_next)) \
        && ((${#BASH_REMATCH[2]} <= 16384)); then
        cmd=${BASH_REMATCH[2]}
        cmd=${cmd//\\/\\\\}
        cmd=${cmd//;/\\x3b}
        if [[ $cmd == *[[:cntrl:]]* ]]; then
            for ((i = 0; i < ${#cmd}; i++)); do
                c=${cmd:i:1}
                [[ $c == [[:cntrl:]] ]] && printf -v c '\\x%02x' "'$c"
                out+=$c
            done
            cmd=$out
        fi
        printf '\e]633;E;%s\a' "$cmd"
    fi
    printf '\e]133;C\a'
}

__tessel_install() {
    __tessel_ran=0
    # Keep the user's commands and drop only our own bootstrap from among them.
    local boot='eval "$TESSEL_SHELL_INTEGRATION"' i
    for i in "${!PROMPT_COMMAND[@]}"; do
        PROMPT_COMMAND[i]=${PROMPT_COMMAND[i]//"$boot"/__tessel_restore_status}
    done
    if ((${#PROMPT_COMMAND[@]} > 1)); then
        PROMPT_COMMAND=(__tessel_prompt_start "${PROMPT_COMMAND[@]}" __tessel_prompt_end)
    else
        PROMPT_COMMAND=$'__tessel_prompt_start\n'"$PROMPT_COMMAND"$'\n__tessel_prompt_end'
    fi
}

if [[ $- == *i* && -z $__tessel_next ]]; then
    __tessel_install
    # This prompt is already being prepared; join in.
    __tessel_restore_status
    __tessel_prompt_start
    __tessel_prompt_end
fi
__tessel_restore_status
