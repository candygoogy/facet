#!/usr/bin/env bash
# HEAD is the PR merge result or the pushed commit. Run the desktop jobs
# unless a complete, nonempty diff proves that no desktop inputs changed.
set -euo pipefail
export LC_ALL=C
shopt -u nocasematch

valid_base() {
    [[ ${BASE_SHA:-} =~ ^([[:xdigit:]]{40}|[[:xdigit:]]{64})$ ]] || return 1
    case ${EVENT_NAME:-} in
        push) return 0 ;;
        pull_request)
            # Only trust a PR diff against the base of the merge we checked out.
            git rev-parse --verify --quiet HEAD^2 >/dev/null &&
                [[ $(git rev-parse --verify HEAD^1) == "$BASE_SHA" ]] ;;
        *) return 1 ;;
    esac
}

classify_changes() {
    local path='' seen=false desktop=false faults=false
    while IFS= read -r -d '' path; do
        [[ -n "$path" ]] || return 1
        seen=true
        case "$path" in
            site/?*|docs/?*|README.md|RELEASING.md|CONTRIBUTING.md|SECURITY.md|.github/workflows/site.yml)
                continue ;;
            Cargo.toml|installer/*|crates/snip-update/*|.github/scripts/test-update*.ps1|.github/scripts/update-*|\
            .github/scripts/*desktop-changes.sh|.github/actions/*|.github/workflows/ci.yml)
                faults=true ;;
        esac
        desktop=true
    done
    [[ "$seen" == true && -z "$path" ]] || return 1
    printf 'desktop=%s\nfaults=%s\n' "$desktop" "$faults"
}

# Disable rename detection so moving code into site/ or docs/ counts the deletion too.
# Fails if Git does (including after partial output).
changes_since() {
    git diff --no-renames --no-ext-diff --no-relative --ignore-submodules=none \
        --name-only -z "$1^{commit}" HEAD -- | classify_changes
}

# The commit of the latest run on main that needed the installer fault tests, if they passed there.
# Only a run that decided against them (their marker tests are skipped too) is passed over. One that
# is still running, was cancelled or never reached them proves nothing.
last_fault_pass() {
    local runs id sha end result
    runs=$(gh api "repos/$GITHUB_REPOSITORY/actions/workflows/ci.yml/runs?branch=main&per_page=100" --jq '
        .workflow_runs[] | select(.event == "push" or .event == "workflow_dispatch") |
        "\(.id) \(.head_sha) \(.conclusion)"') || return 1
    while read -r id sha end; do
        [[ $id != "$GITHUB_RUN_ID" ]] || continue
        [[ $end != cancelled ]] || return 1
        result=$(gh api "repos/$GITHUB_REPOSITORY/actions/runs/$id/jobs?per_page=100" --jq '
            def ends(name): [.jobs[] | select(.name | startswith(name)) | .conclusion];
            if ends("Installer faults (") != [] and all(ends("Installer ")[]; . == "success") then "passed"
            elif ends("No local paths") == ["success"] and ends("Installer markers") == ["skipped"] then "unneeded"
            else "open" end') || return 1
        case $result in
            passed) printf '%s\n' "$sha"; return 0 ;;
            unneeded) ;;
            *) return 1 ;;
        esac
    done <<< "$runs"
    return 1
}

# Whether the fault tests passed on main with the same installer inputs as HEAD.
faults_covered() {
    local passed since
    # A repeated run can't see how its own earlier attempt ended.
    [[ $GITHUB_RUN_ATTEMPT == 1 ]] || return 1
    passed=$(last_fault_pass) && since=$(changes_since "$passed") && [[ $since == *faults=false ]]
}

# A push looks further back than its own changes: after a failed, cancelled or skipped fault
# test, every push runs them until they pass. Pull requests attest nothing and don't need this.
if valid_base && result=$(changes_since "$BASE_SHA") &&
    { [[ $EVENT_NAME != push || $result == *faults=true ]] || faults_covered; }; then
    printf '%s\n' "$result"
else
    printf 'desktop=true\nfaults=true\n'
fi
