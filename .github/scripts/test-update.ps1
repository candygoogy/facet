#Requires -Version 7.0

<#
.SYNOPSIS
    Tests updating Facet from released 0.7.0, 0.8.0 and 0.9.0 installers to the newly built Setup.

.DESCRIPTION
    Downloads the pinned released installers (verifying SHA-256 against the fixed digests from
    each release's SHA256SUMS.txt), and exercises:
      1. Live update with Facet running from each of 0.7.0, 0.8.0 and 0.9.0 using the exact
         switches from crates/snip-update/src/install.rs (`launch`).
      2. Update with Facet closed.
      3. Interrupted update with facet.exe held open by another process.

    When running under an elevated UAC-off account (such as GitHub Actions' runneradmin),
    spawns Setup, Facet and the uninstaller under a standard-user restricted token
    (CreateRestrictedToken with LUA_TOKEN) so Inno Setup's `not IsAdmin()` and
    `facet-update.exe`'s `unelevated()` check see the same non-admin token a real user has.

    Never run this script with real installers on a developer workstation; use stand-in mock
    executables via -Releases and -SkipTokenDrop for local validation.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [ValidateNotNullOrEmpty()]
    [string]$NewSetup,

    [Parameter(Mandatory = $true)]
    [ValidateNotNullOrEmpty()]
    [string]$ExpectedFilesDir,

    [Parameter(Mandatory = $true)]
    [ValidateNotNullOrEmpty()]
    [string]$Xtask,

    [Parameter(Mandatory = $true)]
    [ValidateNotNullOrEmpty()]
    [string]$WorkDir,

    [string]$AppDir = (Join-Path $env:LOCALAPPDATA 'Programs\Facet'),
    [string]$SettingsPath = (Join-Path $env:APPDATA 'Facet\settings.toml'),
    [string]$DataDir = (Join-Path $env:LOCALAPPDATA 'Facet'),
    [string]$RunKeyPath = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run',
    [string]$UninstallKeyPath = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\{B442F59C-7CA6-4B9E-86FF-1ABAFE01D65C}_is1',
    [string]$ProcessName = 'facet',
    [string]$NewVersion = '',
    [hashtable[]]$Releases = @(
        @{
            Version = '0.7.0'
            Url     = 'https://github.com/candygoogy/facet/releases/download/v0.7.0/facet-setup-0.7.0.exe'
            Sha256  = 'b5240591eb0a02e70cb930b8ad794b5defaddfc6371eaad7d7aead6f724a33ca'
        },
        @{
            Version = '0.8.0'
            Url     = 'https://github.com/candygoogy/facet/releases/download/v0.8.0/facet-setup-0.8.0.exe'
            Sha256  = 'e77767bf186576f0881230164624d4041190089409109fcc021e6268fdf69024'
        },
        @{
            Version = '0.9.0'
            Url     = 'https://github.com/candygoogy/facet/releases/download/v0.9.0/facet-setup-0.9.0.exe'
            Sha256  = 'ca551f549c0cda44f43871104ffe11fa3eec48af50f08c7f1ac06919be777f78'
        }
    ),
    [switch]$SkipTokenDrop
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Reset-UserState removes the entire settings and data folders. Never let a
# workstation invocation reach those defaults, even with -SkipTokenDrop.
$WorkDir = [IO.Path]::GetFullPath($WorkDir)
if ($SkipTokenDrop) {
    $mockRoot = Split-Path -Parent $WorkDir
    foreach ($key in 'AppDir', 'SettingsPath', 'DataDir', 'RunKeyPath', 'UninstallKeyPath') {
        if (!$PSBoundParameters.ContainsKey($key)) { throw "Missing isolated mock path for $key" }
        $relative = [IO.Path]::GetRelativePath($mockRoot, $PSBoundParameters[$key])
        if ([IO.Path]::IsPathRooted($relative) -or $relative -match '^\.\.?([\\/]|$)' -or
            ($key -eq 'SettingsPath' -and !(Split-Path -Parent $relative))) {
            throw "Expected an isolated mock path for $key"
        }
    }
    foreach ($release in $Releases) {
        if (!$release.ContainsKey('LocalPath') -or !$release.LocalPath) {
            throw 'Expected isolated mock installers'
        }
    }
}
elseif ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
    throw 'Update tests require a disposable GitHub-hosted runner'
}

# Exact switches used by crates/snip-update/src/install.rs (`launch`).
$script:UpdaterSetupSwitches = @(
    '/RELAUNCH',
    '/VERYSILENT',
    '/SUPPRESSMSGBOXES',
    '/NORESTART',
    '/NOCLOSEAPPLICATIONS',
    '/SP-'
)
$script:ManualSetupSwitches = @(
    '/VERYSILENT',
    '/SUPPRESSMSGBOXES',
    '/NORESTART',
    '/NOCLOSEAPPLICATIONS',
    '/SP-'
)
$script:FreshInstallSwitches = @(
    '/VERYSILENT',
    '/SUPPRESSMSGBOXES',
    '/NORESTART',
    '/CLOSEAPPLICATIONS'
)
$script:UninstallSwitches = @(
    '/VERYSILENT',
    '/SUPPRESSMSGBOXES',
    '/NORESTART'
)

$script:ExpectedInstalledFiles = @(
    'LICENSE-APACHE',
    'LICENSE-MIT',
    'THIRD-PARTY.txt',
    'facet-ui.exe',
    'facet-update.exe',
    'facet-video.exe',
    'facet.exe',
    'text-find.onnx',
    'text-read.onnx',
    'unins000.dat',
    'unins000.exe'
)

$script:HashedPayloadFiles = @(
    'facet.exe',
    'facet-ui.exe',
    'facet-video.exe',
    'facet-update.exe',
    'text-find.onnx',
    'text-read.onnx',
    'LICENSE-MIT',
    'LICENSE-APACHE',
    'THIRD-PARTY.txt'
)

$script:SettingsContent = @'
# keep my custom update-test comment
[general]
first_run_done = true
tray_icon = true
online = "off"

[shortcuts]
screenshot = "Ctrl+Alt+F9"
extra_screenshot = "Ctrl+Shift+F10"
always_win_shift_s = false

[screenshots]
auto_save = true
sound = true
magnetic_edges = false

[recording]
fps = 30
'@

$script:PreservedSettingsLines = @(
    '# keep my custom update-test comment',
    'first_run_done = true',
    'tray_icon = true',
    'online = "off"',
    'screenshot = "Ctrl+Alt+F9"',
    'extra_screenshot = "Ctrl+Shift+F10"',
    'auto_save = true',
    'sound = true',
    'magnetic_edges = false',
    'fps = 30'
)

if (-not ('FacetUpdateTokenHelper' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;

public static class FacetUpdateTokenHelper
{
    private const uint TOKEN_ASSIGN_PRIMARY = 0x0001;
    private const uint TOKEN_DUPLICATE = 0x0002;
    private const uint TOKEN_QUERY = 0x0008;
    private const uint LUA_TOKEN = 0x0004;
    private const int TokenElevation = 20;
    private const uint WAIT_OBJECT_0 = 0x00000000;
    private const uint WAIT_TIMEOUT = 0x00000102;
    private const uint CREATE_UNICODE_ENVIRONMENT = 0x00000400;

    [StructLayout(LayoutKind.Sequential)]
    private struct TOKEN_ELEVATION
    {
        public uint TokenIsElevated;
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct STARTUPINFO
    {
        public int cb;
        public string lpReserved;
        public string lpDesktop;
        public string lpTitle;
        public int dwX;
        public int dwY;
        public int dwXSize;
        public int dwYSize;
        public int dwXCountChars;
        public int dwYCountChars;
        public int dwFillAttribute;
        public int dwFlags;
        public short wShowWindow;
        public short cbReserved2;
        public IntPtr lpReserved2;
        public IntPtr hStdInput;
        public IntPtr hStdOutput;
        public IntPtr hStdError;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct PROCESS_INFORMATION
    {
        public IntPtr hProcess;
        public IntPtr hThread;
        public int dwProcessId;
        public int dwThreadId;
    }

    [DllImport("kernel32.dll")]
    private static extern IntPtr GetCurrentProcess();

    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool OpenProcessToken(IntPtr ProcessHandle, uint DesiredAccess, out IntPtr TokenHandle);

    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool GetTokenInformation(
        IntPtr TokenHandle,
        int TokenInformationClass,
        out TOKEN_ELEVATION TokenInformation,
        int TokenInformationLength,
        out int ReturnLength);

    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool CreateRestrictedToken(
        IntPtr ExistingTokenHandle,
        uint Flags,
        uint DisableSidCount,
        IntPtr SidsToDisable,
        uint DeletePrivilegeCount,
        IntPtr PrivilegesToDelete,
        uint RestrictedSidCount,
        IntPtr SidsToRestrict,
        out IntPtr NewTokenHandle);

    [DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    private static extern bool CreateProcessAsUserW(
        IntPtr hToken,
        string lpApplicationName,
        StringBuilder lpCommandLine,
        IntPtr lpProcessAttributes,
        IntPtr lpThreadAttributes,
        bool bInheritHandles,
        uint dwCreationFlags,
        IntPtr lpEnvironment,
        string lpCurrentDirectory,
        ref STARTUPINFO lpStartupInfo,
        out PROCESS_INFORMATION lpProcessInformation);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern uint WaitForSingleObject(IntPtr hHandle, uint dwMilliseconds);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool GetExitCodeProcess(IntPtr hProcess, out uint lpExitCode);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool TerminateProcess(IntPtr hProcess, uint uExitCode);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool CloseHandle(IntPtr hObject);

    public static bool IsCurrentProcessElevated()
    {
        IntPtr token;
        if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, out token))
        {
            throw new Win32Exception(Marshal.GetLastWin32Error(), "OpenProcessToken failed");
        }
        try
        {
            TOKEN_ELEVATION elev;
            int returned;
            if (!GetTokenInformation(token, TokenElevation, out elev, Marshal.SizeOf<TOKEN_ELEVATION>(), out returned))
            {
                throw new Win32Exception(Marshal.GetLastWin32Error(), "GetTokenInformation(TokenElevation) failed");
            }
            return elev.TokenIsElevated != 0;
        }
        finally
        {
            CloseHandle(token);
        }
    }

    public sealed class RunResult
    {
        public bool TimedOut;
        public int ExitCode;
    }

    public static RunResult RunLua(string applicationName, string commandLine, string workingDirectory, int timeoutMs)
    {
        IntPtr currentToken;
        if (!OpenProcessToken(GetCurrentProcess(), TOKEN_ASSIGN_PRIMARY | TOKEN_DUPLICATE | TOKEN_QUERY, out currentToken))
        {
            throw new Win32Exception(Marshal.GetLastWin32Error(), "OpenProcessToken failed");
        }
        IntPtr luaToken = IntPtr.Zero;
        PROCESS_INFORMATION pi = new PROCESS_INFORMATION();
        try
        {
            if (!CreateRestrictedToken(currentToken, LUA_TOKEN, 0, IntPtr.Zero, 0, IntPtr.Zero, 0, IntPtr.Zero, out luaToken))
            {
                throw new Win32Exception(Marshal.GetLastWin32Error(), "CreateRestrictedToken(LUA_TOKEN) failed");
            }
            STARTUPINFO si = new STARTUPINFO();
            si.cb = Marshal.SizeOf<STARTUPINFO>();
            StringBuilder cmd = new StringBuilder(commandLine);
            if (!CreateProcessAsUserW(
                luaToken,
                applicationName,
                cmd,
                IntPtr.Zero,
                IntPtr.Zero,
                false,
                CREATE_UNICODE_ENVIRONMENT,
                IntPtr.Zero,
                workingDirectory,
                ref si,
                out pi))
            {
                throw new Win32Exception(Marshal.GetLastWin32Error(), "CreateProcessAsUserW failed for " + applicationName);
            }
            uint wait = WaitForSingleObject(pi.hProcess, (uint)timeoutMs);
            if (wait == WAIT_TIMEOUT)
            {
                TerminateProcess(pi.hProcess, 1460);
                WaitForSingleObject(pi.hProcess, 5000);
                return new RunResult { TimedOut = true, ExitCode = 1460 };
            }
            if (wait != WAIT_OBJECT_0)
            {
                throw new Win32Exception(Marshal.GetLastWin32Error(), "WaitForSingleObject failed");
            }
            uint exitCode;
            if (!GetExitCodeProcess(pi.hProcess, out exitCode))
            {
                throw new Win32Exception(Marshal.GetLastWin32Error(), "GetExitCodeProcess failed");
            }
            return new RunResult { TimedOut = false, ExitCode = unchecked((int)exitCode) };
        }
        finally
        {
            if (pi.hThread != IntPtr.Zero) CloseHandle(pi.hThread);
            if (pi.hProcess != IntPtr.Zero) CloseHandle(pi.hProcess);
            if (luaToken != IntPtr.Zero) CloseHandle(luaToken);
            CloseHandle(currentToken);
        }
    }
}
'@
}

function Format-CommandLine {
    param(
        [Parameter(Mandatory = $true)][string]$FilePath,
        [string[]]$Arguments = @()
    )
    $parts = New-Object System.Collections.Generic.List[string]
    $parts.Add('"' + $FilePath.Replace('"', '\"') + '"')
    foreach ($arg in $Arguments) {
        if ($arg -match '[\s"]') {
            $parts.Add('"' + $arg.Replace('"', '\"') + '"')
        }
        else {
            $parts.Add($arg)
        }
    }
    return ($parts -join ' ')
}

$script:UseLuaToken = (-not $SkipTokenDrop) -and [FacetUpdateTokenHelper]::IsCurrentProcessElevated()
if ($script:UseLuaToken) {
    Write-Host 'Runner process is elevated: launching installers and Facet under a standard-user LUA token.'
}

function Invoke-ProgramResult {
    param(
        [Parameter(Mandatory = $true)][string]$File,
        [string[]]$Arguments = @(),
        [int]$Seconds = 60
    )
    $workDir = Split-Path -Parent $File
    if (-not $workDir) { $workDir = $PWD.Path }
    if ($script:UseLuaToken) {
        $cmdLine = Format-CommandLine -FilePath $File -Arguments $Arguments
        return [FacetUpdateTokenHelper]::RunLua($File, $cmdLine, $workDir, $Seconds * 1000)
    }
    $startParams = @{
        FilePath         = $File
        WorkingDirectory = $workDir
        PassThru         = $true
        WindowStyle      = 'Hidden'
    }
    if ($Arguments.Count -gt 0) {
        $startParams.ArgumentList = $Arguments
    }
    $proc = Start-Process @startParams
    if (-not $proc.WaitForExit($Seconds * 1000)) {
        try { $proc.Kill($true) } catch {}
        return [PSCustomObject]@{ TimedOut = $true; ExitCode = 1460 }
    }
    return [PSCustomObject]@{ TimedOut = $false; ExitCode = $proc.ExitCode }
}

function Invoke-Program {
    param(
        [Parameter(Mandatory = $true)][string]$File,
        [string[]]$Arguments = @(),
        [int]$Seconds = 60
    )
    $what = "$(Split-Path -Leaf $File) $($Arguments -join ' ')"
    $res = Invoke-ProgramResult -File $File -Arguments $Arguments -Seconds $Seconds
    if ($res.TimedOut) {
        throw "$what timed out after $Seconds s"
    }
    if ($res.ExitCode -ne 0) {
        throw "$what failed (exit code $($res.ExitCode))"
    }
}

function Get-CoreProcesses {
    $expectedPath = [IO.Path]::GetFullPath((Join-Path $AppDir 'facet.exe'))
    $procs = @(Get-Process -Name $ProcessName -ErrorAction SilentlyContinue)
    if (-not $SkipTokenDrop -and $ProcessName -eq 'facet') {
        return $procs
    }
    return @($procs | Where-Object {
        try {
            $_.Path -and [string]::Equals([IO.Path]::GetFullPath($_.Path), $expectedPath, [StringComparison]::OrdinalIgnoreCase)
        }
        catch {
            $false
        }
    })
}

function Save-Snapshot {
    param([Parameter(Mandatory = $true)][string]$Name)
    $out = Join-Path $WorkDir "reg-$Name.txt"
    & $Xtask regsnap $out
    if ($LASTEXITCODE -ne 0) {
        throw "regsnap $Name failed ($LASTEXITCODE)"
    }
}

function Test-Restored {
    param(
        [Parameter(Mandatory = $true)][string]$BaselineName,
        [Parameter(Mandatory = $true)][string]$CurrentName
    )
    $basePath = Join-Path $WorkDir "reg-$BaselineName.txt"
    $curPath = Join-Path $WorkDir "reg-$CurrentName.txt"
    & $Xtask regdiff $basePath $curPath | Out-Host
    return ($LASTEXITCODE -eq 0)
}

function Get-RunKeyValues {
    if ($RunKeyPath -match '^HK[A-Z]+:') {
        $run = Get-ItemProperty -Path $RunKeyPath -ErrorAction SilentlyContinue
        if (-not $run) { return @() }
        return @($run.PSObject.Properties.Value)
    }
    if (-not (Test-Path -LiteralPath $RunKeyPath -PathType Leaf)) { return @() }
    $obj = Get-Content -LiteralPath $RunKeyPath -Raw | ConvertFrom-Json
    return @($obj.PSObject.Properties.Value)
}

function Wait-Applied {
    param(
        [int]$Seconds = 30,
        [int]$ExcludePid = 0
    )
    $facetExe = Join-Path $AppDir 'facet.exe'
    $deadline = (Get-Date).AddSeconds($Seconds)
    while ((Get-Date) -lt $deadline) {
        $values = @(Get-RunKeyValues)
        $procs = @(Get-CoreProcesses | Where-Object { $ExcludePid -le 0 -or $_.Id -ne $ExcludePid })
        if ($procs.Count -gt 0 -and ($values -contains "`"$facetExe`"")) {
            return $procs
        }
        Start-Sleep -Milliseconds 50
    }
    Get-ChildItem (Join-Path $DataDir 'logs') -ErrorAction SilentlyContinue |
        ForEach-Object { Get-Content -LiteralPath $_.FullName -Tail 40 } | Out-Host
    throw "Core did not start and apply its settings within $Seconds s"
}

function Wait-CoreStopped {
    param([int]$Seconds = 15)
    $deadline = (Get-Date).AddSeconds($Seconds)
    while ((@(Get-CoreProcesses).Count -gt 0) -and (Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 50
    }
    if (@(Get-CoreProcesses).Count -gt 0) {
        throw "Core still runs $Seconds s after quit"
    }
}

function Get-InstalledDisplayVersion {
    if ($UninstallKeyPath -match '^HK[A-Z]+:') {
        $entry = Get-ItemProperty -Path $UninstallKeyPath -ErrorAction SilentlyContinue
        if (-not $entry) { return $null }
        return [string]$entry.DisplayVersion
    }
    if (-not (Test-Path -LiteralPath $UninstallKeyPath -PathType Leaf)) { return $null }
    $obj = Get-Content -LiteralPath $UninstallKeyPath -Raw | ConvertFrom-Json
    return [string]$obj.DisplayVersion
}

function Assert-SettingsPreserved {
    param([Parameter(Mandatory = $true)][string]$Context)
    if (-not (Test-Path -LiteralPath $SettingsPath -PathType Leaf)) {
        throw "[$Context] settings file missing at $SettingsPath"
    }
    $text = [IO.File]::ReadAllText($SettingsPath)
    foreach ($line in $script:PreservedSettingsLines) {
        if ($text.IndexOf($line, [StringComparison]::Ordinal) -lt 0) {
            throw "[$Context] settings file lost expected entry: $line"
        }
    }
}

function Assert-InstalledManifestAndHashes {
    param(
        [Parameter(Mandatory = $true)][string]$Context,
        [Parameter(Mandatory = $true)][hashtable]$ExpectedHashes
    )
    if (-not (Test-Path -LiteralPath $AppDir -PathType Container)) {
        throw "[$Context] app directory missing: $AppDir"
    }
    $actualNames = @(Get-ChildItem -LiteralPath $AppDir -Force | Select-Object -ExpandProperty Name | Sort-Object)
    $expectedNames = @($script:ExpectedInstalledFiles | Sort-Object)
    $missing = @($expectedNames | Where-Object { $_ -notin $actualNames })
    $extra = @($actualNames | Where-Object { $_ -notin $expectedNames })
    if ($missing.Count -gt 0) {
        throw "[$Context] missing installed file(s): $($missing -join ', ')"
    }
    if ($extra.Count -gt 0) {
        throw "[$Context] unexpected/old file(s) left in ${AppDir}: $($extra -join ', ')"
    }
    foreach ($name in $script:HashedPayloadFiles) {
        $installedPath = Join-Path $AppDir $name
        $actualHash = (Get-FileHash -LiteralPath $installedPath -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actualHash -ne $ExpectedHashes[$name]) {
            throw "[$Context] installed $name hash mismatch: expected $($ExpectedHashes[$name]), got $actualHash"
        }
    }
    $legacyDir = Join-Path (Split-Path -Parent $AppDir) 'snip'
    if (Test-Path -LiteralPath $legacyDir) {
        throw "[$Context] legacy folder still present: $legacyDir"
    }
}

function Assert-NewVersionRunningAndClean {
    param(
        [Parameter(Mandatory = $true)][string]$Context,
        [Parameter(Mandatory = $true)][string]$ExpectedVersion,
        [Parameter(Mandatory = $true)][hashtable]$ExpectedHashes,
        [int]$PreviousPid = 0
    )
    $facetExe = Join-Path $AppDir 'facet.exe'
    $procs = @(Wait-Applied -Seconds 30 -ExcludePid $PreviousPid)
    $allProcs = @(Get-CoreProcesses)
    if ($allProcs.Count -ne 1) {
        throw "[$Context] expected exactly 1 running Core process, found $($allProcs.Count)"
    }
    if ($PreviousPid -gt 0 -and $allProcs[0].Id -eq $PreviousPid) {
        throw "[$Context] old Core PID $PreviousPid is still running instead of the new version"
    }
    $procPath = $procs[0].Path
    if (!$procPath -or -not [string]::Equals([IO.Path]::GetFullPath($procPath), [IO.Path]::GetFullPath($facetExe), [StringComparison]::OrdinalIgnoreCase)) {
        throw "[$Context] running Core path '$procPath' does not match '$facetExe'"
    }
    $displayVersion = Get-InstalledDisplayVersion
    if ($displayVersion -ne $ExpectedVersion) {
        throw "[$Context] Uninstall DisplayVersion '$displayVersion' != expected '$ExpectedVersion'"
    }
    $fileVersion = [string](Get-Item -LiteralPath $facetExe).VersionInfo.ProductVersion
    if (!$fileVersion -or ($fileVersion -notmatch ('^' + [regex]::Escape($ExpectedVersion) + '(\.0)?$'))) {
        throw "[$Context] installed facet.exe ProductVersion '$fileVersion' != expected '$ExpectedVersion'"
    }
    Assert-InstalledManifestAndHashes -Context $Context -ExpectedHashes $ExpectedHashes
    Assert-SettingsPreserved -Context "$Context (after update)"

    # Exercise Core IPC and verify Windows settings are applied as the new version expects.
    Invoke-Program -File $facetExe -Arguments @('screenclip', 'on') -Seconds 15
    Assert-SettingsPreserved -Context "$Context (after screenclip on)"
    Save-Snapshot -Name "$Context-applied"
    if (Test-Restored -BaselineName "$Context-before" -CurrentName "$Context-applied") {
        throw "[$Context] Core applied no Windows settings after update"
    }
}

function Invoke-UninstallAndVerify {
    param([Parameter(Mandatory = $true)][string]$Context)
    $unins = Join-Path $AppDir 'unins000.exe'
    $facetExe = Join-Path $AppDir 'facet.exe'
    Invoke-Program -File $unins -Arguments $script:UninstallSwitches -Seconds 60
    $deadline = (Get-Date).AddSeconds(15)
    while ((Test-Path -LiteralPath $AppDir) -and (Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 50
    }
    if (Test-Path -LiteralPath $facetExe) {
        throw "[$Context] facet.exe still present after uninstall"
    }
    if (@(Get-CoreProcesses).Count -gt 0) {
        throw "[$Context] Core still running after uninstall"
    }
    Assert-SettingsPreserved -Context "$Context (after uninstall)"
    Save-Snapshot -Name "$Context-after"
    if (-not (Test-Restored -BaselineName "$Context-before" -CurrentName "$Context-after")) {
        throw "[$Context] uninstaller left Windows settings changed"
    }
}

function Reset-UserState {
    $settingsDir = Split-Path -Parent $SettingsPath
    foreach ($dir in @($settingsDir, $DataDir)) {
        if (Test-Path -LiteralPath $dir) {
            Remove-Item -LiteralPath $dir -Recurse -Force
        }
    }
}

function Write-TestSettings {
    $settingsDir = Split-Path -Parent $SettingsPath
    New-Item -ItemType Directory -Path $settingsDir -Force | Out-Null
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [IO.File]::WriteAllText($SettingsPath, $script:SettingsContent, $utf8NoBom)
}

function Get-OldInstallers {
    param([Parameter(Mandatory = $true)][string]$CacheDir)
    New-Item -ItemType Directory -Path $CacheDir -Force | Out-Null
    $paths = @{}
    $ProgressPreference = 'SilentlyContinue'
    foreach ($rel in $Releases) {
        $ver = [string]$rel.Version
        $expectedHash = ([string]$rel.Sha256).ToLowerInvariant()
        if ($rel.ContainsKey('LocalPath') -and $rel.LocalPath) {
            $dest = [IO.Path]::GetFullPath([string]$rel.LocalPath)
            if (-not (Test-Path -LiteralPath $dest -PathType Leaf)) {
                throw "Local installer missing for ${ver}: $dest"
            }
        }
        else {
            $dest = Join-Path $CacheDir "facet-setup-$ver.exe"
            Write-Host "Downloading Facet $ver installer from $($rel.Url)"
            Invoke-WebRequest -Uri ([string]$rel.Url) -OutFile $dest -TimeoutSec 120
        }
        $actualHash = (Get-FileHash -LiteralPath $dest -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actualHash -ne $expectedHash) {
            throw "Facet $ver installer SHA-256 mismatch: expected $expectedHash, got $actualHash"
        }
        $paths[$ver] = $dest
    }
    return $paths
}

# --- Main ---

New-Item -ItemType Directory -Path $WorkDir -Force | Out-Null
$NewSetup = [IO.Path]::GetFullPath($NewSetup)
$ExpectedFilesDir = [IO.Path]::GetFullPath($ExpectedFilesDir)
$Xtask = [IO.Path]::GetFullPath($Xtask)

if (-not (Test-Path -LiteralPath $NewSetup -PathType Leaf)) {
    throw "New setup executable not found: $NewSetup"
}
$newSetupHash = (Get-FileHash -LiteralPath $NewSetup -Algorithm SHA256).Hash.ToLowerInvariant()

if (-not $NewVersion) {
    $leaf = Split-Path -Leaf $NewSetup
    if ($leaf -match 'facet-setup-(\d+\.\d+\.\d+)\.exe$') {
        $NewVersion = $Matches[1]
    }
    else {
        $NewVersion = [string](Get-Item -LiteralPath (Join-Path $ExpectedFilesDir 'facet.exe')).VersionInfo.ProductVersion
    }
}
if ($NewVersion -notmatch '^\d+\.\d+\.\d+$') {
    throw "Cannot determine new semantic version (got '$NewVersion')"
}

$expectedHashes = @{}
foreach ($name in $script:HashedPayloadFiles) {
    $folder = if ($name -like 'LICENSE-*' -and !$SkipTokenDrop) {
        Join-Path $PSScriptRoot '..\..'
    } else { $ExpectedFilesDir }
    $p = Join-Path $folder $name
    if (-not (Test-Path -LiteralPath $p -PathType Leaf)) {
        throw "Expected payload file missing: $p"
    }
    $expectedHashes[$name] = (Get-FileHash -LiteralPath $p -Algorithm SHA256).Hash.ToLowerInvariant()
}

$oldInstallers = Get-OldInstallers -CacheDir (Join-Path $WorkDir 'downloads')
$facetExe = Join-Path $AppDir 'facet.exe'

# 1. Live update with Facet running from each released version (0.7.0, 0.8.0, 0.9.0).
foreach ($rel in $Releases) {
    $oldVer = [string]$rel.Version
    $ctx = "live-$oldVer"
    Write-Host "== Update test: $oldVer -> $NewVersion (Facet running)"
    Reset-UserState
    Save-Snapshot -Name "$ctx-before"
    Write-TestSettings

    Invoke-Program -File $oldInstallers[$oldVer] -Arguments $script:FreshInstallSwitches -Seconds 60
    $oldProcs = @(Wait-Applied -Seconds 30)
    if ($oldProcs.Count -ne 1) {
        throw "[$ctx] expected 1 running Core after installing $oldVer, found $($oldProcs.Count)"
    }
    $oldPid = $oldProcs[0].Id
    $installedOldVer = Get-InstalledDisplayVersion
    if ($installedOldVer -ne $oldVer) {
        throw "[$ctx] expected installed DisplayVersion '$oldVer', got '$installedOldVer'"
    }

    if ([version]$NewVersion -gt [version]$oldVer) {
        Invoke-Program -File $NewSetup -Arguments $script:UpdaterSetupSwitches -Seconds 60
    }
    else {
        # snip.iss intentionally rejects /RELAUNCH when After <= Before so a stale helper
        # cannot downgrade or reinstall the same version. Verify that guard, then exercise
        # the in-place upgrade with the same switches minus /RELAUNCH.
        $guardRes = Invoke-ProgramResult -File $NewSetup -Arguments $script:UpdaterSetupSwitches -Seconds 60
        if ($guardRes.TimedOut -or $guardRes.ExitCode -eq 0) {
            throw "[$ctx] expected /RELAUNCH to refuse same/older version ($oldVer -> $NewVersion), got exit=$($guardRes.ExitCode) timedOut=$($guardRes.TimedOut)"
        }
        $stillOld = @(Get-CoreProcesses)
        if ($stillOld.Count -ne 1 -or $stillOld[0].Id -ne $oldPid) {
            throw "[$ctx] refused /RELAUNCH disturbed running Core (expected PID $oldPid)"
        }
        Invoke-Program -File $NewSetup -Arguments $script:ManualSetupSwitches -Seconds 60
    }

    Assert-NewVersionRunningAndClean -Context $ctx -ExpectedVersion $NewVersion -ExpectedHashes $expectedHashes -PreviousPid $oldPid
    Invoke-UninstallAndVerify -Context $ctx
    Reset-UserState
}

# 2. Update with Facet closed (from 0.8.0 or first available release).
$closedOldVer = if ($oldInstallers.ContainsKey('0.8.0')) { '0.8.0' } else { [string]$Releases[0].Version }
$closedCtx = "closed-$closedOldVer"
Write-Host "== Update test: $closedOldVer -> $NewVersion (Facet closed)"
Reset-UserState
Save-Snapshot -Name "$closedCtx-before"
Write-TestSettings

Invoke-Program -File $oldInstallers[$closedOldVer] -Arguments $script:FreshInstallSwitches -Seconds 60
[void](Wait-Applied -Seconds 30)
Invoke-Program -File $facetExe -Arguments @('quit') -Seconds 15
Wait-CoreStopped -Seconds 15

# /RELAUNCH requires a live Core for `facet-update.exe prepare`; a closed-Facet update uses
# the manual silent switches without /RELAUNCH.
Invoke-Program -File $NewSetup -Arguments $script:ManualSetupSwitches -Seconds 60
Assert-NewVersionRunningAndClean -Context $closedCtx -ExpectedVersion $NewVersion -ExpectedHashes $expectedHashes
Invoke-UninstallAndVerify -Context $closedCtx
Reset-UserState

# 3. Interrupted update: facet.exe held open by another process.
$lockOldVer = if ($oldInstallers.ContainsKey('0.8.0')) { '0.8.0' } else { [string]$Releases[0].Version }
$lockCtx = "interrupted-$lockOldVer"
Write-Host "== Update test: $lockOldVer -> $NewVersion (interrupted: facet.exe held open)"
Reset-UserState
Save-Snapshot -Name "$lockCtx-before"
Write-TestSettings

Invoke-Program -File $oldInstallers[$lockOldVer] -Arguments $script:FreshInstallSwitches -Seconds 60
$beforeLock = @(Wait-Applied -Seconds 30)
if ($beforeLock.Count -ne 1) { throw "[$lockCtx] expected one Core before the lock" }
$beforeLockHash = (Get-FileHash -LiteralPath $facetExe).Hash

$readyFile = Join-Path $WorkDir 'lock-ready.txt'
$stopFile = Join-Path $WorkDir 'lock-stop.txt'
foreach ($f in @($readyFile, $stopFile)) {
    if (Test-Path -LiteralPath $f) { Remove-Item -LiteralPath $f -Force }
}
$holderScript = Join-Path $WorkDir 'hold-file.ps1'
@'
param([string]$Target, [string]$Ready, [string]$Stop)
$fs = [System.IO.File]::Open($Target, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::Read)
try {
    [System.IO.File]::WriteAllText($Ready, 'locked')
    $deadline = (Get-Date).AddSeconds(90)
    while (-not (Test-Path -LiteralPath $Stop) -and (Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 50
    }
}
finally {
    $fs.Dispose()
}
'@ | Set-Content -LiteralPath $holderScript -Encoding utf8NoBOM

$holder = Start-Process -FilePath 'pwsh' -ArgumentList @('-NoProfile', '-File', $holderScript, $facetExe, $readyFile, $stopFile) -WindowStyle Hidden -PassThru
try {
    $waitLock = (Get-Date).AddSeconds(15)
    while (-not (Test-Path -LiteralPath $readyFile) -and (Get-Date) -lt $waitLock) {
        Start-Sleep -Milliseconds 50
    }
    if (-not (Test-Path -LiteralPath $readyFile)) {
        throw "[$lockCtx] lock holder did not acquire lock on $facetExe"
    }

    $lockSwitches = if ([version]$NewVersion -gt [version]$lockOldVer) {
        $script:UpdaterSetupSwitches
    }
    else {
        $script:ManualSetupSwitches
    }
    $interruptedRes = Invoke-ProgramResult -File $NewSetup -Arguments $lockSwitches -Seconds 30
    if ($interruptedRes.TimedOut) { throw "[$lockCtx] Setup timed out on a locked file" }
    if ($interruptedRes.ExitCode -eq 0) {
        throw "[$lockCtx] Setup unexpectedly succeeded while $facetExe was held open by another process"
    }
    Write-Host "[$lockCtx] Setup stopped cleanly on locked file (exit=$($interruptedRes.ExitCode), timedOut=$($interruptedRes.TimedOut))"
}
finally {
    [IO.File]::WriteAllText($stopFile, 'stop')
    if (-not $holder.WaitForExit(10000)) {
        try { $holder.Kill($true) } catch {}
    }
}

# With /RELAUNCH, DeinitializeSetup must restart Core on failure; only manual Setup
# leaves Core stopped on failure.
if (($lockSwitches -notcontains '/RELAUNCH') -and (@(Get-CoreProcesses).Count -eq 0)) {
    Start-Process -FilePath $facetExe -WindowStyle Hidden | Out-Null
}
if ((Get-FileHash -LiteralPath $facetExe).Hash -ne $beforeLockHash) {
    throw "[$lockCtx] locked Core was replaced"
}
$afterLockProcs = @(Wait-Applied -Seconds 30 -ExcludePid $beforeLock[0].Id)
if ($afterLockProcs.Count -ne 1) {
    throw "[$lockCtx] expected 1 working Core after interrupted update, found $($afterLockProcs.Count)"
}
Invoke-Program -File $facetExe -Arguments @('screenclip', 'on') -Seconds 15
Assert-SettingsPreserved -Context "$lockCtx (after interrupted update)"
Invoke-UninstallAndVerify -Context $lockCtx
Reset-UserState

if ((Get-FileHash -LiteralPath $NewSetup -Algorithm SHA256).Hash.ToLowerInvariant() -ne $newSetupHash) {
    throw 'New Setup executable changed during the update tests'
}
Write-Host "All update tests passed ($($Releases.Count) live + 1 closed + 1 interrupted)."
