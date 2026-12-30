<#
.SYNOPSIS
    Builds Facet's installer: target\installer\facet-setup-<version>.exe.

.DESCRIPTION
    Runs `cargo xtask check`, builds Facet's four programs in release
    mode with the C runtime linked in, writes THIRD-PARTY.txt (the list of `cargo tree` and
    the licence texts from the crates' downloaded sources), and compiles installer\snip.iss with Inno Setup 6.

    Uses CARGO_TARGET_DIR or the repository's target folder: the release build in
    target\crt-static, the installer's files in target\installer\files, the setup program in
    target\installer. The version is snip-core's, from Cargo.toml.

    Heavy cargo commands can go through a machine-wide build lock (a bash script that takes
    cargo's arguments, run by Git for Windows' bash) when one is given; otherwise cargo runs
    directly.

    Runs in Windows PowerShell 5.1 and PowerShell 7.

.PARAMETER Iscc
    Inno Setup's command-line compiler. Defaults to $env:SNIP_ISCC when it is set, otherwise
    to Inno Setup 6's usual place under Program Files (x86).

.PARAMETER SkipCheck
    Leaves out `cargo xtask check`, for a build whose checks already ran (CI runs them as
    jobs of their own).
.PARAMETER CiStage
    Core, VideoUpdate, CoreVideo and UI stage one group each. Notices writes THIRD-PARTY.txt,
    version.txt, root.txt and xtask.exe into target\ci-installer\notices. Package checks and
    packages all downloads from this CI run into target\ci-installer. Omit for local builds.
.PARAMETER CargoLock
    The build-lock script. Defaults to $env:SNIP_CARGO_LOCK. Skipped when it is empty, the
    file is missing or Git for Windows' bash is missing.

.EXAMPLE
    PS> .\installer\build.ps1
#>
[CmdletBinding()]
param(
    [ValidateNotNullOrEmpty()]
    [string]$Iscc = $(if ($env:SNIP_ISCC) { $env:SNIP_ISCC }
        else { Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe' }),

    [string]$CargoLock = $env:SNIP_CARGO_LOCK,
    [switch]$SkipCheck,
    [ValidateSet('Core', 'VideoUpdate', 'CoreVideo', 'UI', 'Notices', 'Package')]
    [string]$CiStage
)

Set-StrictMode -Version 2.0
$ErrorActionPreference = 'Stop'
if ($CiStage -and -not $SkipCheck) {
    throw 'CI stages require -SkipCheck and separate workspace checks.'
}
$compileOnly = $CiStage -in @('Core', 'VideoUpdate', 'CoreVideo', 'UI')
$skipIscc = $compileOnly -or ($CiStage -eq 'Notices')

$root = Split-Path -Parent $PSScriptRoot
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME }
    else { Join-Path $env:USERPROFILE '.cargo' }
# Use the same path spelling as xtask's Windows remap, including in Git Bash.
$cargoHome = $cargoHome.Replace('/', '\')
$target = if ($env:CARGO_TARGET_DIR) { [IO.Path]::GetFullPath($env:CARGO_TARGET_DIR) }
    else { Join-Path $root 'target' }
$releaseDir = Join-Path $target 'crt-static'
$exeDir = Join-Path $releaseDir 'release'
$outDir = if ($CiStage) { Join-Path $target 'ci-installer' }
    else { Join-Path $target 'installer' }
$filesDir = Join-Path $outDir 'files'
$script = Join-Path $PSScriptRoot 'snip.iss'
$modelDir = Join-Path $root 'crates\snip-ocr\models'

# Git for Windows' bash, beside its git.exe (...\Git\cmd\git.exe -> ...\Git\bin\bash.exe).
# Never the `bash` on PATH, which may be WSL's.
function Find-GitBash {
    $git = Get-Command git.exe -CommandType Application -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if (-not $git) { return $null }
    $dir = Split-Path -Parent $git.Source
    foreach ($up in @($dir, (Split-Path -Parent $dir), (Split-Path -Parent (Split-Path -Parent $dir)))) {
        $candidate = Join-Path $up 'bin\bash.exe'
        if (Test-Path -LiteralPath $candidate -PathType Leaf) { return $candidate }
    }
    return $null
}

$bash = $null
if ($CargoLock -and (Test-Path -LiteralPath $CargoLock -PathType Leaf)) {
    $bash = Find-GitBash
    if (-not $bash) {
        Write-Warning "Git for Windows' bash not found: cargo runs without the build lock."
    }
}

# Runs cargo with $Arguments in the repository; heavy commands wait for the build lock.
# Throws when cargo fails.
function Invoke-Cargo {
    param(
        [Parameter(Mandatory = $true)][string[]]$Arguments,
        [switch]$Heavy
    )
    if ($Heavy -and $bash) {
        & $bash ($CargoLock -replace '\\', '/') @Arguments
    }
    else {
        & cargo @Arguments
    }
    if ($LASTEXITCODE -ne 0) {
        throw "cargo $($Arguments -join ' ') failed (exit code $LASTEXITCODE)"
    }
}

# All installed programs, including the optional online helper.
$programs = @(
    @{ Crate = 'snip-core'; Exe = 'facet.exe' },
    @{ Crate = 'snip-ui'; Exe = 'facet-ui.exe' },
    @{ Crate = 'snip-video'; Exe = 'facet-video.exe' },
    @{ Crate = 'snip-update'; Exe = 'facet-update.exe' }
)
# How they are built: GPUI's windows helper on its own (see the release build below).
$invocations = @(@('snip-core', 'snip-video'), @('snip-ui'), @('snip-update'))

function Build-Programs {
    Write-Host '== release build (C runtime linked in, reproducible, split PDBs)'
    # Remap local source and crate-cache paths, enable deterministic PE timestamps (/Brepro)
    # and strip the absolute PDB path from the RSDS record (/PDBALTPATH:%_PDB%). Line-table
    # debuginfo with strip=none keeps crash-symbol .pdb files beside the release .exe files in
    # target\crt-static\release\ at zero byte cost to the shipped .exe files (filesDir never
    # copies .pdb files into the installer).
    $rustFlags = @(
        '-C', 'target-feature=+crt-static',
        "--remap-path-prefix=$root=/facet",
        "--remap-path-prefix=$cargoHome=/cargo",
        '-C', 'debuginfo=line-tables-only',
        '-C', 'strip=none',
        '-C', 'link-arg=/Brepro',
        '-C', 'link-arg=/PDBALTPATH:%_PDB%'
    )
    # The standard library's sources, when the toolchain has them: rustc names them by their
    # place on this PC wherever library code is compiled into a program.
    $sysroot = (& rustc --print sysroot) -join ''
    if ($LASTEXITCODE -ne 0 -or -not $sysroot) { throw 'rustc --print sysroot failed' }
    $librarySource = $sysroot.Trim().Replace('/', '\') + '\lib\rustlib\src\rust'
    $rustFlags += "--remap-path-prefix=$librarySource=/rustc/src"
    if ($rustFlags | Where-Object { $_ -match '\s' }) {
        $env:RUSTFLAGS = $null
        $env:CARGO_ENCODED_RUSTFLAGS = $rustFlags -join [char]0x1f
    }
    else {
        $env:CARGO_ENCODED_RUSTFLAGS = $null
        $env:RUSTFLAGS = $rustFlags -join ' '
    }
    # Separate invocations sharing the target folder: cargo unifies features across the packages
    # of one invocation, so building facet-ui.exe with the others would compile GPUI's
    # features of shared crates (serde_json's preserve_order, ...) into facet.exe and
    # facet-video.exe. Likewise keep WinHTTP exclusive to the updater.
    foreach ($group in $invocations) {
        $build = @('build', '--release', '--locked', '--target-dir', $releaseDir)
        foreach ($crate in $group) { $build += @('-p', $crate) }
        Invoke-Cargo -Heavy -Arguments $build
    }
    $env:RUSTFLAGS = $oldRustFlags
    $env:CARGO_ENCODED_RUSTFLAGS = $oldEncodedRustFlags
}

# The licence files of a crate's or the toolchain's own folder: every file at its top whose
# name says so (LICENSE-MIT, license.txt, COPYING, COPYRIGHT, NOTICE, UNLICENSE, ...), and the
# one the crate's manifest names.
function Get-LicenceFile {
    param(
        [Parameter(Mandatory = $true)][string]$Folder,
        [string]$Named
    )
    $files = @(Get-ChildItem -LiteralPath $Folder -File |
        Where-Object { $_.Name -match '^(licen[cs]e|copying|copyright|notice|unlicense|patents|third[-_ ]?party)' } |
        ForEach-Object { $_.FullName })
    if ($Named) {
        $path = [System.IO.Path]::GetFullPath((Join-Path $Folder $Named))
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
            throw "the licence file $Named is missing in $Folder"
        }
        $files += $path
    }
    return @($files | Sort-Object -Unique)
}

# A licence's standard text for a crate that ships none: Apache-2.0's where the crate offers
# it, else MIT's with the crate's authors as the copyright holders. Facet's own two licence
# files hold both texts. Throws for a crate that offers neither.
function Get-StandardText {
    param(
        [Parameter(Mandatory = $true)][string]$Name,
        [Parameter(Mandatory = $true)][string]$Licence,
        [string[]]$Authors
    )
    # Any part of an AND would be needed beside the one given here.
    $ids = @($Licence -split '\s+OR\s+|/' | ForEach-Object { $_.Trim(' ()') })
    if ($Licence -notmatch '\bAND\b') {
        if ($ids -contains 'Apache-2.0') {
            return [System.IO.File]::ReadAllText((Join-Path $root 'LICENSE-APACHE'))
        }
        if ($ids -contains 'MIT') {
            $holders = (@($Authors | ForEach-Object { ($_ -replace '\s*<[^>]*>', '').Trim() } |
                Where-Object { $_ }) -join ', ')
            if (-not $holders) { $holders = "the $Name authors" }
            $text = [System.IO.File]::ReadAllText((Join-Path $root 'LICENSE-MIT'))
            $own = [regex]'(?m)^Copyright \(c\)[^\r\n]*'
            if ($own.Matches($text).Count -ne 1) { throw 'LICENSE-MIT has no single copyright line' }
            return $own.Replace($text, ('Copyright (c) ' + $holders.Replace('$', '$$')))
        }
    }
    throw "$Name ($Licence) ships no licence file and has no standard text here: add one"
}

# What THIRD-PARTY.txt holds for $Crates ("name vX.Y.Z | licence", from cargo tree) and the
# standard library: Components (the list), Texts (each licence text once, under the names it
# belongs to), Count (of texts) and Without (the components that ship no licence file). The
# texts are read from the sources cargo downloaded, and equal ones are told by their words,
# not their line breaks.
function Get-LicenceText {
    param([Parameter(Mandatory = $true)][string[]]$Crates)
    $json = (& cargo metadata --format-version 1 --locked --filter-platform x86_64-pc-windows-msvc) -join "`n"
    if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed' }
    # ConvertFrom-Json of Windows PowerShell 5.1 stops at 2 MB; its serializer needs no limit.
    if ($PSVersionTable.PSVersion.Major -ge 6) {
        $packages = @((ConvertFrom-Json $json).packages)
    }
    else {
        Add-Type -AssemblyName System.Web.Extensions
        $reader = New-Object System.Web.Script.Serialization.JavaScriptSerializer
        $reader.MaxJsonLength = [int]::MaxValue
        $packages = @($reader.DeserializeObject($json)['packages'] |
            ForEach-Object { New-Object PSObject -Property $_ })
    }
    $byName = @{}
    foreach ($p in $packages) { $byName["$($p.name) v$($p.version)"] = $p }

    $parts = New-Object System.Collections.ArrayList
    $rustc = ((& rustc --version) -split ' ')[1]
    $sysroot = (& rustc --print sysroot) -join ''
    if ($LASTEXITCODE -ne 0) { throw 'rustc --print sysroot failed' }
    # The licences its notice (COPYRIGHT-library.html there) names for what reaches a Windows
    # program; the MIT text comes with its holder's place left open.
    $rustDocs = Join-Path $sysroot.Trim() 'share\doc\rust'
    [void]$parts.Add(@{
            Name = "Rust standard library v$rustc"
            Licence = 'MIT OR Apache-2.0'
            Files = @('MIT.txt', 'Apache-2.0.txt', 'LLVM-exception.txt', 'NCSA.txt', 'Unicode-3.0.txt' |
                    ForEach-Object { Join-Path $rustDocs "licenses\$_" })
            Holder = 'The Rust Project Developers (see https://thanks.rust-lang.org)'
            Authors = @()
        })
    # Apache-2.0 asks for the licence and a notice of what was changed: SOURCE.md.
    [void]$parts.Add(@{
            Name = 'PP-OCRv6 text recognition models by PaddlePaddle, modified'
            Licence = 'Apache-2.0'
            Files = @('LICENSE-APACHE', 'SOURCE.md' | ForEach-Object { Join-Path $modelDir $_ })
            Holder = ''
            Authors = @()
        })
    foreach ($line in $Crates) {
        $id, $licence = $line -split ' \| ', 2
        # A proc-macro crate reads "name vX.Y.Z (proc-macro)".
        $key = ($id -split ' ')[0..1] -join ' '
        $p = $byName[$key]
        if (-not $p) { throw "cargo metadata does not know $key" }
        [void]$parts.Add(@{
                Name = $key
                Licence = $licence
                Files = @(Get-LicenceFile -Folder (Split-Path -Parent $p.manifest_path) -Named $p.license_file)
                Holder = ''
                Authors = @($p.authors)
            })
    }

    $order = New-Object System.Collections.ArrayList
    $texts = @{}
    $without = New-Object System.Collections.ArrayList
    foreach ($part in $parts) {
        $own = @($part.Files | ForEach-Object { [System.IO.File]::ReadAllText($_) } |
            Where-Object { $_.Trim() })
        if ($part.Holder) {
            $own = @($own | ForEach-Object { $_.Replace('<year> <copyright holders>', $part.Holder) })
            if (-not ($own -match [regex]::Escape($part.Holder))) {
                throw "$($part.Name): its MIT text has no place for the copyright holder"
            }
        }
        if ($own.Count -eq 0) {
            [void]$without.Add($part.Name)
            $own = @(Get-StandardText -Name $part.Name -Licence $part.Licence -Authors $part.Authors)
        }
        foreach ($text in $own) {
            $words = ($text -replace '\s+', ' ').Trim()
            if (-not $texts.ContainsKey($words)) {
                $texts[$words] = @{ Text = $text; Names = New-Object System.Collections.ArrayList }
                [void]$order.Add($words)
            }
            if ($texts[$words].Names -notcontains $part.Name) {
                [void]$texts[$words].Names.Add($part.Name)
            }
        }
    }
    $out = foreach ($words in $order) {
        '=' * 80
        $texts[$words].Names -join ', '
        '-' * 80
        ($texts[$words].Text.Trim() -split '\r\n|\n|\r') | ForEach-Object { $_.TrimEnd() }
        ''
    }
    return @{
        Components = @($parts | ForEach-Object { "$($_.Name) | $($_.Licence)" })
        Texts = @($out)
        Count = $order.Count
        Without = @($without)
    }
}

# Reads [workspace.package].version from root Cargo.toml without invoking cargo.
function Get-WorkspaceVersion {
    $inSection = $false
    foreach ($line in [System.IO.File]::ReadAllLines((Join-Path $root 'Cargo.toml'))) {
        $trimmed = $line.Trim()
        if ($trimmed -match '^\[(.+)\]$') {
            $inSection = ($Matches[1] -eq 'workspace.package')
            continue
        }
        if ($inSection -and $trimmed -match '^version\s*=\s*"(\d+\.\d+\.\d+)"\s*(?:#.*)?$') {
            return $Matches[1]
        }
    }
    throw 'Cannot read [workspace.package] version from Cargo.toml'
}

# Verifies THIRD-PARTY.txt is non-empty and lists the shipped executables, the Rust
# standard library, the recognition models and the rten runtime crates.
function Assert-ThirdPartyNotices {
    param([Parameter(Mandatory = $true)][string]$Path)
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "THIRD-PARTY.txt is missing at $Path"
    }
    $text = [System.IO.File]::ReadAllText($Path)
    foreach ($required in @('facet.exe', 'facet-ui.exe', 'facet-video.exe', 'facet-update.exe',
            'Rust standard library', 'PP-OCRv6', 'rten v')) {
        if ($text.IndexOf($required, [System.StringComparison]::Ordinal) -lt 0) {
            throw "THIRD-PARTY.txt is missing required notice entry: $required"
        }
    }
}

# Generates THIRD-PARTY.txt from cargo tree and the downloaded crate licence files.
function Write-ThirdPartyNotices {
    param([Parameter(Mandatory = $true)][string]$Destination)
    # The licences the About page opens: every crate compiled into the programs, as
    # "name vX.Y.Z | licence", once each; the workspace's own crates (path in brackets) left out.
    # Per invocation, as they are built (see above), then merged.
    $crates = foreach ($group in $invocations) {
        $tree = @('tree', '--locked', '-e', 'normal', '--prefix', 'none', '--format', '{p} | {l}')
        foreach ($crate in $group) { $tree += @('-p', $crate) }
        & cargo @tree
        if ($LASTEXITCODE -ne 0) { throw 'cargo tree failed' }
    }
    $crates = @($crates |
        ForEach-Object { ($_ -replace '\s*\(\*\)\s*$', '').Trim() } |
        Where-Object { $_ -and $_ -notmatch '\([A-Za-z]:\\' } |
        Sort-Object -Unique)
    $names = ($programs | ForEach-Object { $_.Exe }) -join ', '
    $notices = Get-LicenceText -Crates $crates
    $lines = @(
        "Third-party components in Facet ($names): the Rust standard library, the text recognition models and Rust crates,",
        'with name, version and licence, then each licence text with the components it came with.',
        'Each passes the licence check of Facet''s build (cargo xtask check).',
        ''
    ) + $notices.Components + @('') + $notices.Texts
    $utf8 = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllLines($Destination, [string[]]$lines, $utf8)
    Assert-ThirdPartyNotices -Path $Destination
    Write-Host "THIRD-PARTY.txt: $($notices.Components.Count) components, $($notices.Count) texts"
    Write-Host "Without a licence file of their own, given the standard text: $($notices.Without.Count)"
    foreach ($name in $notices.Without) { Write-Host "  $name" }
}

Push-Location -LiteralPath $root
$oldRustFlags = $env:RUSTFLAGS
$oldEncodedRustFlags = $env:CARGO_ENCODED_RUSTFLAGS
try {
    if (-not $skipIscc -and -not (Test-Path -LiteralPath $Iscc -PathType Leaf)) {
        throw "Inno Setup's compiler is not at $Iscc"
    }

    $noticesDir = $null
    $xtaskExe = $null
    if ($CiStage -eq 'Package') {
        if (-not $env:RUNNER_TEMP) { throw 'RUNNER_TEMP must be set for -CiStage Package' }
        $noticesDir = Join-Path $env:RUNNER_TEMP 'programs\Notices'
        $versionFile = Join-Path $noticesDir 'version.txt'
        $rootFile = Join-Path $noticesDir 'root.txt'
        $xtaskExe = Join-Path $noticesDir 'xtask.exe'
        foreach ($requiredPath in @($versionFile, $rootFile, $xtaskExe, (Join-Path $noticesDir 'THIRD-PARTY.txt'))) {
            if (-not (Test-Path -LiteralPath $requiredPath -PathType Leaf)) {
                throw "Packaging notice artifact missing: $requiredPath"
            }
        }
        $version = Get-WorkspaceVersion
        $noticesVersion = ([System.IO.File]::ReadAllText($versionFile)).Trim()
        if ($noticesVersion -ne $version) {
            throw "Notices version '$noticesVersion' does not match Cargo.toml version '$version'"
        }
        $noticesRoot = ([System.IO.File]::ReadAllText($rootFile)).Trim()
        $currentRoot = [System.IO.Path]::GetFullPath($root)
        if (-not [System.String]::Equals($noticesRoot, $currentRoot, [System.StringComparison]::OrdinalIgnoreCase)) {
            throw "Notices xtask root '$noticesRoot' does not match workspace root '$currentRoot'"
        }
    }
    else {
        $metadata = (& cargo metadata --no-deps --format-version 1 --locked) -join "`n"
        if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed' }
        $version = (ConvertFrom-Json $metadata).packages |
            Where-Object { $_.name -eq 'snip-core' } |
            Select-Object -First 1 -ExpandProperty version
    }
    # The installer's version info takes numbers only.
    if ($version -notmatch '^\d+\.\d+\.\d+$') {
        throw "snip-core's version '$version' is not x.y.z"
    }
    Write-Host "Facet $version"

    if ($SkipCheck) {
        Write-Host '== cargo xtask check: skipped (-SkipCheck)'
    }
    else {
        Write-Host '== cargo xtask check'
        Invoke-Cargo -Heavy -Arguments @('xtask', 'check')
    }

    if ($CiStage -eq 'Notices') {
        Write-Host '== packaging notices and xtask'
        Invoke-Cargo -Heavy -Arguments @('build', '--locked', '-p', 'xtask')
        $builtXtask = Join-Path $target 'debug\xtask.exe'
        if (-not (Test-Path -LiteralPath $builtXtask -PathType Leaf)) {
            throw "xtask executable missing at $builtXtask"
        }
        $noticesOut = Join-Path $outDir 'notices'
        if (Test-Path -LiteralPath $noticesOut) {
            Remove-Item -LiteralPath $noticesOut -Recurse -Force
        }
        New-Item -ItemType Directory -Path $noticesOut -Force | Out-Null
        Write-ThirdPartyNotices -Destination (Join-Path $noticesOut 'THIRD-PARTY.txt')
        $utf8 = New-Object System.Text.UTF8Encoding($false)
        [System.IO.File]::WriteAllText((Join-Path $noticesOut 'version.txt'), $version, $utf8)
        [System.IO.File]::WriteAllText((Join-Path $noticesOut 'root.txt'), [System.IO.Path]::GetFullPath($root), $utf8)
        Copy-Item -LiteralPath $builtXtask -Destination (Join-Path $noticesOut 'xtask.exe')
        return
    }

    if ($compileOnly) {
        if ($CiStage -eq 'Core') {
            $invocations = ,@('snip-core')
            $programs = @($programs | Where-Object { $_.Crate -eq 'snip-core' })
        }
        elseif ($CiStage -eq 'VideoUpdate') {
            $invocations = @(@('snip-video'), @('snip-update'))
            $programs = @($programs | Where-Object { $_.Crate -in @('snip-video', 'snip-update') })
        }
        elseif ($CiStage -eq 'CoreVideo') {
            $invocations = $invocations[0,2]
            $programs = @($programs | Where-Object { $_.Crate -ne 'snip-ui' })
        }
        else {
            $invocations = ,$invocations[1]
            $programs = @($programs | Where-Object { $_.Crate -eq 'snip-ui' })
        }
    }

    if ($CiStage -ne 'Package') {
        Build-Programs
    }

    Write-Host '== files'
    if (Test-Path -LiteralPath $filesDir) {
        Remove-Item -LiteralPath $filesDir -Recurse -Force
    }
    New-Item -ItemType Directory -Path $filesDir -Force | Out-Null
    foreach ($p in $programs) {
        $source = $exeDir
        if ($CiStage -eq 'Package') {
            $groupName = if ($p.Crate -eq 'snip-ui') { 'UI' }
                elseif ($p.Crate -eq 'snip-core') {
                    if (Test-Path -LiteralPath (Join-Path $env:RUNNER_TEMP 'programs\Core') -PathType Container) { 'Core' }
                    else { 'CoreVideo' }
                }
                else {
                    if (Test-Path -LiteralPath (Join-Path $env:RUNNER_TEMP 'programs\VideoUpdate') -PathType Container) { 'VideoUpdate' }
                    else { 'CoreVideo' }
                }
            $source = Join-Path $env:RUNNER_TEMP "programs\$groupName"
        }
        Copy-Item -LiteralPath (Join-Path $source $p.Exe) -Destination $filesDir
    }
    if ($compileOnly) { return }
    foreach ($model in 'text-find.onnx', 'text-read.onnx') {
        Copy-Item -LiteralPath (Join-Path $modelDir $model) -Destination $filesDir
    }
    # Scan the exact files ISCC will read: no test hook, no developer variable, no path of
    # the PC they were built on.
    if ($CiStage -eq 'Package') {
        & $xtaskExe 'check-payload' $filesDir
        if ($LASTEXITCODE -ne 0) {
            throw "xtask check-payload failed (exit code $LASTEXITCODE)"
        }
        $noticesPath = Join-Path $filesDir 'THIRD-PARTY.txt'
        Copy-Item -LiteralPath (Join-Path $noticesDir 'THIRD-PARTY.txt') -Destination $noticesPath
        Assert-ThirdPartyNotices -Path $noticesPath
    }
    else {
        Invoke-Cargo -Heavy -Arguments @('xtask', 'check-payload', $filesDir)
        Write-ThirdPartyNotices -Destination (Join-Path $filesDir 'THIRD-PARTY.txt')
    }

    Write-Host '== setup program'
    & $Iscc '/Qp' "/DAppVersion=$version" "/DFilesDir=$filesDir" "/O$outDir" $script
    if ($LASTEXITCODE -ne 0) { throw "ISCC failed (exit code $LASTEXITCODE)" }

    $setup = Join-Path $outDir "facet-setup-$version.exe"
    if (-not (Test-Path -LiteralPath $setup -PathType Leaf)) {
        throw "ISCC did not write $setup"
    }
    # snip.iss asks for the 64-bit loader (UseSetupLdr=x64): the machine field of the PE header.
    $bytes = [System.IO.File]::ReadAllBytes($setup)
    $machine = [BitConverter]::ToUInt16($bytes, [BitConverter]::ToInt32($bytes, 0x3C) + 4)
    if ($machine -ne 0x8664) { throw ('{0} is not a 64-bit program (machine 0x{1:X4})' -f $setup, $machine) }
    Write-Host "Setup: $setup"
}
catch {
    Write-Error "build.ps1: $_" -ErrorAction Continue
    exit 1
}
finally {
    $env:RUSTFLAGS = $oldRustFlags
    $env:CARGO_ENCODED_RUSTFLAGS = $oldEncodedRustFlags
    Pop-Location
}
