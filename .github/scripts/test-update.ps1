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
    With -FaultTrials it runs the interrupted, blocked and damaged updates instead, along with
    administrator installs followed by non-admin removal and updates of a copy outside the
    usual folder.

    When running under an elevated UAC-off account (such as GitHub Actions' runneradmin),
    normally spawns Setup, Facet and the uninstaller under a standard-user restricted token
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
    # On a hosted runner with the trial compiler and disposable V: volume.
    [switch]$FaultTrials,
    # Runs every $FaultParts-th fault case, starting with case $FaultPart (from 0).
    [ValidateRange(0, 99)]
    [int]$FaultPart = 0,
    [ValidateRange(1, 100)]
    [int]$FaultParts = 1,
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

# Setup from 0.9.1 on makes these for the tasks on the taskbar icon.
$script:TaskFolder = 'Facet.Shell'
$script:TaskIcons = @('colour.ico', 'recording.ico', 'screenshot.ico', 'settings.ico')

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

. (Join-Path $PSScriptRoot 'update-state.ps1')

if (-not ('FacetUpdateTokenHelper' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;
using System.Security.AccessControl;
using System.Security.Principal;

public static class FacetUpdateTokenHelper
{
    private const uint TOKEN_ASSIGN_PRIMARY = 0x0001;
    private const uint TOKEN_DUPLICATE = 0x0002;
    private const uint TOKEN_ADJUST_DEFAULT = 0x0080;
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

    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool SetTokenInformation(IntPtr token, int kind, IntPtr value, int size);

    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool GetTokenInformation(IntPtr token, int kind, IntPtr value, int size, out int returned);

    private const int TokenOwner = 4, TokenDefaultDacl = 6, TokenElevationType = 18, TokenIntegrityLevel = 25;
    private static bool described;

    private static void Describe(string stage, IntPtr token)
    {
        if (described) return;
        IntPtr data = Marshal.AllocHGlobal(256);
        try
        {
            if (!GetTokenInformation(token, TokenElevationType, data, 256, out _))
                throw new Win32Exception(Marshal.GetLastWin32Error());
            int elevation = Marshal.ReadInt32(data);
            if (!GetTokenInformation(token, TokenIntegrityLevel, data, 256, out _))
                throw new Win32Exception(Marshal.GetLastWin32Error());
            var level = new SecurityIdentifier(Marshal.ReadIntPtr(data));
            using var who = new WindowsIdentity(token);
            Console.WriteLine($"{stage} elevation type {elevation}, integrity {level}, user {who.User}, owner {who.Owner}");
        }
        finally { Marshal.FreeHGlobal(data); }
    }

    private static void SetDefault(IntPtr token, int kind, byte[] value)
    {
        // TOKEN_OWNER and TOKEN_DEFAULT_DACL contain one pointer.
        // TOKEN_MANDATORY_LABEL contains a SID_AND_ATTRIBUTES.
        int header = kind == TokenIntegrityLevel ? IntPtr.Size * 2 : IntPtr.Size;
        IntPtr data = Marshal.AllocHGlobal(header + value.Length);
        try
        {
            IntPtr body = IntPtr.Add(data, header);
            Marshal.Copy(value, 0, body, value.Length);
            Marshal.WriteIntPtr(data, body);
            if (kind == TokenIntegrityLevel)
                Marshal.WriteInt32(data, IntPtr.Size, 0x20); // SE_GROUP_INTEGRITY
            if (!SetTokenInformation(token, kind, data, kind == TokenIntegrityLevel ? header + value.Length : header))
                throw new Win32Exception(Marshal.GetLastWin32Error(), "SetTokenInformation " + kind);
        }
        finally { Marshal.FreeHGlobal(data); }
    }

    private static byte[] SidBytes(SecurityIdentifier sid)
    {
        var bytes = new byte[sid.BinaryLength];
        sid.GetBinaryForm(bytes, 0);
        return bytes;
    }

    private static void ConfigureChild(IntPtr token)
    {
        // Change only this disposable restricted token. Objects created by
        // the child must be usable by its user without the Administrators SID.
        Describe("Restricted token before", token);
        using var who = new WindowsIdentity(token);
        SetDefault(token, TokenOwner, SidBytes(who.User));
        var acl = new RawSecurityDescriptor("D:(A;;GA;;;SY)(A;;GA;;;" + who.User.Value + ")").DiscretionaryAcl;
        var bytes = new byte[acl.BinaryLength];
        acl.GetBinaryForm(bytes, 0);
        SetDefault(token, TokenDefaultDacl, bytes);
        SetDefault(token, TokenIntegrityLevel, SidBytes(new SecurityIdentifier("S-1-16-8192")));
        Describe("Restricted token after", token);
        described = true;
    }

    public static bool IsCurrentProcessElevated(bool requireDefaultToken)
    {
        IntPtr token;
        if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, out token))
        {
            throw new Win32Exception(Marshal.GetLastWin32Error(), "OpenProcessToken failed");
        }
        try
        {
            if (requireDefaultToken)
            {
                IntPtr kind = Marshal.AllocHGlobal(sizeof(int));
                try
                {
                    if (!GetTokenInformation(token, TokenElevationType, kind, sizeof(int), out _))
                        throw new Win32Exception(Marshal.GetLastWin32Error(), "GetTokenInformation(TokenElevationType)");
                    if (Marshal.ReadInt32(kind) != 1) return false; // TokenElevationTypeDefault
                }
                finally { Marshal.FreeHGlobal(kind); }
            }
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
        public int ProcessId;
    }

    public static RunResult RunLua(string applicationName, string commandLine, string workingDirectory, int timeoutMs)
    {
        IntPtr currentToken;
        if (!OpenProcessToken(GetCurrentProcess(), TOKEN_ASSIGN_PRIMARY | TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ADJUST_DEFAULT, out currentToken))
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
            ConfigureChild(luaToken);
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
            // The explicit restart and sleep-only fixture run asynchronously.
            if (timeoutMs == 0) return new RunResult { ProcessId = pi.dwProcessId };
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

$script:LastAppDir = $AppDir
$script:UnsafeToStart = $false
if ($FaultParts -ne 1 -and !$FaultTrials) { throw 'FaultParts requires FaultTrials' }
if ($FaultPart -ge $FaultParts) { throw "There is no part $FaultPart of $FaultParts" }
if ($FaultTrials) {
    if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or $SkipTokenDrop) {
        throw 'Fault trials require a disposable GitHub runner'
    }
}
trap {
    if ($FaultTrials) {
        try { Show-UpdateFailure } catch { Write-Host "Diagnostic error $_" }
    }
    break
}

function Show-UpdateFailure {
    $ErrorActionPreference = 'Continue'
    $folder = $script:LastAppDir
    $exe = Join-Path $folder 'facet.exe'
    Write-Host "App directory $folder exists=$(Test-Path -LiteralPath $folder)"
    Get-ChildItem -LiteralPath $folder -Force -Recurse -ErrorAction SilentlyContinue |
        Select-Object FullName, Length | Format-Table -AutoSize | Out-Host
    Get-ChildItem -LiteralPath $script:WorkDir -Filter '*.log' -File -ErrorAction SilentlyContinue |
        Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 2 | ForEach-Object {
            Write-Host "Setup log $($_.Name)"
            Get-Content -LiteralPath $_.FullName -Tail 55 | Out-Host
        }
    Write-Host "Expected sign-in command '$exe'. Matching Run values follow"
    (Get-RunCommand) | Where-Object { $_ -like '*facet.exe*' } | Out-Host
    $running = @(Get-Process -Name facet,facet-ui,facet-video,facet-update -ErrorAction SilentlyContinue)
    Write-Host "Facet processes $($running.Count)"
    $running | Select-Object Id, ProcessName, Path, SessionId, HasExited, ExitCode | Format-Table | Out-Host
    if ((Test-Path -LiteralPath $exe -PathType Leaf) -and !$script:UnsafeToStart) {
        try {
            $direct = Invoke-ProgramResult -File $exe -Seconds 5
            Write-Host "Direct Core launch exit=$($direct.ExitCode), timedOut=$($direct.TimedOut)"
        }
        catch { Write-Host "Direct Core launch failed $_" }
    }
    else { Write-Host 'No direct start of a missing or potentially mixed release.' }
    $logs = Join-Path $DataDir 'logs'
    Write-Host "Facet logs $logs exists=$(Test-Path -LiteralPath $logs)"
    Get-ChildItem -LiteralPath $logs -File -ErrorAction SilentlyContinue |
        ForEach-Object { Write-Host $_.Name; Get-Content -LiteralPath $_.FullName -Tail 45 } | Out-Host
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

$script:UseLuaToken = (-not $SkipTokenDrop) -and [FacetUpdateTokenHelper]::IsCurrentProcessElevated($false)
if ($script:UseLuaToken) {
    Write-Host 'Runner process is elevated: launching installers and Facet under a standard-user LUA token.'
}

function Invoke-ProgramResult {
    param(
        [Parameter(Mandatory = $true)][string]$File,
        [string[]]$Arguments = @(),
        [int]$Seconds = 60
    )
    if ($FaultTrials -and ($File -match '(facet-setup-[\d.]+|kill-trial|unins\d+)\.exe$') -and !($Arguments -like '/LOG=*')) {
        $logPath = Join-Path $script:WorkDir ("setup-{0}.log" -f [guid]::NewGuid())
        $Arguments += "/LOG=$logPath"
    }
    $workDir = Split-Path -Parent $File
    if (-not $workDir) { $workDir = $PWD.Path }
    if ($script:UseLuaToken) {
        $cmdLine = Format-CommandLine -FilePath $File -Arguments $Arguments
        $result = [FacetUpdateTokenHelper]::RunLua($File, $cmdLine, $workDir, $Seconds * 1000)
        if ($FaultTrials) { Write-Host "Program $File exit=$($result.ExitCode), timeout=$($result.TimedOut)" }
        return $result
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

function Set-TestScreenclip([string]$Context, [bool]$Enabled) {
    $exe = Join-Path $AppDir 'facet.exe'
    $mode = if ($Enabled) { 'on' } else { 'off' }
    $name = "$Context-$mode"
    Invoke-Program -File $exe -Arguments @('screenclip', $mode) -Seconds 15
    # A successful pipe command can precede both the file write and registration.
    Wait-Registration $name $exe $Enabled
    $script:ScreenclipOn = $Enabled
    Assert-SettingsPreserved -Context $name
    if ($Enabled -and (Test-Restored $name)) { throw "[$name] no Windows changes" }
}

function Assert-InstalledManifestAndHashes {
    param(
        [Parameter(Mandatory = $true)][string]$Context,
        [Parameter(Mandatory = $true)][hashtable]$ExpectedHashes,
        # Off for a release from before the taskbar tasks: it has no folder for them.
        [switch]$Tasks
    )
    if (-not (Test-Path -LiteralPath $AppDir -PathType Container)) {
        throw "[$Context] app directory missing: $AppDir"
    }
    $actualNames = @(Get-ChildItem -LiteralPath $AppDir -Force | Select-Object -ExpandProperty Name | Sort-Object)
    $expectedNames = @($script:ExpectedInstalledFiles + @(if ($Tasks) { $script:TaskFolder }) | Sort-Object)
    $missing = @($expectedNames | Where-Object { $_ -notin $actualNames })
    $extra = @($actualNames | Where-Object { $_ -notin $expectedNames })
    if ($missing.Count -gt 0) {
        throw "[$Context] missing installed file(s): $($missing -join ', ')"
    }
    if ($extra.Count -gt 0) {
        throw "[$Context] unexpected/old file(s) left in ${AppDir}: $($extra -join ', ')"
    }
    if ($Tasks) {
        $icons = @(Get-ChildItem -LiteralPath (Join-Path $AppDir $script:TaskFolder) -Force |
            Where-Object { !$_.PSIsContainer -and $_.Length } | ForEach-Object Name)
        $all = @(Get-ChildItem -LiteralPath (Join-Path $AppDir $script:TaskFolder) -Force)
        if ($all.Count -ne $icons.Count -or (Compare-Object $script:TaskIcons $icons)) {
            throw "[$Context] unexpected taskbar icons: $($all -join ', ')"
        }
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
    Assert-InstalledManifestAndHashes -Context $Context -ExpectedHashes $ExpectedHashes -Tasks
    Assert-SettingsPreserved -Context "$Context (after update)"

    # Some retry cases start with a handler from the old version. Verify it
    # survived the update, then require an actual off -> on transition.
    Wait-Registration "$Context-started" $facetExe $script:ScreenclipOn
    if ($script:ScreenclipOn) { Set-TestScreenclip $Context $false }
    Set-TestScreenclip $Context $true
}

function Invoke-UninstallAndVerify {
    param([Parameter(Mandatory = $true)][string]$Context, [switch]$Registered)
    $unins = Join-Path $AppDir 'unins000.exe'
    $facetExe = Join-Path $AppDir 'facet.exe'
    $switches = $script:UninstallSwitches
    if ($Registered) {
        $apps = Get-ItemProperty -LiteralPath $UninstallKeyPath
        $quoted = '"' + $unins + '"'
        if ($apps.UninstallString -ne $quoted -or $apps.QuietUninstallString -ne "$quoted /SILENT") {
            throw "[$Context] unexpected Apps uninstall commands"
        }
        $switches = @('/SILENT', '/SUPPRESSMSGBOXES', '/NORESTART')
    }
    Invoke-Program -File $unins -Arguments $switches -Seconds 60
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
    # The uninstaller finishes in a temporary copy that keeps SetupMutex until it exits.
    # Until then another Setup says one is running.
    $setup = $null
    while ([Threading.Mutex]::TryOpenExisting('Local\Facet-Setup', [ref]$setup)) {
        $setup.Dispose()
        if ((Get-Date) -ge $deadline) { throw "[$Context] uninstaller still running" }
        Start-Sleep -Milliseconds 50
    }
    Assert-SettingsPreserved -Context "$Context (after uninstall)"
    Assert-Removed "$Context-after"
}

function Assert-UninstallPrivileges([string]$Context, [bool]$Admin) {
    # 6.7.4 TUninstallLogHeader. Both privilege bits trigger a UAC request.
    $data = [IO.File]::ReadAllBytes((Join-Path $AppDir 'unins000.dat'))
    $id = 'Inno Setup Uninstall Log (b) 64-bit'
    if ($data.Length -le 448 -or [Text.Encoding]::ASCII.GetString($data, 0, $id.Length) -cne $id -or
        [BitConverter]::ToUInt32($data, 320) -ne 1054 -or [BitConverter]::ToUInt32($data, 328) -ne $data.Length) {
        throw "[$Context] unexpected Inno uninstall log"
    }
    $flags = [BitConverter]::ToUInt32($data, 332)
    Write-Host "[$Context] uninstall flags $flags"
    if (($flags -band 0x80) -or [bool]($flags -band 1) -ne $Admin -or (!$Admin -and ($flags -band 0x40))) {
        throw "[$Context] expected a per-user uninstall log with admin=$Admin"
    }
}

function Invoke-AdminInstall([switch]$Upgrade) {
    if (!$FaultTrials -or !$script:UseLuaToken -or $SkipTokenDrop -or
        $env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or
        ![FacetUpdateTokenHelper]::IsCurrentProcessElevated($true)) {
        throw 'Administrator trials require a disposable elevated runner without a split token'
    }
    $case = if ($Upgrade) { 'admin-upgrade' } else { 'admin-fresh' }
    $setup = if ($Upgrade) { $oldInstallers['0.9.0'] } else { $NewSetup }
    $version = if ($Upgrade) { '0.9.0' } else { $NewVersion }
    Write-Host "== $case from $version"
    Reset-UserState
    Assert-Removed "$case-before"
    Write-TestSettings
    # UAC off means the user's normal token is already high. Setup starts
    # Core, so send quit at the same integrity before the restricted run.
    $log = Join-Path $WorkDir "$case.log"
    $process = Start-Process -FilePath $setup -WindowStyle Hidden -PassThru -ArgumentList (
        $script:FreshInstallSwitches + @('/LOG="' + $log + '"'))
    if (!$process.WaitForExit(60000) -or $process.ExitCode) { throw "[$case] administrator install failed" }
    $old = @(Wait-Applied)
    if ($old.Count -ne 1 -or (Get-InstalledDisplayVersion) -ne $version) { throw "[$case] bad starting install" }
    Assert-UninstallPrivileges $case $Upgrade.IsPresent
    $quit = Start-Process -FilePath $facetExe -WindowStyle Hidden -PassThru -ArgumentList 'quit'
    if (!$quit.WaitForExit(15000) -or $quit.ExitCode) { throw "[$case] quit failed" }
    Wait-CoreStopped
    Clear-PreviousRun
    if ($Upgrade) {
        $log = Join-Path $WorkDir "$case-update.log"
        Invoke-Program -File $NewSetup -Arguments ($script:ManualSetupSwitches + @("/LOG=$log"))
        Assert-UninstallPrivileges "$case-updated" $false
    }
    else {
        [void][FacetUpdateTokenHelper]::RunLua($facetExe, (Format-CommandLine -FilePath $facetExe), $AppDir, 0)
    }
    # Setup can succeed even if its final uninstall log repair was blocked.
    if (!(Select-String -LiteralPath $log -SimpleMatch 'Cleared uninstall privilege flags' -Quiet)) {
        throw "[$case] missing evidence of a marked log and verified repair"
    }
    Assert-NewVersionRunningAndClean -Context $case -ExpectedVersion $NewVersion -ExpectedHashes $expectedHashes -PreviousPid $old[0].Id
    Invoke-UninstallAndVerify -Context $case -Registered
    if (Test-Path -LiteralPath $AppDir) { throw "[$case] install folder survived uninstall" }
    Reset-UserState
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
    $script:ScreenclipOn = $false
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

function New-InterruptedSetup {
    # Five checkpoints, only in the disposable trial build.
    $source = [IO.File]::ReadAllText((Resolve-Path 'installer/snip.iss'))
    $stage = "if not DeleteFile(Temp) then Log('Temporary cleanup deferred for ' + Payload[I]);"
    $restore = "if Present(Saved) then MovePayload(Saved, Dir + Payload[I]);"
    $swap = "MovePayload(Work + Payload[I] + '.new', Dir + Payload[I]);"
    $inspect = 'Existing := NeedsRepair;'
    foreach ($checkpoint in 'function RecoverPayload(): Boolean;', $stage, $swap, $restore, $inspect) {
        if ([regex]::Matches($source, [regex]::Escape($checkpoint)).Count -ne 1) {
            throw "Missing unique checkpoint $checkpoint"
        }
    }
    $hook = @"
function KillSelf(Process: THandle; Code: DWORD): BOOL; external 'TerminateProcess@kernel32.dll stdcall';
procedure TrialStop(const Point: String);
begin
  if GetEnv('TRIAL_CASE') = Point then
  begin
    if not SaveStringToFile(GetEnv('TRIAL_MARKER'), AnsiString(Point), False) then
      RaiseException('Could not write checkpoint');
    KillSelf(GetCurrentProcess(), 71);
    RaiseException('Could not terminate the trial');
  end;
end;
function TrialExec(const Filename, Params, WorkingDir: String; const ShowCmd: Integer;
  const Wait: TExecWait; var Code: Integer): Boolean;
begin
  if GetEnv('TRIAL_CASE') = 'inspect-damage' then
  begin
    SaveStringToFile(GetEnv('TRIAL_MARKER') + '.called', AnsiString(Filename), False);
    RaiseException('Attempted to call an installed program during repair');
  end;
  Result := Exec(Filename, Params, WorkingDir, ShowCmd, Wait, Code);
end;
function RecoverPayload(): Boolean;
"@
    $copy = $source.Replace('Exec(', 'TrialExec(').Replace('function RecoverPayload(): Boolean;', $hook)
    $copy = $copy.Replace($inspect, "if NeedsRepair then TrialStop('inspect-damage'); $inspect")
    $copy = $copy.Replace($stage, "$stage if I = 4 then TrialStop('kill-stage');")
    $copy = $copy.Replace($swap, "begin $swap if I = 4 then TrialStop('kill-swap'); if I = 1 then TrialStop('kill-late'); end;")
    $copy = $copy.Replace($restore, "$restore if I = 2 then TrialStop('kill-repair');")
    $trial = Join-Path (Resolve-Path 'installer') 'kill-trial.iss'
    $compiler = Join-Path $env:RUNNER_TEMP 'inno\ISCC.exe'
    if (Test-Path -LiteralPath $trial) { throw 'Unexpected trial script' }
    try {
        [IO.File]::WriteAllText($trial, $copy)
        & $compiler /Q "/DAppVersion=$NewVersion" "/DFilesDir=$ExpectedFilesDir" "/O$WorkDir" /Fkill-trial $trial | Out-Host
        if ($LASTEXITCODE) { throw "Trial compile failed ($LASTEXITCODE)" }
    }
    finally { Remove-Item -LiteralPath $trial -Force }
    return Join-Path $WorkDir 'kill-trial.exe'
}

function Invoke-UpdateFault {
    param([string]$Case, [string]$Lock, [string]$From = '0.9.0', [string]$Candidate = $NewSetup,
        [string[]]$Missing = @())
    $control = $Case -eq 'released-control'
    $disk = $Case -eq 'disk-full'
    $direct = $Case -eq 'uninstall-interrupted'
    $late = $Case -in 'kill-late','kill-twice','uninstall-interrupted'
    $point = if ($late) { 'kill-late' } elseif ($Missing.Count) { 'kill-swap' } else { $Case }
    $kill = $point -in 'kill-stage','kill-swap','kill-late'
    $extra = @()
    if ($disk) {
        $volume = [IO.DriveInfo]::new('V')
        if ($volume.VolumeLabel -ne 'FacetTrial' -or $volume.TotalSize -gt 512MB) {
            throw 'The small trial volume was not mounted'
        }
        $AppDir = 'V:\Facet'
        $extra = @("/DIR=$AppDir")
    }
    $script:LastAppDir = $AppDir
    $exe = Join-Path $AppDir 'facet.exe'
    Write-Host "== $Case from $From"
    Reset-UserState
    Assert-Removed "$Case-before"
    Write-TestSettings
    # Only the new uninstaller knows how to recover a missing Core.
    $start = if ($direct) { $NewSetup } else { $oldInstallers[$From] }
    Invoke-Program -File $start -Arguments ($script:FreshInstallSwitches + $extra)
    $old = @(Wait-Applied)
    if ($old.Count -ne 1 -or (Get-InstalledDisplayVersion) -ne $From) { throw "[$Case] bad starting install" }
    if (!$disk -and !$direct) { Clear-PreviousRun }
    $original = @{}
    foreach ($name in $script:ExpectedInstalledFiles) {
        $original[$name] = (Get-FileHash -LiteralPath (Join-Path $AppDir $name)).Hash
    }
    $held = $null
    $sleeper = $null
    $log = Join-Path $WorkDir "$Case.log"
    $env:TRIAL_CASE = $point
    $env:TRIAL_MARKER = Join-Path $WorkDir "$Case.entered"
    if (Test-Path -LiteralPath $env:TRIAL_MARKER) { throw 'Stale checkpoint' }
    try {
        if ($Case -eq 'running-ui') {
            # No UI mutex. Exercise a genuine mapped image, without a reader lock.
            $compiler = Join-Path $env:SystemRoot 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
            $src = Join-Path $WorkDir 'sleep.cs'
            $fixture = Join-Path $WorkDir 'sleep.exe'
            'public static class Sleep { public static void Main() { System.Threading.Thread.Sleep(90000); } }' |
                Set-Content -LiteralPath $src -Encoding ascii
            & $compiler /nologo /target:winexe "/out:$fixture" $src | Out-Host
            if ($LASTEXITCODE) { throw 'Could not build sleep fixture' }
            $helper = Join-Path $AppDir $Lock
            $savedHelper = Join-Path $WorkDir 'original-ui.bin'
            Copy-Item -LiteralPath $helper -Destination $savedHelper
            Copy-Item -LiteralPath $fixture -Destination $helper -Force
            $started = [FacetUpdateTokenHelper]::RunLua($helper, (Format-CommandLine -FilePath $helper), $AppDir, 0)
            $sleeper = Get-Process -Id $started.ProcessId -ErrorAction Stop
            if ($sleeper.WaitForExit(250)) { throw 'The substitute helper exited' }
        }
        elseif ($Lock) {
            $held = [IO.File]::Open((Join-Path $AppDir $Lock), 'Open', 'Read', 'Read')
        }
        if ($disk) {
            $filler = Join-Path $AppDir 'space.bin'
            $held = [IO.File]::Open($filler, 'CreateNew', 'Write', 'None')
            $held.SetLength($volume.AvailableFreeSpace - 1MB)
            if ($volume.AvailableFreeSpace -gt 2MB) { throw 'Volume still has space' }
        }
        $switches = if ($direct) { $script:ManualSetupSwitches } else { $script:UpdaterSetupSwitches }
        $switches += $extra + @("/LOG=$log")
        $script:UnsafeToStart = $control
        $result = Invoke-ProgramResult -File $Candidate -Arguments $switches -Seconds 60
        if ($result.TimedOut -or $result.ExitCode -eq 0) { throw "[$Case] expected a prompt failure, got $($result.ExitCode)" }
        if ($sleeper -and ($sleeper.HasExited -or
                (Get-FileHash -LiteralPath $helper).Hash -ne (Get-FileHash -LiteralPath $fixture).Hash)) {
            throw 'The running helper was closed or replaced'
        }
        if ($kill -and ([IO.File]::ReadAllText($env:TRIAL_MARKER) -ne $point -or $result.ExitCode -ne 71)) {
            throw "Missed checkpoint $Case"
        }
        if ($disk -and !(Select-String -LiteralPath $log -Pattern 'disk space|free space|space available|space required' -Quiet)) {
            throw 'No evidence of a disk space refusal'
        }
        if ($Lock -and !$control -and !(Select-String -LiteralPath $log -SimpleMatch "$Lock`:" -Quiet)) {
            throw "[$Case] did not fail at $Lock"
        }
    }
    finally {
        if ($sleeper) {
            if (!$sleeper.HasExited) { $sleeper.Kill() }
            if (!$sleeper.WaitForExit(5000)) { throw 'The substitute helper did not exit' }
            Copy-Item -LiteralPath $savedHelper -Destination $helper -Force
        }
        if ($held) { $held.Dispose() }
        if ($disk -and $held) { Remove-Item -LiteralPath $filler -Force }
        Remove-Item Env:TRIAL_MARKER, Env:TRIAL_CASE
    }
    if ((Get-InstalledDisplayVersion) -ne $From) { throw "[$Case] Apps version changed" }
    Assert-SettingsPreserved -Context $Case
    if ($control) {
        if ((Get-FileHash -LiteralPath $exe).Hash -eq $original['facet.exe'] -or
            (Get-FileHash -LiteralPath (Join-Path $AppDir $Lock)).Hash -ne $original[$Lock]) {
            throw 'Released Setup did not reproduce the mixed installation'
        }
        Write-Host 'Reproduced with released Setup. Core changed, the locked helper and Apps stayed old.'
        # Repair before asking this copy to do anything else.
        Invoke-Program -File $Candidate -Arguments $script:ManualSetupSwitches
        $script:UnsafeToStart = $false
        [void](Wait-Applied)
    }
    elseif ($point -eq 'kill-swap' -or $late) {
        $stage = Join-Path $AppDir '.facet-update-B442F59C'
        if (@(Get-CoreProcesses).Count) { throw 'Core started with an incomplete payload' }
        foreach ($name in $original.Keys) {
            if ($name -like 'unins*') { $saved = Join-Path $AppDir $name }
            else { $saved = Join-Path $stage "$name.old" }
            if ((Get-FileHash -LiteralPath $saved).Hash -ne $original[$name]) {
                throw "[$Case] damaged original $name"
            }
            if ($name -like 'unins*') { continue }
            $incoming = Join-Path $AppDir $name
            if ($name -eq 'facet.exe' -or (!$late -and $name -like '*.exe')) {
                if (Test-Path -LiteralPath $incoming) { throw "[$Case] live program $name" }
                $incoming = Join-Path $stage "$name.new"
            }
            $folder = if ($name -like 'LICENSE-*') { $PWD.Path } else { $ExpectedFilesDir }
            if ((Get-FileHash -LiteralPath $incoming).Hash -ne (Get-FileHash -LiteralPath (Join-Path $folder $name)).Hash) {
                throw "[$Case] wrong staged or published file $name"
            }
        }
        if ($direct) {
            Invoke-UninstallAndVerify -Context $Case
            if ((Test-Path -LiteralPath $AppDir) -or (Test-Path -LiteralPath $UninstallKeyPath)) {
                throw 'Uninstall from the interrupted update left files or an Apps entry'
            }
            Reset-UserState
            return
        }
        if ($Case -eq 'kill-twice') {
            # Stop the first repair just after the old updater is restored.
            $env:TRIAL_CASE = 'kill-repair'
            $env:TRIAL_MARKER = Join-Path $WorkDir 'kill-repair.entered'
            try {
                if (Test-Path -LiteralPath $env:TRIAL_MARKER) { throw 'Stale checkpoint' }
                $second = Invoke-ProgramResult -File $Candidate -Arguments $script:ManualSetupSwitches
                if ($second.TimedOut -or $second.ExitCode -ne 71 -or
                    [IO.File]::ReadAllText($env:TRIAL_MARKER) -ne 'kill-repair') {
                    throw 'Missed the second stop during repair'
                }
            }
            finally { Remove-Item Env:TRIAL_MARKER, Env:TRIAL_CASE }
            if (@(Get-CoreProcesses).Count -or (Get-InstalledDisplayVersion) -ne $From) {
                throw 'Core ran or Apps changed during repair'
            }
            foreach ($name in $original.Keys) {
                $saved = Join-Path $AppDir $name
                if ($name -in 'facet.exe','facet-ui.exe') {
                    if (Test-Path -LiteralPath $saved) { throw "Still live during repair: $name" }
                    $saved = Join-Path $stage "$name.old"
                }
                if ((Get-FileHash -LiteralPath $saved).Hash -ne $original[$name]) {
                    throw "Mismatched original during repair: $name"
                }
            }
            Assert-SettingsPreserved -Context 'kill-repair'
        }
        if ($Missing.Count) {
            $script:UnsafeToStart = $true
            foreach ($name in $Missing) {
                if ($name -notin $script:HashedPayloadFiles) { throw 'Unexpected damage target' }
                Remove-Item -LiteralPath (Join-Path $stage "$name.old")
            }
            # Observe the actual preparation before the replacement can hide a bad recovery.
            $env:TRIAL_CASE = 'inspect-damage'
            $env:TRIAL_MARKER = Join-Path $WorkDir "$Case.inspected"
            try {
                if (Test-Path -LiteralPath $env:TRIAL_MARKER) { throw 'Stale checkpoint' }
                $probe = Invoke-ProgramResult -File $Candidate -Arguments $script:ManualSetupSwitches
                if ($probe.TimedOut -or $probe.ExitCode -ne 71 -or
                    [IO.File]::ReadAllText($env:TRIAL_MARKER) -ne 'inspect-damage' -or
                    (Test-Path -LiteralPath "$env:TRIAL_MARKER.called")) {
                    throw "[$Case] did not reach repair without launching a helper"
                }
            }
            finally { Remove-Item Env:TRIAL_MARKER, Env:TRIAL_CASE }
            if ((Test-Path -LiteralPath $exe) -or @(Get-CoreProcesses).Count -or
                (Get-InstalledDisplayVersion) -ne $From) { throw "[$Case] Core returned or Apps changed" }
            foreach ($name in $script:HashedPayloadFiles) {
                if ($name -in $Missing) { continue }
                if ((Get-FileHash -LiteralPath (Join-Path $stage "$name.old")).Hash -ne $original[$name]) {
                    throw "[$Case] lost the original $name"
                }
            }
            Assert-SettingsPreserved -Context "$Case (before full repair)"
        }
        # The user reruns ordinary Setup with Core closed.
        Invoke-Program -File $NewSetup -Arguments $script:ManualSetupSwitches
        Assert-NewVersionRunningAndClean -Context $Case -ExpectedVersion $NewVersion -ExpectedHashes $expectedHashes -PreviousPid $old[0].Id
        $script:UnsafeToStart = $false
    }
    else {
        if ($Case -eq 'kill-stage') {
            $staged = @(Get-ChildItem -LiteralPath (Join-Path $AppDir '.facet-update-B442F59C') -Force)
            if ($staged.Count -ne 5 -or @($staged | Where-Object Extension -ne '.new').Count) {
                throw 'Expected five staged files and no backups'
            }
        }
        else { Assert-InstalledManifestAndHashes -Context $Case -ExpectedHashes $original }
        foreach ($name in $original.Keys) {
            if ((Get-FileHash -LiteralPath (Join-Path $AppDir $name)).Hash -ne $original[$name]) {
                throw "[$Case] changed $name"
            }
        }
        # A killed Setup cannot restart Core. Inno can also decline a full
        # volume before PrepareToInstall, leaving the first process alive.
        if ($kill -or ($disk -and @(Get-CoreProcesses).Count -eq 0)) {
            if ($kill -and @(Get-CoreProcesses).Count -ne 0) { throw 'Core ran after a kill' }
            if ($script:UseLuaToken) {
                [void][FacetUpdateTokenHelper]::RunLua($exe, (Format-CommandLine -FilePath $exe), $AppDir, 0)
            }
            else { Start-Process -FilePath $exe -WindowStyle Hidden | Out-Null }
        }
        $excluded = if ($disk) { 0 } else { $old[0].Id }
        $running = @(Wait-Applied -ExcludePid $excluded)
        if ($running.Count -ne 1) { throw "[$Case] no working original Core" }
        Set-TestScreenclip "$case-original" $true
        Clear-PreviousRun
        Invoke-Program -File $NewSetup -Arguments ($script:UpdaterSetupSwitches + $extra)
        Assert-NewVersionRunningAndClean -Context $Case -ExpectedVersion $NewVersion -ExpectedHashes $expectedHashes -PreviousPid $running[0].Id
    }
    if (!$control) {
        foreach ($name in $original.Keys) {
            if ($name -like 'unins*') { continue }
            $folder = if ($name -like 'LICENSE-*') { $PWD.Path } else { $ExpectedFilesDir }
            $wanted = (Get-FileHash -LiteralPath (Join-Path $folder $name)).Hash
            if ((Get-FileHash -LiteralPath (Join-Path $AppDir $name)).Hash -ne $wanted) {
                throw "[$Case] retry left the wrong $name"
            }
        }
    }
    Invoke-UninstallAndVerify -Context $Case
    if (Test-Path -LiteralPath $AppDir) { throw "[$Case] install folder survived uninstall" }
    Reset-UserState
}

function Invoke-ManualWindow {
    param([string]$Page, [switch]$WithoutCore)
    $case = "manual-$Page"
    if ($WithoutCore) { $case += '-alone' }
    Write-Host "== $case from 0.9.0"
    $script:LastAppDir = $AppDir
    Reset-UserState
    Assert-Removed "$case-before"
    Write-TestSettings
    Invoke-Program -File $oldInstallers['0.9.0'] -Arguments $script:FreshInstallSwitches
    $old = @(Wait-Applied)
    if ($old.Count -ne 1 -or (Get-InstalledDisplayVersion) -ne '0.9.0') { throw "[$case] bad starting install" }
    $ui = Join-Path $AppDir 'facet-ui.exe'
    $cmd = Format-CommandLine -FilePath $ui -Arguments @($Page)
    [void][FacetUpdateTokenHelper]::RunLua($ui, $cmd, $AppDir, 0)
    # The request can be forwarded to the existing UI helper.
    $deadline = (Get-Date).AddSeconds(25)
    do {
        Start-Sleep -Milliseconds 100
        $window = Get-Process -Name facet-ui -ErrorAction SilentlyContinue |
            Where-Object { $_.Path -eq $ui -and $_.MainWindowHandle -ne 0 } | Select-Object -First 1
    } until ($window -or (Get-Date) -ge $deadline)
    if (!$window) { throw "[$case] no visible Facet window" }
    if ($WithoutCore) {
        Invoke-Program -File (Join-Path $AppDir 'facet.exe') -Arguments @('quit') -Seconds 15
        Wait-CoreStopped
    }
    $window.Refresh()
    if ($window.HasExited -or $window.MainWindowHandle -eq 0) { throw "[$case] window closed too soon" }
    Write-Host "[$case] window $($window.MainWindowHandle) in UI $($window.Id)"
    # No /RELAUNCH or Restart Manager. Setup must close the real UI safely.
    Clear-PreviousRun
    Invoke-Program -File $NewSetup -Arguments $script:ManualSetupSwitches
    if (!$window.HasExited) { throw "[$case] the old UI survived" }
    Assert-NewVersionRunningAndClean -Context $case -ExpectedVersion $NewVersion -ExpectedHashes $expectedHashes -PreviousPid $old[0].Id
    Invoke-UninstallAndVerify -Context $case
    if (Test-Path -LiteralPath $AppDir) { throw "[$case] install folder survived uninstall" }
    Reset-UserState
}

function Invoke-CustomFolder {
    # Installed once with /DIR. No later Setup gets that switch.
    $case = 'custom-folder'
    $usual = $AppDir
    $custom = Join-Path $env:LOCALAPPDATA 'Programs\Facet elsewhere'
    # The helpers this function calls read these names.
    $AppDir = $custom
    $script:LastAppDir = $AppDir
    Write-Host "== $case from 0.9.0"
    Reset-UserState
    Assert-Removed "$case-before"
    if ((Test-Path -LiteralPath $usual) -or (Test-Path -LiteralPath $custom)) { throw "[$case] bad starting folders" }
    Write-TestSettings
    Invoke-Program -File $oldInstallers['0.9.0'] -Arguments ($script:FreshInstallSwitches + @("/DIR=$custom"))
    $running = @(Wait-Applied)
    if ($running.Count -ne 1 -or (Get-InstalledDisplayVersion) -ne '0.9.0' -or (Test-Path -LiteralPath $usual)) {
        throw "[$case] bad starting install"
    }
    # The app's own update, then a Setup opened by hand.
    foreach ($switches in $script:UpdaterSetupSwitches, $script:ManualSetupSwitches) {
        Clear-PreviousRun
        Invoke-Program -File $NewSetup -Arguments $switches
        if (Test-Path -LiteralPath $usual) { throw "[$case] Setup made a second copy in $usual" }
        Assert-NewVersionRunningAndClean -Context $case -ExpectedVersion $NewVersion -ExpectedHashes $expectedHashes -PreviousPid $running[0].Id
        $running = @(Get-CoreProcesses)
        $apps = Get-ItemProperty -LiteralPath $UninstallKeyPath
        $uninstall = '"' + (Join-Path $AppDir 'unins000.exe') + '"'
        if ($apps.UninstallString -ne $uninstall -or $apps.QuietUninstallString -ne "$uninstall /SILENT") {
            throw "[$case] unexpected Apps uninstall commands"
        }
        if ($apps.'Inno Setup: App Path' -ne $AppDir -or $apps.InstallLocation -ne "$AppDir\") {
            throw "[$case] Apps points to '$($apps.'Inno Setup: App Path')' and '$($apps.InstallLocation)'"
        }
        $link = (New-Object -ComObject WScript.Shell).CreateShortcut(
            (Join-Path ([Environment]::GetFolderPath('Programs')) 'Facet.lnk'))
        if ($link.TargetPath -ne (Join-Path $AppDir 'facet-ui.exe') -or $link.Arguments -ne 'home') {
            throw "[$case] the Start menu opens '$($link.TargetPath)' $($link.Arguments)"
        }
    }
    Invoke-UninstallAndVerify -Context $case -Registered
    if (Test-Path -LiteralPath $AppDir) { throw "[$case] install folder survived uninstall" }
    Reset-UserState
}

function Invoke-LegacyLock {
    $case = 'locked-legacy-license'
    $script:LastAppDir = $AppDir
    Write-Host "== $case from 0.6.1"
    # Local to this case. This release has no in-app updater.
    $Releases = @(@{
        Version = '0.6.1'
        Url = 'https://github.com/candygoogy/facet/releases/download/v0.6.1/facet-setup-0.6.1.exe'
        Sha256 = 'ef40e14cd06b13a31e4a41f1ae2f19143742bfa9a0b3739b33aec5b5b3c5262c'
    })
    $older = Get-OldInstallers -CacheDir (Join-Path $WorkDir 'downloads')
    Reset-UserState
    Assert-Removed "$case-before"
    Write-TestSettings
    Invoke-Program -File $older['0.6.1'] -Arguments $script:FreshInstallSwitches
    $old = @(Wait-Applied)
    if ($old.Count -ne 1 -or (Get-InstalledDisplayVersion) -ne '0.6.1') { throw 'Bad legacy installation' }
    $exe = Join-Path $AppDir 'facet.exe'
    Invoke-Program -File $exe -Arguments @('quit') -Seconds 15
    Wait-CoreStopped
    Clear-PreviousRun
    $names = @($script:ExpectedInstalledFiles | Where-Object { $_ -notin 'facet-update.exe','text-find.onnx','text-read.onnx' })
    $original = @{}
    foreach ($name in $names) { $original[$name] = (Get-FileHash -LiteralPath (Join-Path $AppDir $name)).Hash }
    $log = Join-Path $WorkDir "$case.log"
    $reader = [IO.File]::Open((Join-Path $AppDir 'LICENSE-APACHE'), 'Open', 'Read', 'Read')
    try {
        $script:UnsafeToStart = $true
        $result = Invoke-ProgramResult -File $NewSetup -Arguments ($script:ManualSetupSwitches + @("/LOG=$log"))
        if ($result.TimedOut -or !$result.ExitCode -or
            !(Select-String -LiteralPath $log -SimpleMatch 'LICENSE-APACHE: File in use.' -Quiet)) {
            throw 'Legacy update did not stop at the held licence'
        }
        $actual = @(Get-ChildItem -LiteralPath $AppDir -Force | Select-Object -ExpandProperty Name)
        if ((Compare-Object $names $actual) -or (Get-InstalledDisplayVersion) -ne '0.6.1') {
            throw 'The old installation or its registration changed'
        }
        foreach ($name in $names) {
            if ((Get-FileHash -LiteralPath (Join-Path $AppDir $name)).Hash -ne $original[$name]) {
                throw "Changed old file $name"
            }
        }
        $script:UnsafeToStart = $false
        [void][FacetUpdateTokenHelper]::RunLua($exe, (Format-CommandLine -FilePath $exe), $AppDir, 0)
        $running = @(Wait-Applied -ExcludePid $old[0].Id)
        if ($running.Count -ne 1) { throw 'Legacy Core could not start with the licence held' }
        Set-TestScreenclip "$case-original" $true
        Assert-SettingsPreserved -Context $case
    }
    finally { $reader.Dispose() }
    Clear-PreviousRun
    Invoke-Program -File $NewSetup -Arguments $script:ManualSetupSwitches
    Assert-NewVersionRunningAndClean -Context $case -ExpectedVersion $NewVersion -ExpectedHashes $expectedHashes -PreviousPid $running[0].Id
    Invoke-UninstallAndVerify -Context $case
    if (Test-Path -LiteralPath $AppDir) { throw 'Legacy update left an install folder after uninstall' }
    Reset-UserState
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

if ((Test-Path -LiteralPath $UninstallKeyPath) -or $null -ne (Get-RunCommand)) {
    throw 'Expected no prior Facet installation'
}
if (!$SkipTokenDrop) { Wait-StartupCheck $StartupCheckPath }
Save-Snapshot before
$oldInstallers = Get-OldInstallers -CacheDir (Join-Path $WorkDir 'downloads')
$facetExe = Join-Path $AppDir 'facet.exe'

if ($FaultTrials) {
    if ([version]$NewVersion -le [version]'0.9.0') { throw 'Fault trials need a newer candidate' }
    $interrupt = New-InterruptedSetup
    # Every fault case once. Parts take them in turn, so each case lands in exactly one part
    # whatever their number. The order puts the slow cases in different parts.
    $faultCases = @(
        @{ Run = 'Invoke-UpdateFault'; With = @{ Case = 'first'; Lock = 'facet.exe' } }
        @{ Run = 'Invoke-UpdateFault'; With = @{ Case = 'running-ui'; Lock = 'facet-ui.exe' } }
        @{ Run = 'Invoke-UpdateFault'; With = @{ Case = 'released-control'; From = '0.8.0'; Candidate = $oldInstallers['0.9.0']; Lock = 'facet-ui.exe' } }
        @{ Run = 'Invoke-UpdateFault'; With = @{ Case = 'kill-stage'; Candidate = $interrupt } }
        @{ Run = 'Invoke-UpdateFault'; With = @{ Case = 'damage'; Candidate = $interrupt; Missing = 'facet-update.exe', 'text-read.onnx' } }
        @{ Run = 'Invoke-CustomFolder'; With = @{} }
        @{ Run = 'Invoke-ManualWindow'; With = @{ Page = 'home' } }
        @{ Run = 'Invoke-ManualWindow'; With = @{ Page = 'settings' } }
        @{ Run = 'Invoke-UpdateFault'; With = @{ Case = 'kill-twice'; Candidate = $interrupt } }
        @{ Run = 'Invoke-UpdateFault'; With = @{ Case = 'kill-late'; Candidate = $interrupt } }
        @{ Run = 'Invoke-UpdateFault'; With = @{ Case = 'kill-swap'; Candidate = $interrupt } }
        @{ Run = 'Invoke-UpdateFault'; With = @{ Case = 'middle'; Lock = 'text-find.onnx' } }
        @{ Run = 'Invoke-ManualWindow'; With = @{ Page = 'home'; WithoutCore = $true } }
        @{ Run = 'Invoke-UpdateFault'; With = @{ Case = 'disk-full' } }
        @{ Run = 'Invoke-UpdateFault'; With = @{ Case = 'last'; Lock = 'LICENSE-APACHE' } }
        @{ Run = 'Invoke-UpdateFault'; With = @{ Case = 'locked-log'; Lock = 'unins000.dat' } }
        @{ Run = 'Invoke-LegacyLock'; With = @{} }
        @{ Run = 'Invoke-AdminInstall'; With = @{ Upgrade = $true } }
        @{ Run = 'Invoke-AdminInstall'; With = @{} }
        @{ Run = 'Invoke-UpdateFault'; With = @{ Case = 'uninstall-interrupted'; From = $NewVersion; Candidate = $interrupt } }
        foreach ($name in $script:HashedPayloadFiles) {
            @{ Run = 'Invoke-UpdateFault'; With = @{ Case = "damage-$name"; Candidate = $interrupt; Missing = $name } }
        }
    )
    $ran = 0
    for ($i = $FaultPart; $i -lt $faultCases.Count; $i += $FaultParts) {
        $with = $faultCases[$i].With
        & $faultCases[$i].Run @with
        $ran++
    }
    if (!$ran) { throw "Part $FaultPart of $FaultParts has no fault case" }
    if ((Get-FileHash -LiteralPath $NewSetup -Algorithm SHA256).Hash -ne $newSetupHash) {
        throw 'Test candidate changed during the fault trials'
    }
    Write-Host "Installer fault tests passed ($ran of $($faultCases.Count))."
    return
}

# 1. Live update with Facet running from each released version (0.7.0, 0.8.0, 0.9.0).
foreach ($rel in $Releases) {
    $oldVer = [string]$rel.Version
    $ctx = "live-$oldVer"
    Write-Host "== Update test: $oldVer -> $NewVersion (Facet running)"
    Reset-UserState
    Assert-Removed "$ctx-before"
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
        Clear-PreviousRun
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
        Clear-PreviousRun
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
Assert-Removed "$closedCtx-before"
Write-TestSettings

Invoke-Program -File $oldInstallers[$closedOldVer] -Arguments $script:FreshInstallSwitches -Seconds 60
[void](Wait-Applied -Seconds 30)
Invoke-Program -File $facetExe -Arguments @('quit') -Seconds 15
Wait-CoreStopped -Seconds 15

# /RELAUNCH requires a live Core for `facet-update.exe prepare`; a closed-Facet update uses
# the manual silent switches without /RELAUNCH.
Clear-PreviousRun
Invoke-Program -File $NewSetup -Arguments $script:ManualSetupSwitches -Seconds 60
Assert-NewVersionRunningAndClean -Context $closedCtx -ExpectedVersion $NewVersion -ExpectedHashes $expectedHashes
Invoke-UninstallAndVerify -Context $closedCtx
Reset-UserState

# 3. Interrupted update: facet.exe held open by another process.
$lockOldVer = if ($oldInstallers.ContainsKey('0.8.0')) { '0.8.0' } else { [string]$Releases[0].Version }
$lockCtx = "interrupted-$lockOldVer"
Write-Host "== Update test: $lockOldVer -> $NewVersion (interrupted: facet.exe held open)"
Reset-UserState
Assert-Removed "$lockCtx-before"
Write-TestSettings

Invoke-Program -File $oldInstallers[$lockOldVer] -Arguments $script:FreshInstallSwitches -Seconds 60
$beforeLock = @(Wait-Applied -Seconds 30)
if ($beforeLock.Count -ne 1) { throw "[$lockCtx] expected one Core before the lock" }
Clear-PreviousRun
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
    $interruptedRes = Invoke-ProgramResult -File $NewSetup -Arguments $lockSwitches -Seconds 45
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
Set-TestScreenclip $lockCtx $true
Assert-SettingsPreserved -Context "$lockCtx (after interrupted update)"
Invoke-UninstallAndVerify -Context $lockCtx
Reset-UserState

if ((Get-FileHash -LiteralPath $NewSetup -Algorithm SHA256).Hash.ToLowerInvariant() -ne $newSetupHash) {
    throw 'New Setup executable changed during the update tests'
}
Write-Host "All update tests passed ($($Releases.Count) live + 1 closed + 1 interrupted)."
