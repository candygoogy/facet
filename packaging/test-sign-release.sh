#!/usr/bin/env bash
# Tests packaging/sign-release.sh: a draft that holds the installer built here is signed; one
# that differs from it in any file is refused, by name, and nothing is uploaded. A stand-in
# for gh serves the draft from a folder, and the key is made for the test, so this touches
# neither GitHub nor the release key.
#
# Usage: packaging/test-sign-release.sh   (MINISIGN: the minisign exe, 0.12 or later)
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
minisign=${MINISIGN:-minisign}
[ -x "$minisign" ] || command -v "$minisign" >/dev/null || {
    echo "test-sign-release: no minisign at $minisign" >&2
    exit 2
}
mkdir -p "$here/../target"
work=$(mktemp -d "$here/../target/sign-test.XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir "$work/bin" "$work/built"

cat >"$work/bin/gh" <<'GH'
#!/usr/bin/env bash
case "$1 $2" in
"release view") echo true ;;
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
chmod +x "$work/bin/gh"
# -W: a key without a password, for this test only.
"$minisign" -G -W -p "$work/test.pub" -s "$work/test.key" >/dev/null

version=9.9.9
setup=facet-setup-$version.exe
echo "the installer built here" >"$work/built/$setup"
failed=0

# check <name> <exit code> <text its output must hold>: signs $work/draft.
check() {
    local out code=0
    rm -rf "$work/out" "$work/uploads"
    out=$(STUB=$work PATH="$work/bin:$PATH" MINISIGN=$minisign FACET_BUILT=$work/built \
        FACET_SIGN_KEY=$work/test.key FACET_RELEASE_KEYS=$work/test.pub \
        "$here/sign-release.sh" $version "$work/out" 2>&1 </dev/null) || code=$?
    if [ "$code" != "$2" ] || [[ $out != *"$3"* ]] ||
        { [ "$2" != 0 ] && { [ -e "$work/uploads" ] || [ -e "$work/out/SHA256SUMS.txt.minisig" ]; }; }; then
        echo "FAILED: $1 (exit code $code)"
        printf '%s\n' "$out" | sed 's/^/    /'
        failed=1
    elif [ "$code" = 0 ] && ! cmp -s "$work/draft/SHA256SUMS.txt" "$work/out/SHA256SUMS.txt"; then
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
check "the installer built here is signed" 0 "$version is signed"
(cd "$work/built" && sha256sum -- "$setup") | cmp -s - "$work/out/SHA256SUMS.txt" ||
    { echo "FAILED: the signed list is not the built installer's" && failed=1; }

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
check "another installer is refused" 1 "$setup is not the installer built here"

(cd "$work/draft" && sha256sum -- "$setup" >SHA256SUMS.txt)
check "another installer with its own list is refused" 1 "SHA256SUMS.txt doesn't list exactly"

draft
echo "something else" >"$work/draft/facet-setup-$version-portable.exe"
check "one file more is refused" 1 "facet-setup-$version-portable.exe was not built here"

draft
rm "$work/draft/$setup"
echo x >"$work/draft/notes.txt"
check "a missing installer is refused" 1 "$setup is missing"

exit $failed
