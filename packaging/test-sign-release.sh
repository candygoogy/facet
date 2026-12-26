#!/usr/bin/env bash
# Test the handoff from CI to a draft with a stand-in for gh and a disposable key.
#
# Usage: packaging/test-sign-release.sh   (MINISIGN: the minisign exe, 0.12 or later)
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
minisign=${MINISIGN:-minisign}
[ -x "$minisign" ] || command -v "$minisign" >/dev/null || {
    echo "test-sign-release: no minisign at $minisign" >&2
    exit 2
}
target=${CARGO_TARGET_DIR:-$here/../target}
mkdir -p "$target"
work=$(mktemp -d "$(cd "$target" && pwd)/sign-test.XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir "$work/bin" "$work/artifact"
version=9.9.9
setup=facet-setup-$version.exe
export STUB=$work PATH="$work/bin:$PATH" FACET_BUILT=$work/built
export EXPECTED_SHA
EXPECTED_SHA=$(git -C "$here" rev-parse --verify HEAD)
unset FACET_REPO FACET_SIGN_KEY FACET_RELEASE_KEYS

cat >"$work/bin/gh" <<'GH'
#!/usr/bin/env bash
set -euo pipefail
repo=candygoogy/facet
case "$1 $2" in
"run list")
    [[ $* == "run list --repo $repo --workflow ci.yml --branch main --commit $EXPECTED_SHA --status success --json databaseId,event --jq "* ]] || exit 9
    if [ ! -e "$STUB/no-run" ]; then printf '12345\r\n'; fi
    ;;
"run download")
    [[ $* == "run download 12345 --repo $repo --name facet-setup --dir $9" ]] || exit 9
    cp -r "$STUB/artifact/." "$9/"
    ;;
"api repos/$repo/commits/tags/v9.9.9")
    [ "$3 $4" = "--jq .sha" ] || exit 9
    echo "${TAG_SHA:-$EXPECTED_SHA}"
    ;;
"attestation verify")
    file=$3
    shift 3
    [ "$*" = "--repo $repo --signer-workflow $repo/.github/workflows/ci.yml --source-ref refs/heads/main --source-digest ${ATTESTED_SHA:-$EXPECTED_SHA} --deny-self-hosted-runners" ] ||
        { echo "wrong provenance" >&2; exit 1; }
    [ -f "$STUB/attested" ] || { echo "no attestation" >&2; exit 1; }
    cmp -s -- "$file" "$STUB/attested" || { echo "changed bytes" >&2; exit 1; }
    ;;
"release view") echo "${DRAFT:-true}" ;;
"release download")
    while [ $# -gt 0 ]; do
        [ "$1" != --dir ] || cp -r "$STUB/draft/." "$2/"
        shift
    done
    ;;
"release upload")
    shift 3
    echo "$*" >>"$STUB/uploads"
    for file in "$@"; do
        case "$file" in
        SHA256SUMS.txt|SHA256SUMS.txt.minisig) cp "$file" "$STUB/draft/" || exit 1 ;;
        esac
    done
    ;;
*) exit 9 ;;
esac
GH
cat >"$work/bin/test-minisign" <<'MINISIGN'
#!/usr/bin/env bash
if [ "$1" = -S ]; then touch "$STUB/signed"; fi
exec "$REAL_MINISIGN" "$@"
MINISIGN
chmod +x "$work/bin/gh" "$work/bin/test-minisign"
export REAL_MINISIGN=$minisign MINISIGN=$work/bin/test-minisign
printf 'tested\0installer\r\n' >"$work/artifact/$setup"
failed=0

# Failed downloads must never leave a file at the path given to gh release create.
download() {
    local out code=0
    out=$("$here/sign-release.sh" --download "$version" 2>&1 </dev/null) || code=$?
    if [ "$code" != "$2" ] || [[ $out != *"$3"* ]] ||
        { [ "$2" != 0 ] && [ -e "$work/built/$setup" ]; } ||
        [ -e "$work/signed" ] || [ -e "$work/uploads" ]; then
        echo "FAILED: $1 (exit code $code)"
        printf '%s\n' "$out" | sed 's/^/    /'
        failed=1
    else
        echo "ok: $1"
    fi
}
touch "$work/no-run"
download "no green run for this commit" 1 "no successful main CI run"
rm "$work/no-run"
download "download without provenance" 1 "no attestation"
cp "$work/artifact/$setup" "$work/attested"
other=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
ATTESTED_SHA=$other download "download from another commit" 1 "wrong provenance"
download "verified download needs no key" 0 "from run 12345 at $EXPECTED_SHA"
cmp "$work/attested" "$work/built/$setup"

