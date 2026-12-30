#!/bin/sh
# A fake Claude Code runtime for the session tests; never contacts anything. Behaviour comes
# from FAKE_* variables, which reach it through the session's extra environment:
#   FAKE_RECORD=DIR     write its arguments, environment and working directory to DIR
#   FAKE_IGNORE_TERM=1  ignore SIGTERM (it and its children need SIGKILL)
#   FAKE_CHILD=FILE     start a long-running child in the group, write its pid to FILE
#   FAKE_WAIT_FOR=FILE  wait until FILE exists before replaying
#   FAKE_MCP=FILE       play a session against the step's MCP server, as the runtime would:
#                       start the server named in the --mcp-config file with the variables
#                       of its `env` key, send each line of FILE (JSON-RPC, one per line),
#                       read one reply for each line that has an "id", and after each call
#                       of the result tool run the hook command of the --agents file with a
#                       PostToolUse input; once the hook answers continue:false, send no
#                       more lines (only "!!" lines still run, see below). A result call's
#                       line must end with its "arguments" object followed by "}}".
#                       A line starting with "!" is not sent: the rest of it runs with sh in
#                       the working directory (the worktree), FAKE_STEP set to the step folder
#                       name, its output on stderr; after it "@HEAD@" in later lines stands
#                       for the working directory's HEAD commit. A line starting with "!!"
#                       runs the same way and also after the hook stop, as the session's
#                       own last steps (a write after its result was accepted).
#                       Exit code 86 of a "!" or "!!" line is reserved: this script then ends
#                       itself with SIGKILL. A line must never signal its parent by PID: when
#                       this script is already gone, that is a process outside the test.
#   FAKE_MCP_DIR=DIR    without FAKE_MCP: the script DIR/<step folder name>.<reviewer> for a
#                       session of one of several reviewers, else DIR/<step folder name>,
#                       else DIR/default; with none of them no session is played
#   FAKE_MCP_OUT=FILE   append every reply, and every hook answer as "hook <answer>", to FILE
#   FAKE_STREAM=FILE    replay FILE on stdout
#   FAKE_STREAM_DIR=DIR replay DIR/<step folder name>.<reviewer>, else DIR/<step folder name>,
#                       instead of FAKE_STREAM when there is one
#   FAKE_TORN=1         end stdout with half an event and no newline
#   FAKE_SLEEP=SECONDS  sleep before exiting
#   FAKE_EXIT=CODE      exit code (default 0)
if [ -n "$FAKE_RECORD" ]; then
    for a in "$@"; do printf '%s\n' "$a"; done > "$FAKE_RECORD/args"
    env > "$FAKE_RECORD/env"
    pwd > "$FAKE_RECORD/cwd"
fi
[ -n "$FAKE_IGNORE_TERM" ] && trap '' TERM
if [ -n "$FAKE_CHILD" ]; then
    sleep 300 &
    echo $! > "$FAKE_CHILD"
fi
if [ -n "$FAKE_WAIT_FOR" ]; then
    while [ ! -e "$FAKE_WAIT_FOR" ]; do sleep 0.02; done
fi

