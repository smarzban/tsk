#!/bin/sh
# A stand-in `herdr` for a machine that runs agents: tests/cli_runner.rs, and the runner tests of
# tsk-dispatch. It keeps its workspaces under $HOME/herdr, makes real git worktrees, and runs what
# is typed into a pane, so a launcher and the agent it starts are the real ones.
set -eu
h="$HOME/herdr"
mkdir -p "$h"
echo "$*" >>"$h/calls"

gone() {
  printf '{"error":{"code":"%s","message":"%s"}}\n' "$1" "$1" >&2
  exit 1
}
opened() {
  printf '{"result":{"workspace":{"workspace_id":"%s"},"worktree":{"path":"%s","branch":"%s"},"root_pane":{"pane_id":"%s:p1"}}}\n' \
    "$1" "$(cat "$h/$1/path")" "$(git -C "$(cat "$h/$1/path")" branch --show-current)" "$1"
}
open_workspace() {
  for known in "$h"/w*; do
    if [ -e "$known/path" ] && [ "$(cat "$known/path")" = "$1" ]; then
      echo "${known##*/}"
      return
    fi
  done
  n=1
  while ! mkdir "$h/w$n" 2>/dev/null; do n=$((n + 1)); done
  echo "$1" >"$h/w$n/path"
  echo "w$n"
}

verb="$1 $2"
shift 2
case "$verb" in
"worktree create" | "worktree open")
  base=HEAD
  while [ $# -gt 0 ]; do
    case "$1" in
    --cwd) project=$2 ;;
    --branch) branch=$2 ;;
    --path) path=$2 ;;
    --base) base=$2 ;;
    --label) ;;
    --no-focus)
      shift
      continue
      ;;
    esac
    shift 2
  done
  if [ "$verb" = "worktree create" ]; then
    mkdir -p "$(dirname "$path")"
    if git -C "$project" rev-parse --verify --quiet "refs/heads/$branch" >/dev/null; then
      git -C "$project" worktree add --quiet "$path" "$branch" >&2
    else
      git -C "$project" worktree add --quiet -b "$branch" "$path" "$base" >&2
    fi
  fi
  w=$(open_workspace "$path")
  opened "$w"
  ;;
"worktree list")
  printf '{"result":{"worktrees":['
  comma=
  for known in "$h"/w*; do
    [ -e "$known/path" ] || continue
    printf '%s{"path":"%s","open_workspace_id":"%s"}' "$comma" "$(cat "$known/path")" "${known##*/}"
    comma=,
  done
  echo ']}}'
  ;;
"worktree remove")
  [ -d "$h/$2" ] || gone workspace_not_found
  path=$(cat "$h/$2/path")
  git -C "$path" worktree remove "$path" >&2
  rm -r "$h/$2"
  echo '{"result":{}}'
  ;;
"workspace close")
  [ -d "$h/$1" ] || gone workspace_not_found
  rm -r "$h/$1"
  echo '{"result":{}}'
  ;;
"workspace get")
  [ -d "$h/$1" ] || gone workspace_not_found
  printf '{"result":{"workspace":{"worktree":{"path":"%s"}}}}\n' "$(cat "$h/$1/path")"
  ;;
"pane list")
  if [ $# -eq 0 ]; then
    printf '{"result":{"panes":['
    comma=
    for known in "$h"/w*; do
      [ -d "$known" ] || continue
      printf '%s{"pane_id":"%s:p1"}' "$comma" "${known##*/}"
      comma=,
    done
    echo ']}}'
    exit
  fi
  [ -d "$h/$2" ] || gone workspace_not_found
  label=$(cat "$h/$2/label" 2>/dev/null || true)
  printf '{"result":{"panes":[{"pane_id":"%s:p1","label":"%s"}]}}\n' "$2" "$label"
  ;;
"pane get")
  printf '{"result":{"pane":{"pane_id":"%s","label":"%s"}}}\n' "$1" "$(cat "$h/${1%%:*}/label" 2>/dev/null || true)"
  ;;
"pane rename")
  echo "$2" >"$h/${1%%:*}/label"
  echo '{"result":{}}'
  ;;
"pane run")
  w=${1%%:*}
  (cd "$(cat "$h/$w/path")" && IN_PANE=1 sh -c "$2") </dev/null >"$h/$w/screen" 2>&1
  touch "$h/$w/agent"
  echo '{"result":{}}'
  ;;
"agent get")
  [ -e "$h/${1%%:*}/agent" ] || gone agent_not_found
  name=null
  if [ -e "$h/${1%%:*}/name" ]; then name="\"$(cat "$h/${1%%:*}/name")\""; fi
  printf '{"result":{"agent":{"name":%s}}}\n' "$name"
  ;;
"agent rename")
  [ -e "$h/${1%%:*}/agent" ] || gone agent_not_found
  echo "$2" >"$h/${1%%:*}/name"
  echo '{"result":{}}'
  ;;
"agent prompt")
  [ -e "$h/${1%%:*}/agent" ] || gone agent_not_found
  echo "$2" >>"$h/prompts"
  echo '{"result":{}}'
  ;;
*)
  echo "herdr-machine.sh: unknown command $verb" >&2
  exit 2
  ;;
esac
