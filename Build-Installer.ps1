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

function Assert-Pe([string]$Path, [uint16]$Machine, [uint16]$Magic) {
    $stream = [IO.File]::OpenRead($Path)
    $reader = [IO.BinaryReader]::new($stream)
    try {
        if ($reader.ReadUInt16() -ne 0x5A4D) { throw "Invalid DOS header in $Path" }
        $stream.Position = 0x3C
        $offset = $reader.ReadInt32()
        if ($offset -lt 64 -or $offset -gt $stream.Length - 26) { throw "Invalid PE offset in $Path" }
        $stream.Position = $offset
        if ($reader.ReadUInt32() -ne 0x4550 -or $reader.ReadUInt16() -ne $Machine) {
            throw "Unexpected PE machine type: $Path"
        }
        $stream.Position = $offset + 24
        if ($reader.ReadUInt16() -ne $Magic) { throw "Unexpected PE optional header: $Path" }
    } finally {
        $reader.Dispose()
    }
}

function Assert-ArtifactClean([string]$Path, [string[]]$PrivateValues) {
    $bytes = [IO.File]::ReadAllBytes($Path)
    $latin1 = [Text.Encoding]::GetEncoding(28591)
    $rawText = $latin1.GetString($bytes)
    $strippedText = $rawText.Replace([string][char]0, '')

    $encodings = [Collections.Generic.List[Text.Encoding]]::new()
    $encodings.Add([Text.Encoding]::UTF8)
    $encodings.Add([Text.Encoding]::Unicode)
    try { $encodings.Add([Text.Encoding]::GetEncoding(54936)) } catch {}

    foreach ($value in $PrivateValues) {
        if ([string]::IsNullOrWhiteSpace($value)) { continue }
        foreach ($encoding in $encodings) {
            $needle = $latin1.GetString($encoding.GetBytes($value))
            if ($rawText.IndexOf($needle, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
                throw "Privacy gate blocked ${Path}: matched local path or user marker ($($encoding.WebName))."
            }
        }
    }

    $secretPattern = 'gh[pousr]_[A-Za-z0-9]{32,}|github_pat_[A-Za-z0-9_]{30,}|-----BEGIN (?:RSA |EC |DSA |OPENSSH )?PRIVATE KEY-----|(?mi:oauth_token\s*:\s*[^\s#]{16,})'
    if ([regex]::IsMatch($rawText, $secretPattern) -or [regex]::IsMatch($strippedText, $secretPattern)) {
        throw "Privacy gate blocked ${Path}: matched credential or private key pattern."
    }
}

function New-PawnIOSourceBundle([string]$Stage, [string]$Source) {
    $tar = (Get-Command 'tar.exe' -CommandType Application -ErrorAction Stop).Source
    foreach ($version in @('0.2.9', '0.2.11')) {
        $zip = Join-Path $source "PawnIO.Modules-$version-source.zip"
        & $tar -xf $zip -C $Stage
        if ($LASTEXITCODE) { throw "Could not unpack $zip" }
    }
    $files = @(Get-ChildItem -LiteralPath $Stage -File -Recurse -Force | ForEach-Object {
        $_.FullName.Substring($Stage.Length + 1).Replace('\', '/')
    } | Sort-Object { ($_ -split '/', 2)[1] }, { $_ })
    $list = Join-Path $Stage 'archive-files.txt'
    [IO.File]::WriteAllLines($list, [string[]]$files, [Text.UTF8Encoding]::new($false))
    $archive = Join-Path $Stage 'PawnIO.Modules-source.tar.xz'
    & $tar -cJf $archive --format ustar -C $Stage -T $list
    if ($LASTEXITCODE) { throw 'Could not create the PawnIO source bundle.' }
    $archive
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
Assert-Pe $app.Path 0x8664 0x20B
Assert-Pe $daemon.Path 0x8664 0x20B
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
$cache = (Get-Item -LiteralPath $targetDir).FullName
$stage = Join-Path $cache ('pawnio-source-' + [Guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Path $stage
try {
    $bundle = New-PawnIOSourceBundle $stage (Join-Path $PSScriptRoot 'third-party\pawnio')
    $argsList += "/DPawnIOSourcePath=$bundle"
    & $compiler @argsList $script
    if ($LASTEXITCODE) { throw "Inno Setup compilation failed ($LASTEXITCODE)." }
} finally {
    $dir = Get-Item -LiteralPath $stage
    if ($dir.FullName -eq $stage -and $dir.Parent.FullName -eq $cache -and
        !($dir.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        Remove-Item -LiteralPath $stage -Recurse -Force
    }
}
$package = Join-Path $output $file
Assert-Pe $package 0x8664 0x20B

$userProfile = [Environment]::GetFolderPath('UserProfile')
$privateValues = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
foreach ($rawPath in @($PSScriptRoot, $userProfile, $targetDir, $cargoHome)) {
    if (![string]::IsNullOrWhiteSpace($rawPath)) {
        $null = $privateValues.Add($rawPath)
        $null = $privateValues.Add($rawPath.Replace('\', '/'))
    }
}
if (![string]::IsNullOrWhiteSpace($env:USERNAME)) {
    $null = $privateValues.Add("\Users\$($env:USERNAME)")
    $null = $privateValues.Add("/Users/$($env:USERNAME)")
    $null = $privateValues.Add("\$($env:USERNAME)\")
    $null = $privateValues.Add("/$($env:USERNAME)/")
    if ($env:USERNAME.Length -ge 6) {
        $null = $privateValues.Add($env:USERNAME)
    }
}
$privateList = [string[]]$privateValues
foreach ($artifact in @($app.Path, $daemon.Path, $package)) {
    Assert-ArtifactClean $artifact $privateList
}

Get-FileHash -LiteralPath $package -Algorithm SHA256