# The argument after the flag $1 in the rest of the arguments.
arg_after() {
    want=$1
    shift
    while [ $# -gt 1 ]; do
        if [ "$1" = "$want" ]; then printf '%s\n' "$2"; return; fi
        shift
    done
}
# The string value of key $1 in the pretty-printed JSON file $2 (first match; the test
# values hold no quotes or backslashes).
json_val() {
    sed -n "s/^ *\"$1\": \"\(.*\)\",\{0,1\}\$/\1/p" "$2" | head -n 1
}

mcp=$(arg_after --mcp-config "$@")
step=
reviewer=
[ -n "$mcp" ] && step=$(json_val LANEFACTORY_STEP "$mcp") && reviewer=$(json_val LANEFACTORY_REVIEWER "$mcp")
if [ -z "$FAKE_MCP" ] && [ -n "$FAKE_MCP_DIR" ]; then
    if [ -n "$reviewer" ] && [ -f "$FAKE_MCP_DIR/$step.$reviewer" ]; then
        FAKE_MCP=$FAKE_MCP_DIR/$step.$reviewer
    elif [ -f "$FAKE_MCP_DIR/$step" ]; then
        FAKE_MCP=$FAKE_MCP_DIR/$step
    elif [ -f "$FAKE_MCP_DIR/default" ]; then
        FAKE_MCP=$FAKE_MCP_DIR/default
    fi
fi
if [ -n "$FAKE_STREAM_DIR" ]; then
    if [ -n "$reviewer" ] && [ -f "$FAKE_STREAM_DIR/$step.$reviewer" ]; then
        FAKE_STREAM=$FAKE_STREAM_DIR/$step.$reviewer
    elif [ -f "$FAKE_STREAM_DIR/$step" ]; then
        FAKE_STREAM=$FAKE_STREAM_DIR/$step
    fi
fi

if [ -n "$FAKE_MCP" ]; then
    agents=$(arg_after --agents "$@")
    out=${FAKE_MCP_OUT:-/dev/null}
    hookcmd=$(json_val command "$agents")
    pipes=$(mktemp -d)
    mkfifo "$pipes/in" "$pipes/out"
    env LANEFACTORY_HOME="$(json_val LANEFACTORY_HOME "$mcp")" \
        LANEFACTORY_BUILD="$(json_val LANEFACTORY_BUILD "$mcp")" \
        LANEFACTORY_STEP="$(json_val LANEFACTORY_STEP "$mcp")" \
        LANEFACTORY_TOKEN="$(json_val LANEFACTORY_TOKEN "$mcp")" \
        ${reviewer:+LANEFACTORY_REVIEWER="$reviewer"} \
        "$(json_val command "$mcp")" mcp-server < "$pipes/in" > "$pipes/out" &
    server=$!
    exec 3> "$pipes/in" 4< "$pipes/out"
    head=
    stopped=
    while IFS= read -r req || [ -n "$req" ]; do
        case "$req" in
            '!!'*) ;;
            *) [ -n "$stopped" ] && continue ;;
        esac
        case "$req" in
            '!'*)
                cmd=${req#!}
                FAKE_STEP=$step sh -c "${cmd#!}" < /dev/null >&2
                [ $? -ne 86 ] || kill -9 $$
                head=$(git rev-parse HEAD 2> /dev/null)
                continue
                ;;
        esac
        [ -n "$head" ] && req=$(printf '%s\n' "$req" | sed "s/@HEAD@/$head/g")
        printf '%s\n' "$req" >&3
        case "$req" in *'"id":'*) ;; *) continue ;; esac
        IFS= read -r resp <&4
        printf '%s\n' "$resp" >> "$out"
        case "$req" in *'"name":"result"'*) ;; *) continue ;; esac
        args=$(printf '%s\n' "$req" | sed -n 's/.*"arguments":\(.*\)}}$/\1/p')
        content=$(printf '%s\n' "$resp" | sed -n 's/.*"result":{"content":\(\[.*\]\)\(,"isError":true\)\{0,1\}}}$/\1/p')
        answer=$(printf '{"hook_event_name":"PostToolUse","tool_name":"mcp__lane__result","tool_input":%s,"tool_response":%s,"mcp_server":{"name":"lane","source":"dynamic"}}\n' \
            "$args" "$content" | sh -c "$hookcmd")
        printf 'hook %s\n' "$answer" >> "$out"
        case "$answer" in *'"continue":false'*) stopped=1 ;; esac
    done < "$FAKE_MCP"
    exec 3>&- 4<&-
    wait "$server"
    rm -rf "$pipes"
fi

[ -n "$FAKE_STREAM" ] && cat "$FAKE_STREAM"
[ -n "$FAKE_TORN" ] && printf '%s' '{"type":"assistant","message":{"id":"msg_torn","usage":{"input_tokens":'
[ -n "$FAKE_SLEEP" ] && sleep "$FAKE_SLEEP"
exit "${FAKE_EXIT:-0}"
