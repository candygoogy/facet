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

# Pure documentation and each repository guide skip the desktop jobs.
before_docs=$(git rev-parse HEAD)
mkdir -p docs/images crates/sample/src
echo guide > docs/guide.md
touch docs/images/example.svg
git add docs
git commit -qm docs
check false push "$before_docs"
check true workflow_dispatch "$before_docs"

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

# Even valid-looking output must not suppress checks if Git failed.
git() { printf 'README.md\0'; return 1; }
export -f git
check true push "$base"
