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
export STUB=$work PATH="$work/bin:$PATH" CARGO_TARGET_DIR=$work
# A stale download in the old override must never be treated as proof.
export FACET_BUILT=$work/built
export EXPECTED_SHA
EXPECTED_SHA=$(git -C "$here" rev-parse --verify HEAD)
unset FACET_REPO FACET_SIGN_KEY FACET_RELEASE_KEYS WHEN CHANGE DRAFT TAG_SHA ATTESTED_SHA

cat >"$work/bin/mutate" <<'MUTATE'
#!/usr/bin/env bash
set -eu
case "$1" in
    installer) echo replacement >"$STUB/draft/facet-setup-9.9.9.exe" ;;
    sums) echo replacement >"$STUB/draft/SHA256SUMS.txt" ;;
    signature) echo replacement >"$STUB/draft/SHA256SUMS.txt.minisig" ;;
    extra) echo unexpected >"$STUB/draft/extra" ;;
    *) touch "$STUB/$1" ;;
esac
MUTATE

cat >"$work/bin/gh" <<'GH'
#!/usr/bin/env bash
set -euo pipefail
repo=candygoogy/facet
export LC_ALL=C
case "$1 $2" in
"run list")
    [[ $* == "run list --repo $repo --workflow ci.yml --branch main --commit $EXPECTED_SHA --status success --json databaseId,attempt,event --jq "* ]] || exit 9
    if [ -e "$STUB/no-run" ] || [ -e "$STUB/in-progress" ]; then exit 0; fi
    printf '%s\t1\r\n' "${LATEST_RUN:-12345}"
    ;;
"api repos/$repo/actions/runs/12345")
    [[ $3 == --jq ]] || exit 9
    branch=main
    if [ -e "$STUB/wrong-branch" ]; then branch=other; fi
    printf '.github/workflows/ci.yml\t%s\t%s\t' "$branch" "$EXPECTED_SHA"
    if [ -e "$STUB/in-progress" ]; then printf '2\tin_progress\t\n'
    elif [ -e "$STUB/failed" ]; then printf '1\tcompleted\tfailure\n'
    elif [ -e "$STUB/new-attempt" ]; then printf '2\tcompleted\tsuccess\n'
    else printf '1\tcompleted\tsuccess\n'; fi
    ;;
"run download")
    [[ $* == "run download 12345 --repo $repo --name facet-setup --dir $9" ]] || exit 9
    [ ! -e "$9/facet-setup-9.9.9.exe" ] || exit 9
    cp -r "$STUB/artifact/." "$9/"
    if [ "${WHEN:-}" = download ]; then mutate "$CHANGE"; fi
    ;;
"api repos/$repo/commits/tags/v9.9."[89])
    [ "$3 $4" = "--jq .sha" ] || exit 9
    if [ -e "$STUB/moved" ]; then echo moved; exit 0; fi
    echo "${TAG_SHA:-$EXPECTED_SHA}"
    ;;
"attestation verify")
    file=$3
    shift 3
    [ "$*" = "--repo $repo --signer-workflow $repo/.github/workflows/ci.yml --source-ref refs/heads/main --source-digest ${ATTESTED_SHA:-$EXPECTED_SHA} --deny-self-hosted-runners" ] ||
        { echo "wrong provenance" >&2; exit 1; }
    [ -f "$STUB/attested" ] || { echo "no attestation" >&2; exit 1; }
    cmp -s -- "$file" "$STUB/attested" || { echo "changed bytes" >&2; exit 1; }
    if [ "${WHEN:-}" = verify ]; then mutate "$CHANGE"; fi
    ;;
"release view")
    [[ $* == "release view $3 --repo $repo --json databaseId,tagName,isDraft,assets --jq "* ]] || exit 9
    id=42
    if [ -e "$STUB/recreated" ]; then id=43; fi
    if [ -e "$STUB/published" ]; then DRAFT=false; fi
    printf '%s\t%s\t%s' "$id" "$3" "${DRAFT:-true}"
    cd "$STUB/draft"
    shopt -s dotglob nullglob
    for file in *; do
        hash=$(sha256sum -- "$file")
        digest=sha256:${hash%% *}
        if [ -e "$STUB/no-digest" ]; then digest=; fi
        printf '\t%s\tuploaded\t%s' "$file" "$digest"
    done
    printf '\r\n'
    ;;
"release download")
    while [ $# -gt 0 ]; do
        [ "$1" != --dir ] || cp -r "$STUB/draft/." "$2/"
        shift
    done
    ;;
"api https://uploads.github.com/repos/$repo/releases/42/assets?name="*)
    file=${2##*=}
    [[ $* == *"--method POST --header Content-Type: application/octet-stream --input $file --silent" && ! -e "$STUB/draft/$file" ]] || exit 9
    echo "$file" >>"$STUB/uploads"
    cp "$file" "$STUB/draft/"
    if [ "${WHEN:-}" = first-upload ]; then mutate "$CHANGE"; fi
    ;;
"api repos/$repo/releases/42")
    [[ $* == *"--method PATCH"* && $* == *"--field draft=false"* ]] || exit 9
    touch "$STUB/publish-request"
    ;;
*) exit 9 ;;
esac
GH
cat >"$work/bin/test-minisign" <<'MINISIGN'
#!/usr/bin/env bash
if [ "$1" = -S ]; then
    touch "$STUB/signed"
    if [ "${WHEN:-}" = password ]; then mutate "$CHANGE"; fi
