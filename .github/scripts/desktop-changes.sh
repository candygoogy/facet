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
# Only publish the classification if Git finished successfully (including after partial output).
if valid_base &&
    result=$(git diff --no-renames --no-ext-diff --no-relative --ignore-submodules=none \
        --name-only -z "$BASE_SHA^{commit}" HEAD -- | classify_changes); then
    printf '%s\n' "$result"
else
    printf 'desktop=true\nfaults=true\n'
fi
