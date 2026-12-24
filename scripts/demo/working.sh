#!/bin/sh
# Record Botmop while it turns on automatic cleanup for sample worktrees of a
# realistic size. This moves and deletes folders, so it runs only in the
# container: scripts/test.sh sh scripts/demo/working.sh
#
# Prints one line for each recording: its name, the terminal's width and
# height, then the times and everything the terminal received, as base64. The
# seconds from the yes to the result go to the other output.
#
# SIZE is the share of the packages to make, in percent. With PART, someone
# quits as soon as the screen shows that text. With UNDO, someone brings back
# the worktree of that name as soon as it's set aside. With LATER, a check an
# hour later deletes what was set aside, and prints its seconds too.
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
"$root/scripts/disposable-only.sh" true
exec 3>&1 1>&2
cd "$root"
size=${SIZE:-100}
work=$(mktemp -d)
CARGO_PROFILE_DEV_OPT_LEVEL=3 cargo build --locked --offline &
build=$!
gcc -shared -fPIC -O2 -o $work/clock.so scripts/demo/clock.c -ldl

day=86400
export DEMO_LATER=$((8 * day + 600))
bin="$HOME/.local/bin"
mkdir -p "$HOME/dev" "$bin" "$work/pulls"
export PATH="$bin:$PATH" DEMO="$work"
export GIT_CONFIG_GLOBAL="$work/gitconfig" GIT_CONFIG_NOSYSTEM=1
git config --global user.name "Sam Rivera"
git config --global user.email "sam@example.invalid"

