#!/bin/sh
# Record Botmop on sample projects. This deletes folders, so it runs only in
# the container: scripts/demo/retake.sh starts it there.
#
# Prints one line for each screen: its name, the terminal's height and
# everything the terminal had received by then, as base64.
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
"$root/scripts/disposable-only.sh" true
exec 3>&1 1>&2
cd "$root"
# A development build also refuses to delete anything outside a container.
CARGO_PROFILE_DEV_OPT_LEVEL=1 cargo build --locked --offline &
build=$!
gcc -shared -fPIC -O2 -o /tmp/clock.so scripts/demo/clock.c -ldl

# The sample projects. Botmop reads their worktrees as eight days old, except
# where `active` says otherwise.
day=86400
export DEMO_LATER=$((8 * day + 600))
mkdir -p "$HOME/dev" "$HOME/.local/bin"
export GIT_CONFIG_GLOBAL=/tmp/gitconfig GIT_CONFIG_NOSYSTEM=1
git config --global user.name "Sam Rivera"
git config --global user.email "sam@example.invalid"

project() {
  mkdir -p "$HOME/dev/$1/src"
  cd "$HOME/dev/$1"
  git init -q -b main
  printf '{"name":"%s","private":true,"scripts":{"build":"vite build"},"devDependencies":{"vite":"^7"}}\n' "$1" > package.json
  printf 'dist/\nnode_modules/\n.cache/\n.claude/\n' > .gitignore
  printf '<!doctype html>\n<script type="module" src="/src/main.ts"></script>\n' > index.html
  printf 'console.log("%s")\n' "$1" > src/main.ts
  git add .
  git commit -q -m "Start $1"
}
# worktree PROJECT BRANCH FOLDER COMMIT...
worktree() {
  tree="$HOME/$3"
  git -C "$HOME/dev/$1" worktree add -q -b "$2" "$tree"
  cd "$tree"
  shift 3
  for message in "$@"; do
    printf '// %s\n' "$message" >> src/page.ts
    git add .
    git commit -q -m "$message"
  done
}
# The commands below work on the worktree made last.
merged() {
  branch=$(git branch --show-current)
  repo=$(dirname "$(git rev-parse --path-format=absolute --git-common-dir)")
  git -C "$repo" merge -q --no-ff -m "Merge $branch" "$branch"
  git -C "$repo" rm -q src/page.ts
  git -C "$repo" commit -q -m "Rename the page"
}
changed() { printf '// Try a wider column\n' >> src/main.ts; }
# Last used this many days before the scan.
active() { touch -d "@$(($(date +%s) + DEMO_LATER - $1 * day - 300))" .git; }
# file PATH MEGABYTES reserves the space without writing it.
file() {
  mkdir -p "$(dirname "$1")"
  fallocate -l "$2MB" "$1"
}
build() {
  mkdir -p dist/assets
  printf '<!doctype html>\n<script type="module" src="/assets/index-4f9a2c1e.js"></script>\n' > dist/index.html
  file dist/assets/index-4f9a2c1e.js "$1"
}
vite_cache() {
  file node_modules/.vite/deps/react.js "$1"
  printf '{"type":"module"}\n' > node_modules/.vite/deps/package.json
  printf '%s\n' '{"hash":"5d1c0a7e","browserHash":"a93b61f2","optimized":{"react":{"src":"../../react/index.js","file":"react.js","needsInterop":true}},"chunks":{}}' > node_modules/.vite/deps/_metadata.json
}
other_cache() {
  file .cache/images "$1"
  printf 'Signature: 8a477f597d28d172789f06886806bc55\n' > .cache/CACHEDIR.TAG
}

project atlas
project notes
project studio
worktree atlas claude/checkout dev/atlas/.claude/worktrees/checkout "Add the checkout page"
build 1040
vite_cache 220
other_cache 1940
merged
worktree studio claude/brand-colors dev/studio/.claude/worktrees/brand-colors "Use the brand colors"
build 1501
merged
active 1
worktree notes codex/quick-search .codex/worktrees/02bb/notes "Search the notes"
build 1500
merged
active 5
worktree atlas codex/cart .codex/worktrees/01aa/atlas "Add the cart"
build 1001
merged
active 4
worktree studio codex/layout .codex/worktrees/03cc/studio
build 1000
changed
worktree atlas claude/coupons dev/atlas/.claude/worktrees/coupons "Add coupons" "Check when a coupon ends"
build 900
worktree atlas codex/order-history .codex/worktrees/04dd/atlas
build 600
changed
worktree atlas claude/login dev/atlas/.claude/worktrees/login
build 300
# A Claude Code chat is open in the last one.
cd /
sleep 100000 &
chat=$!
trap 'kill "$chat"' EXIT
mkdir -p "$HOME/.claude/sessions" "$HOME/.claude/projects"
printf '{"pid":%s,"sessionId":"sample","cwd":"%s","startedAt":%s000}\n' \
  "$chat" "$tree" "$(($(date +%s) + DEMO_LATER - 3600))" > "$HOME/.claude/sessions/$chat.json"
unset GIT_CONFIG_GLOBAL GIT_CONFIG_NOSYSTEM

wait "$build"
# Automatic cleanup refuses to start from a build or temporary folder.
cp "$root/target/debug/botmop" "$HOME/.local/bin/"
# Otherwise free space still changes while Botmop measures what it freed.
sync

# session HEIGHT starts Botmop in a terminal of 90 columns.
session() {
  height=$1 files=$(mktemp -d)
  mkfifo "$files/keys"
  : > "$files/screen"
  export TERM=xterm-256color COLORTERM=truecolor
  timeout 60 script -q -f -c \
    "stty cols 90 rows $height; cd; LD_PRELOAD=/tmp/clock.so ~/.local/bin/botmop" \
    "$files/screen" < "$files/keys" > /dev/null &
  terminal=$!
  exec 4> "$files/keys"
}
press() { printf '%b' "$1" >&4; }
# Wait until the terminal has been still for a second.
settle() {
  size=0 still=0
  while [ "$still" -lt 5 ]; do
    sleep 0.2
    now=$(wc -c < "$files/screen")
    if [ "$now" = "$size" ]; then still=$((still + 1)); else still=0; fi
    size=$now
  done
}
screen() {
  settle
  echo "$1 $height $(base64 -w 0 "$files/screen")" > "$screens/$1"
}
quit() {
  exec 4>&-
  wait "$terminal"
}

# Two sessions run at the same time, so each screen gets a file of its own.
screens=$(mktemp -d)
enter='\r' escape='\033'
demo() {
  session 28
  screen list
  press p; screen projects
  press "$enter"; screen atlas
  press "$enter"; screen card
  press "$escape"; screen atlas-again
  press w; screen review
  press "$escape"; screen atlas-kept
  press "$escape"; screen list-kept
  press q; quit
}
projects() {
  session 26
  settle
  press p; screen projects-short
  press q; quit
}
cleanup() {
  session 20
  settle
  press "$enter"; settle
  press c; settle
  press "$enter"; settle
  press CLEAN; press "$enter"; screen receipt
  quit
}
demo & one=$!
projects & two=$!
wait "$one"
wait "$two"
# This one deletes two folders, so it comes last.
cleanup
cat "$screens"/* >&3
