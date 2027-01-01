# File-only fixtures. Run the real xtask comparator, never regsnap or Setup.
param([Parameter(Mandatory)][string]$Xtask, [Parameter(Mandatory)][string]$WorkDir)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'update-state.ps1')
New-Item -ItemType Directory -Path $WorkDir | Out-Null
$SkipTokenDrop = $true
$AppDir = Join-Path $WorkDir 'Facet'
$DataDir = $WorkDir
$RunKeyPath = Join-Path $WorkDir 'run.json'
$UninstallKeyPath = Join-Path $WorkDir 'apps.json'
$SettingsPath = Join-Path $WorkDir 'settings.toml'

function Assert-Rejected([scriptblock]$Test, [string]$Reason) {
    try { & $Test }
    catch {
        if (!$_.Exception.Message.Contains($Reason)) { throw }
        Write-Host "Rejected as expected ($Reason)"
        return
    }
    throw "Accepted invalid state ($Reason)"
}

function Get-CoreProcesses { [pscustomobject]@{ Id = 2 } }
$command = '"' + (Join-Path $AppDir 'facet.exe') + '"'
@{Facet = $command; Other = $command} | ConvertTo-Json | Set-Content $RunKeyPath
Clear-PreviousRun
if ((Get-Content $RunKeyPath -Raw | ConvertFrom-Json).Other -ne $command) { throw 'Changed unrelated entry' }
Assert-Rejected { Wait-Applied -Seconds 1 -ExcludePid 1 } 'Core did not start'
@{Facet = $command} | ConvertTo-Json | Set-Content $RunKeyPath
if ((Wait-Applied -Seconds 1 -ExcludePid 1).Id -ne 2) { throw 'Fresh sign-in value rejected' }

# Windows makes its empty Run key late. Only that one goes: a key with a value stays.
$checked = Join-Path $WorkDir 'checked'
Remove-Item -LiteralPath $RunKeyPath
Assert-Rejected { Wait-StartupCheck $checked 1 } 'did not check the startup programs'
$late = Start-ThreadJob {
    Start-Sleep 1
    '{}' | Set-Content $using:RunKeyPath
    New-Item $using:checked | Out-Null
}
Wait-StartupCheck $checked 30
if (Test-Path $RunKeyPath) { throw "Windows' empty Run key is still there" }
Remove-Job $late -Force
'{"Other":"x"}' | Set-Content $RunKeyPath
Wait-StartupCheck $checked 1
if (!(Test-Path $RunKeyPath)) { throw 'Removed a Run key that holds a value' }

$exe = 'V:\Facet\facet.exe'
$on = @'
HKCU\Control Panel\Keyboard\PrintScreenKeyForSnippingEnabled = dword:0
HKCU\Software\Classes\CLSID\{03240D39-C68C-440E-973A-E2E941704E6B}\LocalServer32\(default) = sz:\"V:\\Facet\\facet.exe\" -ToastActivated\0
HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Facet = sz:\"V:\\Facet\\facet.exe\"\0
HKCU\Software\Classes\Facet.screenclip\(default) = sz:URL:Facet screen clip\0
HKCU\Software\Classes\Facet.screenclip\URL Protocol = sz:\0
HKCU\Software\Classes\Facet.screenclip\shell\open\command\(default) = sz:\"V:\\Facet\\facet.exe\" --uri \"%1\"\0
HKCU\Software\Facet\Capabilities\ApplicationDescription = sz:Screenshots and screen recordings\0
HKCU\Software\Facet\Capabilities\ApplicationName = sz:Facet\0
HKCU\Software\Facet\Capabilities\URLAssociations\ms-screenclip = sz:Facet.screenclip\0
HKCU\Software\RegisteredApplications\Facet = sz:Software\\Facet\\Capabilities\0
'@ -split '\r?\n'
$before = $on -replace ' = .*', ' = <absent>'
$off = $on[0..2] + $before[3..9]
if ((Get-RegistrationMismatch $on $exe $true) -or (Get-RegistrationMismatch $off $exe $false)) {
    throw 'Valid registration rejected'
}
foreach ($line in $on) {
    $changed = @($on -cne $line) + ($line -replace ' = .*', ' = sz:wrong\0')
    if ((Get-RegistrationMismatch $changed $exe $true) -cne $line) { throw "Missed wrong value for $line" }
}
function Save-Snapshot([string]$Name) {
    $script:state | Set-Content (Join-Path $WorkDir "reg-$Name.txt")
    if ($script:pending) { $script:state = $on; $script:pending = $false }
}
$script:state = $before
$script:pending = $false
Save-Snapshot before
$script:state = $off
Assert-Rejected { Wait-Registration applied $exe $true 0 } 'expected Windows registration'
$script:pending = $true
Wait-Registration applied $exe $true 2
if ($script:pending -or (Test-Restored applied)) { throw 'Did not observe the delayed change' }
Assert-Rejected { Test-Restored missing } 'regdiff before -> missing failed'
$script:state = $off
Save-Snapshot 'case-before'
Assert-Rejected { Assert-Removed 'case-after' } 'before the first install'
# An empty Run key is as much left behind as a value.
$runKey = 'HKCU\Software\Microsoft\Windows\CurrentVersion\Run'
$script:state = $before + "$runKey = <absent>"
Save-Snapshot before
$script:state = $before + "$runKey = <exists>"
Assert-Rejected { Assert-Removed 'case-after' } 'before the first install'
$script:state = $before
Save-Snapshot before
'{}' | Set-Content $UninstallKeyPath
Assert-Rejected { Assert-Removed 'case-after' } 'Apps entry still present'
Remove-Item -LiteralPath $UninstallKeyPath
Assert-Removed 'case-after'

$script:ScreenclipOn = $false
$SettingsContent.Replace('fps = 30','fps=30 # kept') | Set-Content $SettingsPath
Assert-SettingsPreserved 'valid'
foreach ($line in ($SettingsContent -split '\r?\n' -match ' = ')) {
    $SettingsContent.Replace($line, "# $line") | Set-Content $SettingsPath
    Assert-Rejected { Assert-SettingsPreserved $line } 'settings did not survive'
}
foreach ($bad in '300', '30.0', '"30"') {
    $SettingsContent.Replace('fps = 30', "fps = $bad") | Set-Content $SettingsPath
    Assert-Rejected { Assert-SettingsPreserved "fps $bad" } 'settings did not survive'
}
$SettingsContent.Replace('[recording]', '[elsewhere]') | Set-Content $SettingsPath
Assert-Rejected { Assert-SettingsPreserved 'wrong section' } 'settings did not survive'
$SettingsContent.Replace('# keep my custom update-test comment','label = "# keep my custom update-test comment"') | Set-Content $SettingsPath
Assert-Rejected { Assert-SettingsPreserved 'lost comment' } 'literal update-test comment'
$script:ScreenclipOn = $true
$SettingsContent | Set-Content $SettingsPath
Assert-Rejected { Assert-SettingsPreserved 'stale switch' } 'always_win_shift_s'
$SettingsContent.Replace('always_win_shift_s = false','always_win_shift_s = true') | Set-Content $SettingsPath
Assert-SettingsPreserved 'enabled'
Write-Host 'Update state fixtures passed.'
