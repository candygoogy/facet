# Only opt into offline mode if even unfiltered cargo metadata can run.
# A Windows-only cache is enough to build, but not necessarily for tool metadata.
$ErrorActionPreference = 'Stop'
# A cache action can run metadata and generate an untracked lockfile.
git cat-file -e HEAD:Cargo.lock
if ($LASTEXITCODE -ne 0) { throw 'Cargo.lock is absent from the checked-out commit' }
git diff --exit-code HEAD -- Cargo.lock
if ($LASTEXITCODE -ne 0) { throw 'Cargo.lock changed before the locked build' }

cargo fetch --locked --offline 2>$null
if ($LASTEXITCODE -eq 0) {
    'CARGO_NET_OFFLINE=true' >> $env:GITHUB_ENV
    Write-Host 'Using the complete cached dependency set offline'
}
else {
    # A missing crate is recoverable. A missing or stale lockfile is not.
    cargo fetch --locked --target x86_64-pc-windows-msvc
    if ($LASTEXITCODE -ne 0) { throw 'Locked Windows dependency fetch failed' }
}