# GitHub, with the time that an answer takes.
cat > "$bin/gh" <<'EOF'
#!/bin/sh
sleep "${DEMO_ANSWER:-0.6}"
for path; do :; done
case $path in
  */pulls\?*) cat "$DEMO/pulls/${path##*%3A}" 2>/dev/null || echo '[]' ;;
  */pulls/*) cat "$DEMO/pulls/${path##*/}" ;;
  repos/*) printf '{"full_name":"%s","id":7}\n' "${path#repos/}" ;;
esac
EOF
# A system that starts jobs. Nothing starts here.
cat > "$bin/systemctl" <<'EOF'
#!/bin/sh
case "$*" in
  *restart*) touch "$DEMO/timer" ;;
  *disable*|*stop*) rm -f "$DEMO/timer" ;;
  *is-active*) test -e "$DEMO/timer" ;;
esac
EOF
chmod +x "$bin/gh" "$bin/systemctl"

# Packages of 200 files each, as npm would have installed them.
packages() { echo $(($1 * size / 100)); }
perl -e '
  my ($to, $n) = @ARGV;
  for my $p (1 .. $n) {
    my $dir = "$to/pkg$p";
    mkdir "$to"; mkdir $dir; mkdir "$dir/lib";
    open F, ">", "$dir/package.json"; print F qq({"name":"pkg$p","version":"1.0.$p"}\n); close F;
    for my $f (1 .. 199) {
      open F, ">", "$dir/lib/$f.js";
      print F "// $p $f\n" . ("x" x (200 + ($p * 7919 + $f * 104729) % 9000));
      close F;
    }
  }' "$work/packages" "$(packages 300)"

project() {
  mkdir -p "$HOME/dev/$1/src"
  cd "$HOME/dev/$1"
  git init -q -b main
  git remote add origin "https://github.com/sam/$1.git"
  printf '{"name":"%s","private":true,"scripts":{"build":"vite build"},"devDependencies":{"vite":"^7"}}\n' "$1" > package.json
  printf 'dist/\nnode_modules/\n.claude/\n' > .gitignore
  printf '<!doctype html>\n<script type="module" src="/src/main.ts"></script>\n' > index.html
  perl -e 'for (1 .. 600) { open F, ">", "src/part$_.ts"; print F "export const part$_ = \"" . ("y" x ($_ * 13 % 7000)) . "\";\n" }'
  printf 'console.log("%s")\n' "$1" > src/main.ts
  git add .
  git commit -q -m "Start $1"
  git update-ref refs/remotes/origin/main main
  git symbolic-ref refs/remotes/origin/HEAD refs/remotes/origin/main
}
number=0
# worktree PROJECT NAME PACKAGES BUILD-MEGABYTES [open]
worktree() {
  repo="$HOME/dev/$1" tree="$HOME/dev/$1/.claude/worktrees/$2" n=$(packages "$3")
  git -C "$repo" worktree add -q -b "claude/$2" "$tree"
  cd "$tree"
  printf '// %s\n' "$2" >> src/page.ts
  if [ "$n" -gt 0 ]; then
    mkdir node_modules
    perl -e '
      my $n = shift;
      my $all = join ",", map { qq("node_modules/pkg$_":{"version":"1.0.$_","resolved":"https://registry.npmjs.org/pkg$_","integrity":"sha512-$_"}) } 1 .. $n;
      open F, ">", "package-lock.json"; print F qq({"lockfileVersion":3,"packages":{$all}}\n); close F;
      open F, ">", "$ENV{DEMO}/record"; print F qq({"lockfileVersion":3,"packages":{$all}}\n); close F;' "$n"
    seq 1 "$n" | sed "s|^|$work/packages/pkg|" | xargs cp -a -t node_modules
    cp "$work/record" node_modules/.package-lock.json
  fi
  git add .
  git commit -q -m "Work on $2"
  if [ "$4" -gt 0 ]; then
    mkdir -p dist/assets
    printf '<!doctype html>\n<script type="module" src="/assets/index-4f9a2c1e.js"></script>\n' > dist/index.html
    fallocate -l "$4MB" dist/assets/index-4f9a2c1e.js
  fi
  if [ "${5:-}" != open ]; then
    number=$((number + 1))
    name=$(printf 'claude/%s' "$2" | od -An -v -tx1 | tr -d ' \n' | tr a-f A-F | sed 's/../%&/g')
    pull=$(printf '{"number":%s,"state":"closed","merged":true,"merged_at":"%s","head":{"ref":"claude/%s","sha":"%s","repo":{"id":7}},"base":{"ref":"main","repo":{"id":7}}}' \
      "$number" "$(date -u -d '+10 minutes' +%Y-%m-%dT%H:%M:%SZ)" "$2" "$(git rev-parse HEAD)")
    echo "[$pull]" > "$work/pulls/$name"
    echo "$pull" > "$work/pulls/$number"
  fi
}

project atlas
project notes
project studio
worktree atlas checkout 300 2400
worktree studio brand-colors 200 900
worktree notes quick-search 150 600
worktree atlas cart 150 0
worktree studio hero-video 100 300
worktree notes tags 100 0
worktree studio footer 50 0
worktree atlas login 0 0
worktree atlas coupons 0 0 open
worktree studio layout 0 0 open
mkdir -p "$HOME/.claude/sessions" "$HOME/.claude/projects"
unset GIT_CONFIG_GLOBAL GIT_CONFIG_NOSYSTEM
echo "$(find "$HOME/dev" -type f | wc -l) files, $(du -sh "$HOME/dev" | cut -f1)"

wait "$build"
cp "$root/target/debug/botmop" "$bin/"
sync

height=24
cd /
files=$(mktemp -d)
mkfifo "$files/keys"
: > "$files/screen"
export TERM=xterm-256color COLORTERM=truecolor
timeout 900 script -q -f --log-out "$files/screen" --log-timing "$files/times" -c \
  "stty cols 80 rows $height; cd; LD_PRELOAD=$work/clock.so ~/.local/bin/botmop ${OPTIONS:-}" \
  < "$files/keys" > /dev/null &
terminal=$!
trap 'kill "$terminal" 2> /dev/null || true' EXIT
exec 4> "$files/keys"
press() { printf '%b' "$1" >&4; }
# What the terminal shows now. Botmop moves to a place, sets a style or writes.
view() {
  perl -CSD -0777 -ne '
    my ($x, $y, @rows) = (0, 0);
    while (/\G(?:\e\[([0-9;?]*)([A-Za-z])|\e\][^\a]*\a|\e.|(.))/gs) {
      my ($at, $does, $char) = ($1, $2 // "", $3);
      if (defined $char) {
        if ($char eq "\r") { $x = 0 } elsif ($char eq "\n") { $y++ } else { $rows[$y][$x++] = $char }
      } elsif ($does eq "H") {
        ($y, $x) = map { ($_ || 1) - 1 } (split(/;/, $at), 0, 0)[0, 1];
      } elsif ($does eq "J") { @rows = () }
    }
    print join("", map { $_ // " " } @$_), "\n" for map { $_ // [] } @rows' "$files/screen"
}
# Wait until it shows this, for a while.
shows() {
  tries=${2:-600}
  until view | grep -q "$1"; do
    tries=$((tries - 1))
    if [ "$tries" = 0 ] || ! kill -0 "$terminal"; then
      echo "Botmop never said $1:"
      view
      exit 1
    fi
    sleep 0.1
  done
}
shows '10 worktrees'; sleep 1
press a; shows 'Clean up these'; sleep 1
began=$(date +%s.%N)
press '\r'; shows 'Goes now'
echo "The list took $(echo "$(date +%s.%N) $began" | awk '{ print $1 - $2 }') seconds"
sleep 1
# Someone goes on in one of them after the list was made.
echo '// One more idea' >> "$HOME/dev/notes/.claude/worktrees/quick-search/src/page.ts"
began=$(date +%s.%N)
press y
if [ -n "${PART:-}" ]; then
  # Leave partway. What is on its way arrives first.
  shows "$PART" 6000
  press q
elif [ -n "${UNDO:-}" ]; then
  shows "$UNDO.*Set aside" 6000
  # The list goes from the top down, so this is one above the next.
  press '\033[A'; shows 'u undo'; sleep 1
  # Once the work is over, the same key brings back all of them.
  shows 'Setting aside' 1
  asked=$(date +%s.%N)
  press u; shows "Brought back .*$UNDO"
  echo "The undo took $(echo "$(date +%s.%N) $asked" | awk '{ print $1 - $2 }') seconds"
  shows "${END:-Set aside 6 of 8}" 6000
else
  shows "${END:-Set aside 7 of 8}" 6000
fi
echo "The work took $(echo "$(date +%s.%N) $began" | awk '{ print $1 - $2 }') seconds"
if [ -z "${PART:-}" ]; then
  sleep 3
  press q
fi
exec 4>&-
wait "$terminal" || true
if [ -n "${LATER:-}" ]; then
  export DEMO_LATER=$((DEMO_LATER + 3900))
  sync
  began=$(date +%s.%N)
  LD_PRELOAD=$work/clock.so "$bin/botmop" run --plain
  echo "The next check took $(echo "$(date +%s.%N) $began" | awk '{ print $1 - $2 }') seconds"
fi
ls "$HOME/dev"/*/.claude/worktrees
echo "working 80 $height $(base64 -w 0 "$files/times") $(base64 -w 0 "$files/screen")" >&3
