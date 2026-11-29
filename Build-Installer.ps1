#Requires -Version 5.1
[CmdletBinding()]
param(
    [string]$CompilerPath = 'ISCC.exe',
    [string]$BuildCachePath = 'target\installer-build',
    [string]$OutputPath,
    [switch]$BuildQa,
    [switch]$Offline
)

$ErrorActionPreference = 'Stop'
Set-Location -LiteralPath $PSScriptRoot
$cargo = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'Cargo.toml') -Raw
if ($cargo -notmatch '(?m)^version\s*=\s*"([0-9]+\.[0-9]+\.[0-9]+)"\s*$') {
    throw 'Could not determine the installer version from Cargo.toml.'
}
$version = $Matches[1]
$compiler = (Get-Command $CompilerPath -CommandType Application -ErrorAction Stop).Source

function Get-BuildPath([string]$Path) {
    if (![IO.Path]::IsPathRooted($Path)) { $Path = Join-Path $PSScriptRoot $Path }
    [IO.Path]::GetFullPath($Path)
}

function Assert-X64([string]$Path) {
    $stream = [IO.File]::OpenRead($Path)
    $reader = [IO.BinaryReader]::new($stream)
    try {
        if ($reader.ReadUInt16() -ne 0x5A4D) { throw "Invalid DOS header in $Path" }
        $stream.Position = 0x3C
        $offset = $reader.ReadInt32()
        if ($offset -lt 64 -or $offset -gt $stream.Length - 26) { throw "Invalid PE offset in $Path" }
        $stream.Position = $offset
        if ($reader.ReadUInt32() -ne 0x4550 -or $reader.ReadUInt16() -ne 0x8664) {
            throw "The executable is not AMD64: $Path"
        }
        $stream.Position = $offset + 24
        if ($reader.ReadUInt16() -ne 0x20B) { throw "The executable is not PE32+: $Path" }
    } finally {
        $reader.Dispose()
    }
}

$targetDir = Get-BuildPath $BuildCachePath
$cargoArgs = @('build', '--release', '--locked', '--no-default-features',
    '--target', 'x86_64-pc-windows-msvc', '--target-dir', $targetDir)
if ($Offline) { $cargoArgs += '--offline' }
$previousFlags = $env:RUSTFLAGS
$previousEncodedFlags = $env:CARGO_ENCODED_RUSTFLAGS
try {
    $cargoHome = $env:CARGO_HOME
    if (!$cargoHome) { $cargoHome = Join-Path ([Environment]::GetFolderPath('UserProfile')) '.cargo' }
    $flags = @('-C', 'target-feature=+crt-static',
        '--remap-path-prefix', "$PSScriptRoot=/src/XiaoXinFanControl",
        '--remap-path-prefix', "$cargoHome=/cargo",
        '--remap-path-prefix', "$targetDir=/build/XiaoXinFanControl")
    $env:RUSTFLAGS = $null
    $env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1F
    & cargo @cargoArgs --bin xiaoxin-fan --features gui
    if ($LASTEXITCODE) { throw "Panel build failed ($LASTEXITCODE)." }
    & cargo @cargoArgs --bin xiaoxin-fan-daemon
    if ($LASTEXITCODE) { throw "Background build failed ($LASTEXITCODE)." }
} finally {
    $env:RUSTFLAGS = $previousFlags
    $env:CARGO_ENCODED_RUSTFLAGS = $previousEncodedFlags
}
$app = Resolve-Path -LiteralPath (Join-Path $targetDir 'x86_64-pc-windows-msvc\release\xiaoxin-fan.exe')
$daemon = Resolve-Path -LiteralPath (Join-Path $targetDir 'x86_64-pc-windows-msvc\release\xiaoxin-fan-daemon.exe')
Assert-X64 $app.Path
Assert-X64 $daemon.Path
$script = Join-Path $PSScriptRoot 'installer\XiaoXinFanControl.iss'
$argsList = @("/DPackageVersion=$version", "/DPayloadPath=$($app.Path)", "/DDaemonPayloadPath=$($daemon.Path)")
if ($BuildQa) {
    if (!$OutputPath) { $OutputPath = 'target\installer-qa' }
    $argsList += '/DSetupQA'
    $file = 'XiaoXinFanControl-Setup-QA-x64.exe'
} else {
    if (!$OutputPath) { $OutputPath = 'dist' }
    $file = "XiaoXinFanControl-Setup-$version-x64.exe"
}
$output = Get-BuildPath $OutputPath
$argsList += "/O$output"
& $compiler @argsList $script
if ($LASTEXITCODE) { throw "Inno Setup compilation failed ($LASTEXITCODE)." }
$package = Join-Path $output $file
Assert-X64 $package
Get-FileHash -LiteralPath $package -Algorithm SHA256
