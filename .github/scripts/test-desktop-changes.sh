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

# GitHub's answers: the runs in runs.json, and in jobs-<run>.json how their fault tests ended.
gh() {
    local file
    case $2 in
        */workflows/ci.yml/runs\?branch=main\&per_page=100) file=runs.json ;;
        */actions/runs/*/jobs\?*) file=${2##*/runs/}; file=jobs-${file%%/*}.json ;;
        *) return 1 ;;
    esac
    [[ $1 == api && $3 == --jq ]] && jq -r "$4" "$api/$file"
}
export -f gh
export GITHUB_REPOSITORY=owner/facet GITHUB_RUN_ID=99 GITHUB_RUN_ATTEMPT=1
export api=$scratch/.git/api
mkdir "$api"

# Each argument is one run, newest first: <commit>:<event>:<jobs>[:<end of the run>]. The jobs are the
# ends of the paths, marker and two fault jobs: "-" is not listed, nothing is still running.
passed=success,success,success,success
unneeded=success,skipped,skipped,-
runs() {
    local run id=0 sha event jobs end
    for run in "$@"; do
        id=$((id + 1))
        IFS=: read -r sha event jobs end <<< "$run"
        jq -n --arg jobs "$jobs" '["No local paths", "Installer markers", "Installer faults (1)", "Installer faults (2)"]
            as $names | [$jobs | split(",") | to_entries[] | select(.value != "-") |
            {name: $names[.key], conclusion: (if .value == "" then null else .value end)}] |
            {jobs: (. + [{name: "rustfmt", conclusion: "failure"}])}' > "$api/jobs-$id.json"
        jq -n --argjson id "$id" --arg sha "$sha" --arg event "$event" --arg end "${end:-failure}" \
            '{id: $id, head_sha: $sha, event: $event, conclusion: $end}'
    done | jq -s '{workflow_runs: .}' > "$api/runs.json"
}

# The fault tests last passed on the commit before, unless the fifth argument says otherwise.
check() {
    local desktop=$1 event=$2 base=$3 faults=${4:-false} result expected
    [[ ${5:-} == as-recorded ]] || runs "$(git rev-parse --verify --quiet "${base:-HEAD}" || true):push:$passed"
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

# After an installer change whose fault tests did not pass, every later push runs them.
good=$(git rev-parse HEAD)
mkdir -p installer
echo broken > installer/snip.iss
git add .
git commit -qm installer
red=$(git rev-parse HEAD)
echo guide > docs/later.md
git add .
git commit -qm docs
docs=$(git rev-parse HEAD)
echo core > core.rs
git add .
git commit -qm core
core=$(git rev-parse HEAD)
runs "$good:push:$passed"
check true push "$docs" true as-recorded
git switch -q --detach "$docs"
check true push "$red" true as-recorded
# Neither a run that didn't need them nor a pull request counts as a pass.
runs "$red:push:$unneeded" "$red:pull_request:$passed" "$good:push:$passed"
check true push "$red" true as-recorded
runs "$red:push:$unneeded"
check true push "$red" true as-recorded
runs "1111111111111111111111111111111111111111:push:$passed"
check true push "$red" true as-recorded
# Once they passed, a push that leaves the installer alone skips them again.
runs "$red:push:$unneeded" "$red:workflow_dispatch:$passed"
check false push "$red" false as-recorded
# The repeat of a run always runs them.
GITHUB_RUN_ATTEMPT=2 check true push "$red" true as-recorded
# The latest run that needed them counts, even if the installer is what it was when they last
# passed: a part failed, was cancelled or still runs, or none was reached or needed yet.
for jobs in success,success,success,failure success,success,success,cancelled success,success,success, \
            success,failure,success,success success,success,-,- success,success,skipped,- \
            failure,skipped,skipped,- success,-,-,- ,-,-,- -,-,-,- "$unneeded:cancelled"; do
    runs "$red:push:$unneeded" "$red:push:$jobs" "$red:push:$passed"
    check true push "$red" true as-recorded
done
# This run's own jobs say nothing yet.
runs "$docs:push:,-,-,-" "$red:push:$passed"
GITHUB_RUN_ID=1 check false push "$red" false as-recorded
# GitHub not answering is no pass. Pull requests don't ask.
rm "$api/jobs-1.json"
check true push "$red" true as-recorded
rm "$api/runs.json"
check true push "$red" true as-recorded
git switch -qc docs-merge "$red"
git merge -q --no-ff -m docs "$docs"
check false pull_request "$red" false as-recorded
runs "$red:push:$passed"
git switch -q --detach "$core"
check true push "$docs" false as-recorded

# Even valid-looking output must not suppress checks if Git failed.
git() { printf 'README.md\0'; return 1; }
export -f git
check true push "$base" true
git() { printf 'docs/ok\0installer/truncated'; }
export -f git
check true push "$base" true
