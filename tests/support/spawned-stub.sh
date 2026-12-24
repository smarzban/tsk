#!/bin/sh
# A program the native launchers must not start, linked under its name by tests/host_scripts.rs.
printf 'spawned %s\n' "${0##*/}" >> "$STUB_ROOT/calls.log"
exit 9
