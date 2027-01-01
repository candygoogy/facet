# Shared by the clean install and update tests. xtask snapshots include the
# registry type and escape the terminating NUL, quotes and backslashes.
function Save-Snapshot([string]$Name) {
    $out = Join-Path $WorkDir "reg-$Name.txt"
    & $Xtask regsnap $out | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "regsnap $Name failed ($LASTEXITCODE)" }
    if (!(Get-Item -LiteralPath $out).Length) { throw "Empty snapshot $Name" }
}

function Test-Restored([string]$CurrentName) {
    $BaselineName = 'before'
    $base = Join-Path $WorkDir "reg-$BaselineName.txt"
    $current = Join-Path $WorkDir "reg-$CurrentName.txt"
    # xtask returns 1 for both a difference and an I/O error. Only complete
    # minus/plus pairs and the corresponding summary establish a difference.
    $lines = @(& $Xtask regdiff $base $current 2>&1 | ForEach-Object { "$_" })
    $code = $LASTEXITCODE
    if ($code -eq 0 -and $lines.Count -eq 1 -and $lines[0] -ceq 'regdiff: no differences') { return $true }
    $lines | Out-Host
    $pairs = @($lines -cmatch '^[-+] HKCU\\.+ = ')
    $count = $pairs.Count
    if ($code -ne 1 -or !$count -or $count % 2 -or $lines.Count -ne $count + 1 -or
        $lines -cnotcontains "xtask: $count differing line(s)") {
        throw "regdiff $BaselineName -> $CurrentName failed ($code)"
    }
    for ($i = 0; $i -lt $count; $i += 2) {
        $key = ($pairs[$i] -split ' = ', 2)[0]
        if (!$key.StartsWith('- ') -or !$pairs[$i+1].StartsWith('+ ' + $key.Substring(2) + ' = ')) {
            throw "Malformed regdiff pair for $CurrentName"
        }
    }
    return $false
}

function Get-RegistrationMismatch([string[]]$Lines, [string]$Exe, [bool]$Screenclip) {
    $path = $Exe.Replace('\', '\\')
    $command = 'sz:\"' + $path + '\"'
    $software = 'HKCU\Software'
    $class = "$software\Classes\Facet.screenclip"
    $caps = "$software\Facet\Capabilities"
    $server = "$software\Classes\CLSID\{03240D39-C68C-440E-973A-E2E941704E6B}\LocalServer32"
    $expected = @{
        "$software\Microsoft\Windows\CurrentVersion\Run\Facet" = "$command\0"
        "$server\(default)" = "$command -ToastActivated\0"
        'HKCU\Control Panel\Keyboard\PrintScreenKeyForSnippingEnabled' = 'dword:0'
    }
    $links = @{
        "$class\(default)" = 'sz:URL:Facet screen clip\0'
        "$class\URL Protocol" = 'sz:\0'
        "$class\shell\open\command\(default)" = $command + ' --uri \"%1\"\0'
        "$caps\ApplicationName" = 'sz:Facet\0'
        "$caps\ApplicationDescription" = 'sz:Screenshots and screen recordings\0'
        "$caps\URLAssociations\ms-screenclip" = 'sz:Facet.screenclip\0'
        "$software\RegisteredApplications\Facet" = 'sz:Software\\Facet\\Capabilities\0'
    }
    foreach ($key in $links.Keys) {
        $expected[$key] = if ($Screenclip) { $links[$key] } else { '<absent>' }
    }
    foreach ($key in $expected.Keys) {
        $line = "$key = $($expected[$key])"
        if ($Lines -cnotcontains $line) { return $line }
    }
}

function Wait-Registration([string]$Name, [string]$Exe, [bool]$Screenclip, [int]$Seconds = 15) {
    $deadline = (Get-Date).AddSeconds($Seconds)
    do {
        Save-Snapshot $Name
        $lines = Get-Content -LiteralPath (Join-Path $WorkDir "reg-$Name.txt") -Encoding utf8
        $missing = Get-RegistrationMismatch $lines $Exe $Screenclip
        if (!$missing) { return }
        Start-Sleep -Milliseconds 100
    } while ((Get-Date) -lt $deadline)
    throw "[$Name] expected Windows registration: $missing"
}

function Assert-Removed([string]$Name) {
    if (Test-Path -LiteralPath $UninstallKeyPath) { throw "[$Name] Apps entry still present" }
    Save-Snapshot $Name
    if (!(Test-Restored $Name)) { throw "[$Name] Windows settings differ from before the first install" }
}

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

$StartupCheckPath = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\RunNotification'

# Five minutes after sign-in Windows (sihost.exe) checks the startup programs, once. It makes an
# empty Run key if there is none and lists what it found under RunNotification. Runners reach the
# tests just before that. Waiting for it before the first snapshot and removing its empty key
# leaves only Facet to make one.
function Wait-StartupCheck([string]$DonePath, [int]$Seconds = 360) {
    $deadline = (Get-Date).AddSeconds($Seconds)
    while (!(Test-Path -LiteralPath $DonePath)) {
        if ((Get-Date) -ge $deadline) { throw "Windows did not check the startup programs within $Seconds s" }
        Start-Sleep -Milliseconds 250
    }
    # The whole check takes a few milliseconds.
    Start-Sleep -Seconds 1
    if (!(Test-Path -LiteralPath $RunKeyPath)) { return }
    if ($SkipTokenDrop) {
        $entries = (Get-Content -LiteralPath $RunKeyPath -Raw | ConvertFrom-Json -AsHashtable).Count
    } else {
        if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
            throw 'Removing the empty Run key requires a disposable GitHub runner'
        }
        $key = Get-Item -LiteralPath $RunKeyPath
        $entries = $key.ValueCount + $key.SubKeyCount
    }
    if (!$entries) { Remove-Item -LiteralPath $RunKeyPath }
}