# -W: a key without a password, for this test only.
"$minisign" -G -W -p "$work/test.pub" -s "$work/test.key" >/dev/null
export FACET_SIGN_KEY=$work/test.key FACET_RELEASE_KEYS=$work/test.pub

# check <name> <exit code> <text its output must hold>: signs $work/draft.
check() {
    local out code=0
    local args=("$version" "$work/out")
    rm -rf "$work/out" "$work/uploads" "$work/signed"
    if [ "${4:-}" = --dry-run ]; then
        cp -r "$work/draft" "$work/out"
        args=(--dry-run "${args[@]}")
    fi
    out=$("$here/sign-release.sh" "${args[@]}" 2>&1 </dev/null) || code=$?
    if [ "$code" != "$2" ] || [[ $out != *"$3"* ]] ||
        { [ "$2" != 0 ] && { [ -e "$work/uploads" ] || [ -e "$work/signed" ] || [ -e "$work/out/SHA256SUMS.txt.minisig" ]; }; }; then
        echo "FAILED: $1 (exit code $code)"
        printf '%s\n' "$out" | sed 's/^/    /'
        failed=1
    elif [ "$code" = 0 ] && { ! cmp -s "$work/draft/SHA256SUMS.txt" "$work/out/SHA256SUMS.txt" ||
        ! cmp -s "$work/draft/SHA256SUMS.txt.minisig" "$work/out/SHA256SUMS.txt.minisig"; }; then
        echo "FAILED: $1 left different bytes on the draft than were signed"
        failed=1
    else
        echo "ok: $1"
    fi
}
draft() {
    rm -rf "$work/draft"
    mkdir "$work/draft"
    cp "$work/built/$setup" "$work/draft/"
}

draft
TAG_SHA=$other check "remote tag points to another commit" 1 "v$version points to $other"
DRAFT=false check "already published" 1 "published already"
ATTESTED_SHA=$other check "wrong commit in the attestation" 1 "wrong provenance"
rm "$work/attested"
check "missing attestation when signing" 1 "no attestation"
check "missing attestation in a dry run" 1 "no attestation" --dry-run
cp "$work/artifact/$setup" "$work/attested"

# Even when both copies agree, modifying any byte must prevent signing.
for offset in 0 6 17; do
    cp "$work/attested" "$work/built/$setup"
    printf '!' | dd of="$work/built/$setup" bs=1 seek="$offset" conv=notrunc status=none
    draft
    check "both copies changed at byte $offset" 1 "changed bytes"
done
cp "$work/attested" "$work/built/$setup"
draft
check "the attested CI installer is signed" 0 "$version is signed"
(cd "$work/built" && sha256sum -- "$setup") | cmp -s - "$work/out/SHA256SUMS.txt" ||
    { echo "FAILED: the signed list differs from the CI installer's" && failed=1; }

draft
(cd "$work/draft" && sha256sum -- "$setup" >SHA256SUMS.txt)
check "a draft with the right list is signed again" 0 "$version is signed"

for ending in '\r\n' '' '\n\n'; do
    draft
    printf '%s%b' "$(cd "$work/built" && sha256sum -- "$setup")" "$ending" >"$work/draft/SHA256SUMS.txt"
    check "a different line ending ($ending) is refused" 1 "SHA256SUMS.txt doesn't list exactly"
done

draft
echo "another installer" >"$work/draft/$setup"
check "another installer is refused" 1 "$setup differs from the CI download"

(cd "$work/draft" && sha256sum -- "$setup" >SHA256SUMS.txt)
check "another installer with its own list is refused" 1 "SHA256SUMS.txt doesn't list exactly"

draft
echo "something else" >"$work/draft/facet-setup-$version-portable.exe"
check "one file more is refused" 1 "facet-setup-$version-portable.exe doesn't belong"

draft
echo "something else" >"$work/draft/.unexpected"
check "a hidden extra file is refused" 1 ".unexpected doesn't belong"

draft
rm "$work/draft/$setup"
echo x >"$work/draft/notes.txt"
check "a missing installer is refused" 1 "$setup is missing"

exit $failed
