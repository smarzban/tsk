#!/bin/sh
# The stand-in `herdr` of tests/host_scripts.rs, linked into each test's root: it logs to
# $STUB_ROOT and answers for $STUB_MODE. Checked in, because macOS scans every new executable
# the first time it runs.
printf '%s\n' "$*" >> "$STUB_ROOT/calls.log"
if [ "$1" = pane ] && [ "$2" = list ]; then
  [ "${STUB_MODE:-}" != list-failure ] || exit 1
  if [ "${STUB_MODE:-}" = missing-tab ]; then
    printf '%s' '{"result":{"panes":[{"pane_id":"w0:p2","label":"tsk"}]}}'
    exit 0
  fi
  if [ "$3" = --workspace ] && [ "$4" = w0 ]; then
    if [ "${STUB_MODE:-}" = existing ] || [ "${STUB_MODE:-}" = focus-failure ] || [ "${STUB_MODE:-}" = tab-focus-failure ] || [ -f "$STUB_ROOT/opened" ]; then
      printf '%s' '{"result":{"panes":[{"pane_id":"w0:p2","workspace_id":"w0","tab_id":"w0:t2","label":"tsk"}]}}'
    else
      printf '%s' '{"result":{"panes":[]}}'
    fi
  else
    printf '%s' '{"result":{"panes":[{"pane_id":"w9:p1","workspace_id":"w9","tab_id":"w9:t1","label":"tsk"},{"pane_id":"w0:p2","workspace_id":"w0","tab_id":"w0:t2","label":"tsk"}]}}'
  fi
elif [ "$1" = tab ] && [ "$2" = focus ]; then
  printf 'focused %s' "$3"
  [ "${STUB_MODE:-}" != tab-focus-failure ] || exit 1
  printf '%s' "$3" > "$STUB_ROOT/visible-tab"
elif [ "$1" = plugin ] && [ "$2" = pane ] && [ "$3" = focus ]; then
  [ "${STUB_MODE:-}" != focus-failure ] || exit 1
elif [ "$1" = plugin ] && [ "$2" = pane ] && [ "$3" = open ]; then
  touch "$STUB_ROOT/opened"
  printf '%s' 'w0:t1' > "$STUB_ROOT/opened-tab"
  printf '%s' "${HERDR_PLUGIN_CONTEXT_JSON:-}" > "$STUB_ROOT/open-context.json"
  [ "${STUB_MODE:-}" != open-failure ] || { echo 'open refused' >&2; exit 42; }
fi
