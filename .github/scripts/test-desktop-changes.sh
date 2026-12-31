#!/usr/bin/env bash
# Exercise real commits in a disposable repository, including Git's rename handling.
set -euo pipefail
detector="$(cd "$(dirname "$0")" && pwd)/desktop-changes.sh"
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
cd "$scratch"
git init -q
export GIT_AUTHOR_NAME=test GIT_AUTHOR_EMAIL=test@example.invalid
export GIT_COMMITTER_NAME=test GIT_COMMITTER_EMAIL=test@example.invalid

check() {
    local desktop=$1 event=$2 base=$3 faults=${4:-false} result expected
    expected=$(printf 'desktop=%s\nfaults=%s' "$desktop" "$faults")
    result=$(EVENT_NAME="$event" BASE_SHA="$base" bash "$detector")
    if [[ $result != "$expected" ]]; then
        echo "Expected $expected for $event at $base, got $result" >&2
        exit 1
    fi
}

mkdir -p site .github/workflows
echo core > rust-toolchain.toml
git add .
git commit -qm base
base=$(git rev-parse HEAD)
check true push "$base" true # empty
touch README.md RELEASING.md .github/workflows/site.yml site/$'two\nlines'
git add .
git commit -qm site
check false push "$base"
check true pull_request "$base" true # no merge commit
check true workflow_dispatch "$base" true
check true push '' true
check true push 0000000000000000000000000000000000000000 true
check true push HEAD~1 true

site=$(git rev-parse HEAD)
git switch -qc site-merge "$base"
git merge -q --no-ff -m site "$site"
check false pull_request "$base"

git mv rust-toolchain.toml site/moved
git commit -qm rename
check true push "$site"
check true push "$base" # mixed, across several commits

renamed=$(git rev-parse HEAD)
git mv site/moved rust-toolchain.toml
git commit -qm restore
restored=$(git rev-parse HEAD)
git switch -qc revert-merge "$renamed"
git merge -q --no-ff -m restore "$restored"
# The PR restores rust-toolchain.toml. A stale base sees only the earlier site changes.
check true pull_request "$base" true
check true pull_request "$renamed"

# Pure documentation and each repository guide skip the desktop jobs.
before_docs=$(git rev-parse HEAD)
mkdir -p docs/images crates/sample/src
echo guide > docs/guide.md
touch docs/images/example.svg
git add docs
git commit -qm docs
check false push "$before_docs"
check true workflow_dispatch "$before_docs" true

for guide in CONTRIBUTING.md SECURITY.md; do
    before_guide=$(git rev-parse HEAD)
    touch "$guide"
    git add "$guide"
    git commit -qm "$guide"
    check false push "$before_guide"
done

before_code=$(git rev-parse HEAD)
echo changed >> docs/guide.md
echo 'fn main() {}' > crates/sample/src/main.rs
git add docs crates
git commit -qm mixed
check true push "$before_code"

before_move=$(git rev-parse HEAD)
git mv crates/sample/src/main.rs docs/example.rs
git commit -qm move
check true push "$before_move"

before_delete=$(git rev-parse HEAD)
git rm -q docs/guide.md
git commit -qm delete
check false push "$before_delete"

# Deletions and paths after an ordinary desktop change both count.
for path in installer/snip.iss crates/snip-update/src/install.rs .github/scripts/test-update.ps1 \
            .github/scripts/update-state.ps1 .github/scripts/update-settings.py .github/scripts/update-inno.ps1 \
            .github/scripts/test-update-state.ps1 .github/scripts/desktop-changes.sh \
            .github/scripts/test-desktop-changes.sh .github/actions/package-installer/action.yml \
            .github/workflows/ci.yml Cargo.toml; do
    before=$(git rev-parse HEAD)
    mkdir -p "$(dirname "$path")"
    touch "$path"
    git add "$path"
    git commit -qm "$path"
    check true push "$before" true
done
check true push "$before_code" true

# A release raises only the version, and its installer is the one people get.
before=$(git rev-parse HEAD)
echo 'version = "1.0.0"' > Cargo.toml
touch Cargo.lock README.md
git add .
git commit -qm 'raise the version'
check true push "$before" true

before=$(git rev-parse HEAD)
git mv installer/snip.iss docs/old.iss
git commit -qm moved
check true push "$before" true
before=$(git rev-parse HEAD)
touch crates/snip-update-other.rs .github/scripts/cached-crates.ps1
git add .
git commit -qm unrelated
check true push "$before"

# Even valid-looking output must not suppress checks if Git failed.
git() { printf 'README.md\0'; return 1; }
export -f git
check true push "$base" true
git() { printf 'docs/ok\0installer/truncated'; }
export -f git
check true push "$base" true
