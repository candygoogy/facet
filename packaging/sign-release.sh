#!/usr/bin/env bash
# Run from the release commit. Only the signing step needs the secret key (RELEASING.md).
set -euo pipefail

fail() { echo "sign-release: $*" >&2; exit 1; }
mode=sign
case ${1:-} in
    --download|--dry-run|--publish) mode=$1; shift ;;
esac
usage="usage: sign-release.sh --download X.Y.Z [folder] | sign-release.sh [--dry-run|--publish] X.Y.Z <folder>"
version=${1:?$usage}
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "$version isn't X.Y.Z"
[[ $# = 2 || ($mode = --download && $# = 1) ]] || fail "$usage"
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
export GH_HOST=github.com
repo=candygoogy/facet
[ "${FACET_REPO:-$repo}" = "$repo" ] || fail "Facet releases require $repo"
tag=v$version
installer=facet-setup-$version.exe
commit=$(git -C "$here" rev-parse --verify HEAD)
folder=${2:-$here/../target/ci-release/$tag}
minisign=${MINISIGN:-minisign}
read -r pub _ <<<"${FACET_RELEASE_KEYS:-}"
pub=${pub:-$here/keys/release.pub}
key=${FACET_SIGN_KEY:-}
# Keep relative paths valid after changing to the signing directory.
case $pub in /*|[A-Za-z]:*) ;; *) pub=$PWD/$pub ;; esac
case $key in ''|/*|[A-Za-z]:*) ;; *) key=$PWD/$key ;; esac

# A rerun keeps its ID but changes the attempt. Check the source too, since
# --publish takes its run ID from the signing folder.
check_run() {
    local state expected
    state=$(gh api "repos/$repo/actions/runs/$run" --jq 'select(.event == "push" or .event == "workflow_dispatch")
        | [.path,.head_branch,.head_sha,.run_attempt,.status,.conclusion] | @tsv') || fail "cannot read run $run"
    expected=$(printf '.github/workflows/ci.yml\tmain\t%s\t%s\tcompleted\tsuccess' "$commit" "$attempt")
    [[ ${state%$'\r'} = "$expected" ]] || fail "run $run changed or is not successful main CI at $commit"
}

# Pin the numeric ID, even if a draft is later recreated under the same tag.
read_draft() {
    local sha current_tag draft
    sha=$(gh api "repos/$repo/commits/tags/$tag" --jq .sha) || fail "cannot resolve tag $tag"
    [[ ${sha%$'\r'} = "$commit" ]] || fail "$tag points to $sha, expected $commit"
    remote=$(gh release view "$tag" --repo "$repo" --json databaseId,tagName,isDraft,assets \
        --jq '[.databaseId,.tagName,.isDraft,(.assets | sort_by(.name)[] | .name,.state,.digest)] | @tsv') ||
        fail "cannot read draft $tag"
    remote=${remote%$'\r'}
    IFS=$'\t' read -r current_id current_tag draft _ <<<"$remote"
    [[ $current_id =~ ^[1-9][0-9]*$ && $current_tag = "$tag" ]] || fail "invalid release ID or tag"
    [[ $draft = true ]] || fail "$tag is published already or missing its draft status"
}

# Compare exactly the expected names, upload states and digests. A missing digest fails too.
check_draft() {
    local expected file hash
    expected="$id"$'\t'"$tag"$'\ttrue'
    for file in "$@" "$installer"; do
        [[ -f $file && ! -L $file ]] || fail "missing or invalid $file"
        hash=$(sha256sum -- "$file")
        expected+=$'\t'"$file"$'\tuploaded\tsha256:'"${hash%% *}"
    done
    check_run
    read_draft
    [[ $remote = "$expected" ]] || fail "draft $id changed or has missing or mismatched asset digests"
}

upload() {
    gh api "https://uploads.github.com/repos/$repo/releases/$id/assets?name=$1" \
        --method POST --header 'Content-Type: application/octet-stream' --input "$1" --silent
}

if [[ $mode = sign || $mode = --download ]]; then
    mkdir -p -- "$folder"
    [[ -z $(ls -A -- "$folder") ]] || fail "$folder isn't empty"
fi
target=${CARGO_TARGET_DIR:-$here/../target}
mkdir -p -- "$target"
tmp=$(mktemp -d "$(cd "$target" && pwd)/facet-ci.XXXXXX")
trap 'rm -rf -- "$tmp"' EXIT

if [[ $mode != --download ]]; then
    read_draft
    id=$current_id
    initial=$remote
    if [[ $mode = sign ]]; then
        gh release download "$tag" --repo "$repo" --dir "$folder"
    fi
fi

if [[ $mode = --publish ]]; then
    [[ -f $folder/.release && ! -L $folder/.release ]] || fail "missing signing receipt"
    read -r saved_id saved_commit run attempt <"$folder/.release" || fail "invalid signing receipt"
    [[ $saved_id = "$id" && $saved_commit = "$commit" ]] || fail "release or commit changed since signing"
else
    selection=$(gh run list --repo "$repo" --workflow ci.yml --branch main --commit "$commit" \
        --status success --json databaseId,attempt,event \
        --jq 'map(select(.event == "push" or .event == "workflow_dispatch")) | .[0] | select(.) | [.databaseId,.attempt] | @tsv') ||
        fail "cannot look up CI for $commit"
    IFS=$'\t' read -r run attempt <<<"${selection%$'\r'}"
fi
[[ $run =~ ^[1-9][0-9]*$ && $attempt =~ ^[1-9][0-9]*$ ]] || fail "no successful main CI run for $commit"
if [[ $mode = --publish ]]; then check_run; fi

# Fetch the named file afresh. An attestation alone proves neither its original
# filename nor that the run completed successfully.
gh run download "$run" --repo "$repo" --name facet-setup --dir "$tmp" ||
    fail "cannot download facet-setup from run $run (artifacts expire after 14 days)"
[[ -f $tmp/$installer && ! -L $tmp/$installer ]] || fail "missing or invalid $installer in run $run"
gh attestation verify "$tmp/$installer" --repo "$repo" --signer-workflow "$repo/.github/workflows/ci.yml" \
    --source-ref refs/heads/main --source-digest "$commit" --deny-self-hosted-runners ||
    fail "cannot verify $installer against $repo CI on main at $commit (see gh above)"
if [[ $mode = --download ]]; then
    check_run
    mv -- "$tmp/$installer" "$folder/"
    echo "sign-release: verified $folder/$installer from run $run at $commit"
    exit 0
fi

cd -- "$folder"
sums=$(cd "$tmp" && sha256sum -- "$installer")
check_files() {
    local file
    [[ -f $installer && ! -L $installer ]] || fail "$installer is missing"
    if [[ -e SHA256SUMS.txt || -L SHA256SUMS.txt ]]; then
        if [[ ! -f SHA256SUMS.txt || -L SHA256SUMS.txt ]] || ! printf '%s\n' "$sums" | cmp -s - SHA256SUMS.txt; then
            fail "SHA256SUMS.txt doesn't list exactly the CI installer with one LF ending"
        fi
    fi
    cmp -s -- "$installer" "$tmp/$installer" || fail "$installer differs from the CI download"
    unset GLOBIGNORE
    shopt -s dotglob
    for file in *; do
        case $file in
            "$installer"|SHA256SUMS.txt|SHA256SUMS.txt.minisig) ;;
            .release) [[ $mode = --publish ]] || fail "unexpected release receipt" ;;
            *) fail "$file doesn't belong in the release" ;;
        esac
    done
}

check_files
if [[ $mode != --publish ]]; then
    [[ -f $key ]] || fail "set FACET_SIGN_KEY to the secret key file"
    [[ ! -e SHA256SUMS.txt.minisig && ! -L SHA256SUMS.txt.minisig ]] || fail "signature already present. Check the original signing folder"
    existing=()
    if [[ -f SHA256SUMS.txt ]]; then existing=(SHA256SUMS.txt); fi
    check_draft "${existing[@]}"
    [[ $remote = "$initial" ]] || fail "draft changed during download"
    if [[ ${#existing[@]} = 0 ]]; then printf '%s\n' "$sums" >SHA256SUMS.txt; fi
    "$minisign" -S -s "$key" -t "facet $tag" -m SHA256SUMS.txt -x SHA256SUMS.txt.minisig || fail "signing failed"
    check_files
fi

signed_for=$("$minisign" -V -H -Q -p "$pub" -m SHA256SUMS.txt -x SHA256SUMS.txt.minisig) ||
    fail "the signature doesn't verify with $pub"
[[ ${signed_for%$'\r'} = "facet $tag" ]] || fail "signature is for a different version"

if [[ $mode = --publish ]]; then
    check_draft SHA256SUMS.txt SHA256SUMS.txt.minisig
    [[ $remote = "$initial" ]] || fail "draft changed during verification"
    gh api "repos/$repo/releases/$id" --method PATCH --field draft=false --silent
    echo "sign-release: published $tag"
elif [[ $mode = --dry-run ]]; then
    echo "sign-release: dry run. Signed locally, nothing uploaded."
else
    if [[ ${#existing[@]} = 0 ]]; then
        check_draft
        upload SHA256SUMS.txt
    fi
    check_draft SHA256SUMS.txt
    printf '%s\n' "$id $commit $run $attempt" >.release
    upload SHA256SUMS.txt.minisig
    check_draft SHA256SUMS.txt SHA256SUMS.txt.minisig
    echo "sign-release: $tag is signed. Keep this folder for --publish."
fi
