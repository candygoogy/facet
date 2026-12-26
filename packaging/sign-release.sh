#!/usr/bin/env bash
# Run from the release commit (RELEASING.md). --download gets and verifies the CI
# installer before drafting. Signing checks the tag and verifies the draft afresh.
# --dry-run checks files already in <folder> and signs there, with no uploads.
set -euo pipefail

mode=sign
case ${1:-} in
    --download|--dry-run) mode=$1; shift ;;
esac
usage="usage: sign-release.sh --download X.Y.Z | sign-release.sh [--dry-run] X.Y.Z <folder>"
version=${1:?$usage}
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || {
    echo "sign-release: $version isn't X.Y.Z" >&2
    exit 2
}
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=candygoogy/facet
tag=v$version
installer=facet-setup-$version.exe
commit=$(git -C "$here" rev-parse --verify HEAD)

fail() {
    echo "sign-release: $1" >&2
    exit 1
}

# Never let an old repository override silently redirect a release.
[ "${FACET_REPO:-$repo}" = "$repo" ] || fail "Facet releases require $repo"

verify_installer() {
    [ -f "$1" ] && [ ! -L "$1" ] || fail "missing or invalid $1"
    gh attestation verify "$1" --repo "$repo" --signer-workflow "$repo/.github/workflows/ci.yml" \
        --source-ref refs/heads/main --source-digest "$commit" --deny-self-hosted-runners ||
        fail "cannot verify $installer against $repo CI on main at $commit (see gh above)"
}

