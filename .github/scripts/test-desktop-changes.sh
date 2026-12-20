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
    local expected=$1 event=$2 base=$3 result
    result=$(EVENT_NAME="$event" BASE_SHA="$base" bash "$detector")
    if [[ $result != "desktop=$expected" ]]; then
        echo "Expected desktop=$expected for $event at $base, got $result" >&2
        exit 1
    fi
}

mkdir -p site .github/workflows
echo core > Cargo.toml
git add .
git commit -qm base
base=$(git rev-parse HEAD)
check true push "$base" # empty
touch README.md RELEASING.md .github/workflows/site.yml site/$'two\nlines'
git add .
git commit -qm site
check false push "$base"
check true pull_request "$base" # no merge commit
check true workflow_dispatch "$base"
check true push ''
check true push 0000000000000000000000000000000000000000
check true push HEAD~1

site=$(git rev-parse HEAD)
git switch -qc site-merge "$base"
git merge -q --no-ff -m site "$site"
check false pull_request "$base"

git mv Cargo.toml site/moved
git commit -qm rename
check true push "$site"
check true push "$base" # mixed, across several commits

renamed=$(git rev-parse HEAD)
git mv site/moved Cargo.toml
git commit -qm restore
restored=$(git rev-parse HEAD)
git switch -qc revert-merge "$renamed"
git merge -q --no-ff -m restore "$restored"
# The PR restores Cargo.toml. A stale base sees only the earlier site changes.
check true pull_request "$base"
check true pull_request "$renamed"

# Even valid-looking output must not suppress checks if Git failed.
git() { printf 'README.md\0'; return 1; }
export -f git
check true push "$base"
