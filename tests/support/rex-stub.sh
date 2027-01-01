#!/bin/sh
# The stand-in `rex` that crates/tsk-dispatch/src/dispatch/tests/rex.rs (`rex_stub`) links into
# each test's root. It answers from the files beside the link and changes nothing here. One
# checked-in script, because macOS scans every new executable the first time it runs. Shell
# builtins only, because each call is a process a test waits for.
dir="${0%/*}"
printf '%s\n' "$*" >> "$dir/rex.log"
show() {
    while IFS= read -r line || [ -n "$line" ]; do printf '%s' "$line"; done < "$1"
}
serve() {
    show "$dir/$1.json"
    if [ -e "$dir/$1.next" ]; then mv "$dir/$1.next" "$dir/$1.json"; fi
}
if [ -e "$dir/away" ]; then
    away="$(show "$dir/away")"
    case "$*" in *"$away"*)
        case "$1 $2" in
        'window ls') printf '{"session_id":"%s","windows":[]}' "$away"; exit 0 ;;
        'block ls') printf '{"blocks":[]}'; exit 0 ;;
        *) echo 'Error: target not found (status=404 code=not_found)' >&2; exit 3 ;;
        esac ;;
    esac
fi
if [ -e "$dir/gone" ] && { [ "$1" = block ] || [ "$1" = window ]; }; then
    echo 'Error: session target session:stub not found' >&2
    exit 3
fi
if [ -e "$dir/kill-fails" ] && [ "$1 $2" = 'session kill' ]; then
    echo 'Error: server busy' >&2
    exit 1
fi
case "$1 $2" in
'api call')
    case "$3" in
    session.new_window)
        if [ -e "$dir/window-unreadable" ]; then printf '{}'; exit 0; fi
        if [ -e "$dir/window-no-block" ]; then
            printf '{"window_id":"window:w","block_ids":[],"revision":1}'
            exit 0
        fi
        printf '{"window_id":"window:w","block_ids":["block:b"],"revision":1}' ;;
    session.close_window)
        if [ -e "$dir/kill-fails" ]; then echo 'Error: server busy' >&2; exit 1; fi
        if [ -e "$dir/close-moves" ]; then
            rm "$dir/close-moves"
            echo 'Error: window not found (code=not_found)' >&2
            exit 3
        fi
        printf '{"revision":4}' ;;
    target.resolve)
        if [ -e "$dir/resolve-missing" ]; then
            echo 'Error: no handler for method (status=404 code=method_not_found)' >&2
            exit 3
        fi
        if [ -e "$dir/resolve.json" ]; then
            serve resolve
        else
            query="${4#*\"queries\":\[\"}"
            printf '{"results":[{"query":"%s","status":"not_found"}]}' "${query%%\"*}"
        fi ;;
    session.new_split)
        if [ -e "$dir/split-times-out" ]; then echo 'Error: timed out after 10s' >&2; exit 4; fi
        if [ -e "$dir/split-hangs" ]; then exec sleep 30; fi
        if [ -e "$dir/split-fails" ]; then echo 'Error: server busy' >&2; exit 1; fi
        for turn in 1 2 3 4; do
            [ -e "$dir/split-$turn" ] || continue
            block="$(show "$dir/split-$turn")"
            rm "$dir/split-$turn"
            if [ -z "$block" ]; then echo 'Error: server busy' >&2; exit 1; fi
            printf '{"block_ids":["%s"],"revision":2}' "$block"
            exit 0
        done
        if [ -e "$dir/split-unreadable" ]; then printf 'not json'; exit 0; fi
        printf '%s' '{"anchor_id":"block:b","block_ids":["block:c"],"split_ids":["split:s"],"revision":2}' ;;
    session.new_layer)
        if [ -e "$dir/layer-fails" ]; then echo 'Error: server busy' >&2; exit 1; fi
        if [ -e "$dir/layer-unreadable" ]; then printf 'not json'; exit 0; fi
        printf '%s' '{"layer_id":"layer:f","block_ids":["block:c"],"revision":2}' ;;
    session.set_layer_state)
        if [ -e "$dir/layer-stays" ]; then echo 'Error: server busy' >&2; exit 1; fi
        printf '{"revision":3}' ;;
    block.close)
        if [ -e "$dir/close-fails" ]; then echo 'Error: server busy' >&2; exit 1; fi
        if [ -e "$dir/close-moves" ]; then
            if [ -s "$dir/close-moves" ]; then mv "$dir/close-moves" "$dir/away"; else rm "$dir/close-moves"; fi
            echo 'Error: block not found (code=not_found)' >&2
            exit 3
        fi
        printf '{"block_id":"block:b","revision":3}' ;;
    *) printf '{}' ;;
    esac ;;
'do session.select')
    if [ -e "$dir/select-fails" ]; then echo 'Error: the client refused' >&2; exit 1; fi ;;
'client ls') serve clients ;;
'block ls') serve blocks ;;
'window ls') serve windows ;;
'session ls') serve sessions ;;
'block call')
    case "$7" in
    program_status) serve status ;;
    program_resume_records)
        if [ -e "$dir/resume-$6.json" ]; then show "$dir/resume-$6.json"; else printf '{}'; fi ;;
    process)
        if [ -e "$dir/process-moves" ]; then
            rm "$dir/process-moves"
            printf 'session:stub' > "$dir/away"
            echo 'Error: block target not found' >&2
            exit 3
        fi
        if [ -e "$dir/process-$6.json" ]; then show "$dir/process-$6.json"; else serve process; fi ;;
    *) printf '{}' ;;
    esac ;;
esac