fi
exec "$REAL_MINISIGN" "$@"
MINISIGN
chmod +x "$work/bin/gh" "$work/bin/test-minisign" "$work/bin/mutate"
export REAL_MINISIGN=$minisign MINISIGN=$work/bin/test-minisign
printf 'tested\0installer\r\n' >"$work/artifact/$setup"
failed=0

# Failed downloads must never leave a file at the path given to gh release create.
download() {
    local out code=0
    out=$("$here/sign-release.sh" --download "$version" "$work/built" 2>&1 </dev/null) || code=$?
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
    local args=("${TEST_VERSION:-$version}" "$work/out")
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
    rm -f "$work"/{recreated,moved,published,no-digest,in-progress,new-attempt,no-run,wrong-branch,failed}
    mkdir "$work/draft"
    cp "$work/built/$setup" "$work/draft/"
}

draft
touch "$work/no-run"
check "prefilled folder without green CI" 1 "no successful main CI run"
draft
touch "$work/in-progress"
check "only green run restarted after download" 1 "no successful main CI run"
draft
cp "$work/built/$setup" "$work/built/facet-setup-9.9.8.exe"
mv "$work/draft/$setup" "$work/draft/facet-setup-9.9.8.exe"
TEST_VERSION=9.9.8 check "renamed installer for a different version" 1 "missing or invalid"
for change in in-progress new-attempt failed wrong-branch; do
    draft
    WHEN=download CHANGE=$change check "CI changed during download ($change)" 1 "run 12345 changed"
done
for change in installer moved published recreated extra no-digest; do
    draft
    WHEN=verify CHANGE=$change check "draft changed during verification ($change)" 1 "sign-release:"
done
for change in installer moved published recreated no-digest; do
    draft
    rm -f "$work/uploads" "$work/signed"
    rm -rf "$work/out"
    if WHEN=password CHANGE=$change "$here/sign-release.sh" "$version" "$work/out" </dev/null >"$work/log" 2>&1 ||
        [ ! -f "$work/signed" ] || [ -e "$work/uploads" ]; then
        echo "FAILED: draft changed at password ($change)"
        failed=1
    else
        echo "ok: draft changed at password ($change)"
    fi
done

draft
if WHEN=first-upload CHANGE=installer "$here/sign-release.sh" "$version" "$work/out2" </dev/null >"$work/log" 2>&1 ||
    [[ $(<"$work/uploads") != SHA256SUMS.txt || -e "$work/draft/SHA256SUMS.txt.minisig" ]]; then
    echo "FAILED: installer changed just before signature upload"
    failed=1
else
    echo "ok: installer changed just before signature upload"
fi

draft
TAG_SHA=$other check "remote tag points to another commit" 1 "v$version points to $other"
DRAFT=false check "already published" 1 "published already"
ATTESTED_SHA=$other check "wrong commit in the attestation" 1 "wrong provenance"
rm "$work/attested"
check "missing attestation when signing" 1 "no attestation"
check "missing attestation in a dry run" 1 "no attestation" --dry-run
cp "$work/artifact/$setup" "$work/attested"

# Even if the artifact, old download and draft all agree, the attestation must match.
for offset in 0 6 17; do
    cp "$work/attested" "$work/built/$setup"
    printf '!' | dd of="$work/built/$setup" bs=1 seek="$offset" conv=notrunc status=none
    cp "$work/built/$setup" "$work/artifact/$setup"
    draft
    check "both copies changed at byte $offset" 1 "changed bytes"
done
cp "$work/attested" "$work/built/$setup"
cp "$work/attested" "$work/artifact/$setup"
draft
check "the attested CI installer is signed" 0 "$version is signed"
(cd "$work/built" && sha256sum -- "$setup") | cmp -s - "$work/out/SHA256SUMS.txt" ||
    { echo "FAILED: the signed list differs from the CI installer's" && failed=1; }

cp -r "$work/draft" "$work/original"
publish() {
    FACET_SIGN_KEY='' "$here/sign-release.sh" --publish "$version" "$work/out" </dev/null
}
rm -f "$work/signed" "$work/uploads"
for change in installer moved published recreated no-digest sums signature extra new-attempt in-progress failed wrong-branch; do
    draft
    cp -r "$work/original/." "$work/draft/"
    mutate "$change"
    rm -f "$work/publish-request"
    if publish >"$work/log" 2>&1 || [ -e "$work/publish-request" ] || ! grep -q '^sign-release:' "$work/log"; then
        echo "FAILED: publication after $change"
        failed=1
    else
        echo "ok: publication blocked after $change"
    fi
done
draft
cp -r "$work/original/." "$work/draft/"
mutate signature
cp "$work/draft/SHA256SUMS.txt.minisig" "$work/out/"
if publish >"$work/log" 2>&1 || [ -e "$work/publish-request" ] || ! grep -q "doesn't verify" "$work/log"; then
    echo "FAILED: identical invalid signature on draft and disk"
    failed=1
else
    echo "ok: identical invalid signature on draft and disk"
fi
cp "$work/original/SHA256SUMS.txt.minisig" "$work/out/"
cp "$work/original/SHA256SUMS.txt.minisig" "$work/draft/"
if ! LATEST_RUN=99999 publish || [ ! -e "$work/publish-request" ] || [ -e "$work/signed" ] || [ -e "$work/uploads" ]; then
    echo "FAILED: publish the same verified release by ID without the signing key"
    failed=1
else
    echo "ok: publish the same verified release by ID without the signing key"
fi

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