# Paths stay right after the `cd` into the folder below.
abs() {
    case $1 in
    /* | [A-Za-z]:*) echo "$1" ;;
    *) echo "$PWD/$1" ;;
    esac
}
built=$(abs "${FACET_BUILT:-$here/../target/ci-release/$tag}")

if [ "$mode" = --download ]; then
    [ "$#" = 1 ] || fail "$usage"
    run=$(gh run list --repo "$repo" --workflow ci.yml --branch main --commit "$commit" \
        --status success --json databaseId,event \
        --jq 'map(select(.event == "push" or .event == "workflow_dispatch")) | .[0].databaseId // empty') ||
        fail "cannot look up CI for $commit"
    run=${run%$'\r'}
    [[ $run =~ ^[0-9]+$ ]] || fail "no successful main CI run for $commit"
    mkdir -p "$built"
    [ -z "$(ls -A "$built")" ] || fail "$built isn't empty"
    # Keep an unverified download out of the path used for the draft.
    tmp=$(mktemp -d "$built/.download.XXXXXX")
    trap 'rm -rf -- "$tmp"' EXIT
    gh run download "$run" --repo "$repo" --name facet-setup --dir "$tmp" ||
        fail "cannot download facet-setup from run $run (artifacts expire after 14 days)"
    verify_installer "$tmp/$installer"
    mv -- "$tmp/$installer" "$built/"
    echo "sign-release: verified $built/$installer from run $run at $commit"
    exit 0
fi

[ "$#" = 2 ] || fail "$usage"
folder=${2:?$usage}
minisign=${MINISIGN:-minisign}
[ -n "${FACET_SIGN_KEY:-}" ] || {
    echo "sign-release: set FACET_SIGN_KEY to the secret key file" >&2
    exit 2
}
key=$(abs "$FACET_SIGN_KEY")
main_pub=$here/keys/release.pub
if [ -n "${FACET_RELEASE_KEYS:-}" ]; then
    read -r -a pubs <<<"$FACET_RELEASE_KEYS"
    main_pub=$(abs "${pubs[0]}")
fi

[ -x "$minisign" ] || command -v "$minisign" >/dev/null || fail "no minisign at $minisign"
[ -f "$main_pub" ] ||
    fail "no public key at $main_pub; create the key pair first (packaging/keys/README.md)"
[ -f "$key" ] || fail "no secret key at $key"
[ -f "$built/$installer" ] && [ ! -L "$built/$installer" ] ||
    fail "no $installer in $built. Run sign-release.sh --download $version first"

# Resolve the actual remote tag. A draft's targetCommitish can just be a branch.
tag_commit=$(gh api "repos/$repo/commits/tags/$tag" --jq .sha) || fail "cannot resolve tag $tag"
[ "${tag_commit%$'\r'}" = "$commit" ] || fail "$tag points to $tag_commit, expected $commit"

# 1. The draft's files.
if [ "$mode" = sign ]; then
    draft=$(gh release view "$tag" --repo "$repo" --json isDraft --jq .isDraft) || fail "no release $tag"
    [ "${draft%$'\r'}" = true ] || fail "$tag is published already. Only a draft is signed"
    mkdir -p "$folder"
    [ -z "$(ls -A "$folder")" ] || fail "$folder isn't empty"
    gh release download "$tag" --repo "$repo" --dir "$folder"
fi
cd "$folder"

# 2. Compare with the CI download, then verify the draft itself before using the key.
sums=$(cd "$built" && sha256sum -- "$installer")
refused=0
refuse() {
    echo "sign-release: $1" >&2
    refused=1
}
unset GLOBIGNORE
shopt -s nullglob dotglob
for f in *; do
    case $f in
    "$installer")
        if [[ ! -f $f || -L $f ]] || ! cmp -s -- "$f" "$built/$installer"; then
            refuse "$f differs from the CI download ($built)"
        fi
        ;;
    SHA256SUMS.txt)
        # The draft keeps this file. Even a different line ending invalidates the signature.
        if [[ ! -f $f || -L $f ]] || ! printf '%s\n' "$sums" | cmp -s - "$f"; then
            refuse "$f doesn't list exactly the CI installer with one LF ending"
        fi
        ;;
    # Replaced below.
    SHA256SUMS.txt.minisig) ;;
    *) refuse "$f doesn't belong in the release" ;;
    esac
done
[ -e "$installer" ] || refuse "$installer is missing"
[ $refused = 0 ] || fail "$tag differs from the CI download. Nothing is signed"
verify_installer "$installer"
[ "$(sha256sum -- "$installer")" = "$sums" ] || fail "$installer changed during verification"

wrote_sums=0
if [ ! -f SHA256SUMS.txt ]; then
    printf '%s\n' "$sums" >SHA256SUMS.txt
    wrote_sums=1
fi
echo "sign-release: the draft matches the verified CI installer for $commit"

# 3. The signature. minisign reads the key and takes its password.
comment="facet $tag"
rm -f SHA256SUMS.txt.minisig
"$minisign" -S -s "$key" -t "$comment" -m SHA256SUMS.txt -x SHA256SUMS.txt.minisig ||
    fail "signing failed"

# 4. It verifies with the main public key, for this version. -Q prints only the trusted
# comment, once the signature and the comment check out.
signed_for=$("$minisign" -V -H -Q -p "$main_pub" -m SHA256SUMS.txt -x SHA256SUMS.txt.minisig) ||
    fail "the new signature doesn't verify with $main_pub"
[ "${signed_for%$'\r'}" = "$comment" ] || fail "the new signature is for \"$signed_for\", not \"$comment\""
echo "sign-release: SHA256SUMS.txt is signed for \"$comment\" and verifies with $(basename "$main_pub")"

# 5. Onto the draft.
uploads=(SHA256SUMS.txt.minisig)
[ $wrote_sums = 0 ] || uploads=(SHA256SUMS.txt "${uploads[@]}")
if [ "$mode" = --dry-run ]; then
    echo "sign-release: dry run: would upload ${uploads[*]} from $folder to $tag"
    exit 0
fi
gh release upload "$tag" --repo "$repo" "${uploads[@]}" --clobber
echo "sign-release: $tag is signed. Check the draft's files on GitHub before publishing."