function Get-RunCommand {
    if ($SkipTokenDrop) {
        if (!(Test-Path -LiteralPath $RunKeyPath)) { return }
        $values = Get-Content -LiteralPath $RunKeyPath -Raw | ConvertFrom-Json -AsHashtable
        return $values['Facet']
    }
    $run = Get-ItemProperty -LiteralPath $RunKeyPath -ErrorAction SilentlyContinue
    if ($run -and $run.PSObject.Properties['Facet']) { return $run.Facet }
}

# The old and new sign-in commands are identical. In the disposable profile
# remove just our verified value so only a fresh write can satisfy Wait-Applied.
function Clear-PreviousRun {
    $expected = '"' + (Join-Path $AppDir 'facet.exe') + '"'
    if ((Get-RunCommand) -ne $expected) { throw 'Unexpected previous Run\Facet' }
    if ($SkipTokenDrop) {
        $values = Get-Content -LiteralPath $RunKeyPath -Raw | ConvertFrom-Json -AsHashtable
        [void]$values.Remove('Facet')
        $values | ConvertTo-Json | Set-Content -LiteralPath $RunKeyPath
    } else {
        if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
            throw 'Clearing the sign-in entry requires a disposable GitHub runner'
        }
        Remove-ItemProperty -LiteralPath $RunKeyPath -Name Facet
    }
    if ($null -ne (Get-RunCommand)) { throw 'Stale Run\Facet before restart' }
}

function Wait-Applied {
    param(
        [int]$Seconds = 30,
        [int]$ExcludePid = 0
    )
    $facetExe = Join-Path $AppDir 'facet.exe'
    $deadline = (Get-Date).AddSeconds($Seconds)
    while ((Get-Date) -lt $deadline) {
        $command = Get-RunCommand
        $procs = @(Get-CoreProcesses | Where-Object { $ExcludePid -le 0 -or $_.Id -ne $ExcludePid })
        if ($procs.Count -gt 0 -and ($command -eq "`"$facetExe`"")) {
            return $procs
        }
        Start-Sleep -Milliseconds 50
    }
    Get-ChildItem (Join-Path $DataDir 'logs') -ErrorAction SilentlyContinue |
        ForEach-Object { Get-Content -LiteralPath $_.FullName -Tail 40 } | Out-Host
    throw "Core did not start and apply its settings within $Seconds s"
}

function Assert-SettingsPreserved {
    param([Parameter(Mandatory = $true)][string]$Context)
    if (-not (Test-Path -LiteralPath $SettingsPath -PathType Leaf)) {
        throw "[$Context] settings file missing at $SettingsPath"
    }
    $output = $script:SettingsContent | python -I -B (Join-Path $PSScriptRoot 'update-settings.py') $SettingsPath $script:ScreenclipOn 2>&1
    if ($LASTEXITCODE) { throw "[$Context] settings did not survive: $output" }
}
