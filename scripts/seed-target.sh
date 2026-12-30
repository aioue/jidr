#!/usr/bin/env bash
# Seeds a new checkout's target/ from a sibling git worktree, so the first
# build there doesn't compile every dependency again.
#
#   scripts/seed-target.sh [path/to/another/target]
#
# A new worktree starts with no target/, and its first check, clippy or test
# run rebuilds a few hundred crates. This clones the target/ of the worktree
# that built most recently (or the one you name) with a copy-on-write copy
# (`cp -c` on APFS, `cp --reflink` on Linux), which takes no extra disk space
# until the files change. Cargo then reuses what still matches (registry
# crates don't depend on the checkout's path) and rebuilds the rest, which
# always includes this checkout's own crates.
#
# Does nothing when target/ already exists or no sibling has one. Where the
# file system can't clone, Linux skips the copy and macOS makes a plain one.
# Run it before the first cargo command.
set -euo pipefail

root="$(git rev-parse --show-toplevel)"
dest="${CARGO_TARGET_DIR:-$root/target}"

if [ -e "$dest" ]; then
  echo "seed-target: $dest already exists; nothing to do"
  exit 0
fi

src="${1:-}"
if [ -z "$src" ]; then
  newest=0
  while IFS= read -r worktree; do
    [ "$worktree" = "$root" ] && continue
    stamp="$worktree/target/debug/.fingerprint"
    [ -d "$stamp" ] || continue
    mtime="$(stat -c %Y "$stamp" 2>/dev/null || stat -f %m "$stamp")"
    if [ "$mtime" -gt "$newest" ]; then
      newest="$mtime"
      src="$worktree/target"
    fi
  done < <(git worktree list --porcelain | sed -n 's/^worktree //p')
fi

if [ -z "$src" ] || [ ! -d "$src" ]; then
  echo "seed-target: no other worktree has a target/ to copy; the first build will be a full one"
  exit 0
fi

# Copy next to the destination, then rename, so an interrupted copy never
# leaves a half-filled target/ behind.
tmp="$dest.seed.$$"
trap 'rm -rf "$tmp"' EXIT
case "$(uname -s)" in
  Darwin) clone=(cp -cRp) ;;
  *) clone=(cp -a --reflink=always) ;;
esac
if ! "${clone[@]}" "$src" "$tmp" 2>/dev/null; then
  echo "seed-target: can't clone $src here (no copy-on-write); the first build will be a full one"
  exit 0
fi
mv "$tmp" "$dest"
trap - EXIT
echo "seed-target: cloned $src"
