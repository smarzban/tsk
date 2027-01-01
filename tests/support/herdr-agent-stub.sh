#!/bin/sh
# The stand-in `herdr` that the tests of going to an agent link into a root of their own. It logs
# its calls and answers from the files beside the link. Checked in, because macOS scans every new
# executable the first time it runs.
dir="${0%/*}"
printf '%s\n' "$*" >> "$dir/herdr.log"
show() {
    while IFS= read -r line || [ -n "$line" ]; do printf '%s' "$line"; done < "$1"
}
name="$1-$2"
if [ -e "$dir/$name.error" ]; then
    show "$dir/$name.error" >&2
    exit 1
fi
if [ -e "$dir/$name.json" ]; then show "$dir/$name.json"; else printf '{"result":{}}'; fi
