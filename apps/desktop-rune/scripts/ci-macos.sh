#!/usr/bin/env bash
# The macOS job of .github/workflows/desktop-rune.yml, run on this Mac: the failover for when the
# GitHub macOS runner is unavailable (the job stays queued with no runner for more than about 15
# minutes, or is cancelled with no steps). Run from anywhere:
#
#   apps/desktop-rune/scripts/ci-macos.sh [REF]      # REF defaults to HEAD
#
# It checks REF out into a clean temporary worktree (so uncommitted work cannot change the result
# and the result is about one commit), installs the gateway's locked Python dependencies into a
# throwaway virtualenv (for the control-socket vectors), and runs the job's steps in its order.
# Every step is reported; the exit status is non-zero if any failed. What it prints is local
# evidence for REF: say so when reporting it, it is not a green GitHub job.
set -o pipefail

ref="${1:-HEAD}"
repo="$(git rev-parse --show-toplevel)"
sha="$(git -C "$repo" rev-parse --short "$ref")"
work="$(mktemp -d "${TMPDIR:-/tmp}/rune-ci-macos.XXXXXX")"
trap 'git -C "$repo" worktree remove --force "$work/tree" >/dev/null 2>&1; rm -rf "$work"' EXIT

command -v uv >/dev/null || { echo "ci-macos: uv is required (pm/lock.json pins its version)"; exit 2; }
# rustup's cargo proxy: Homebrew keeps it outside the default PATH.
for dir in /opt/homebrew/opt/rustup/bin "$HOME/.cargo/bin"; do
  [ -d "$dir" ] && PATH="$dir:$PATH"
done
export PATH
command -v cargo >/dev/null && command -v rustup >/dev/null || { echo "ci-macos: rustup and cargo are required"; exit 2; }

git -C "$repo" worktree add --detach "$work/tree" "$ref" >/dev/null || exit 2
export CARGO_INCREMENTAL=0 CARGO_TERM_COLOR=never
failed=()

echo "== ci-macos for $sha ($(uname -sm), $(date '+%Y-%m-%d %H:%M'))"
cd "$work/tree" || exit 2

uv venv --python "$(cat .python-version)" "$work/venv" >/dev/null 2>&1 &&
  uv export --frozen --no-dev --no-emit-project --no-hashes --format requirements-txt -o "$work/deps.txt" >/dev/null 2>&1 &&
  uv pip install --python "$work/venv/bin/python" -r "$work/deps.txt" >/dev/null 2>&1 ||
  { echo "ci-macos: could not prepare the Python dependencies"; exit 2; }
export PATH="$work/venv/bin:$PATH"

cd apps/desktop-rune || exit 2
rustup toolchain install >/dev/null 2>&1

step() {
  local name="$1"
  shift
  echo "-- $name"
  if "$@" >"$work/step.log" 2>&1; then
    echo "   ok"
  else
    echo "   FAILED (last lines):"
    tail -n 25 "$work/step.log" | sed 's/^/   | /'
    failed+=("$name")
  fi
}

step "rustfmt" cargo fmt --all -- --check
step "contract drift" cargo xtask check-drift
step "strings in the catalog" cargo xtask check-strings
step "parity ledger" cargo xtask parity-ledger --check
step "clippy" cargo clippy --workspace --all-targets --locked -- -D warnings
step "test" cargo test --workspace --locked

# A build with nothing changed must compile nothing (hermes-text's build script once broke this).
second() {
  cargo test --workspace --locked --no-run -v >"$work/second.txt" 2>&1 || { tail -n 20 "$work/second.txt"; return 1; }
  if grep -E '^\s+(Dirty|Compiling) ' "$work/second.txt"; then
    echo "a build with nothing changed recompiled the crates above"
    return 1
  fi
}
step "a second build compiles nothing" second

step "golden screens" cargo xtask golden

if [ "${#failed[@]}" -eq 0 ]; then
  echo "== ci-macos for $sha: every step passed"
else
  echo "== ci-macos for $sha: FAILED: ${failed[*]}"
  exit 1
fi
