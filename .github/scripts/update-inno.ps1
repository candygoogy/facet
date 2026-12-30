# Use the same verified portable compiler on each disposable packaging runner.
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
    throw 'Expected a disposable GitHub runner'
}
$ProgressPreference = 'SilentlyContinue'
$url = 'https://github.com/jrsoftware/issrc/releases/download/is-6_7_4/innosetup-6.7.4.exe'
$expected = 'a549929319f9120716677c685535ca4671e4b937b5fdc87e2585f32d8eb30e8c'
$download = Join-Path $env:RUNNER_TEMP 'innosetup-6.7.4.exe'
$inno = Join-Path $env:RUNNER_TEMP 'inno'
Invoke-WebRequest -Uri $url -OutFile $download -TimeoutSec 120
if ((Get-FileHash -LiteralPath $download -Algorithm SHA256).Hash -ne $expected) {
  throw 'Inno Setup 6.7.4 download failed SHA-256 verification'
}
$options = '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/CURRENTUSER', '/PORTABLE=1', "/DIR=`"$inno`""
$install = Start-Process -FilePath $download -ArgumentList $options -WindowStyle Hidden -Wait -PassThru
if ($install.ExitCode -ne 0) { throw "Inno Setup failed ($($install.ExitCode))" }
