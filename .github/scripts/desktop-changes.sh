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

site_or_docs_only() {
    local path='' seen=false
    while IFS= read -r -d '' path; do
        case "$path" in
            site/?*|docs/?*|README.md|RELEASING.md|CONTRIBUTING.md|SECURITY.md|.github/workflows/site.yml)
                seen=true ;;
            *) return 1 ;;
        esac
    done
    [[ "$seen" == true && -z "$path" ]]
}

# Disable rename detection so moving code into site/ or docs/ counts the deletion too.
# pipefail also catches a failed diff that emitted a partial list of files.
desktop=true
if valid_base &&
    git diff --no-renames --no-ext-diff --no-relative --ignore-submodules=none \
        --name-only -z "${BASE_SHA}^{commit}" HEAD -- | site_or_docs_only; then
    desktop=false
fi

echo "Desktop checks required: $desktop" >&2
echo "desktop=$desktop"
