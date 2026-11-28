[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$Version
)

$ErrorActionPreference = 'Stop'

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$targetExe = Join-Path $repoRoot 'target\x86_64-pc-windows-msvc\release\tdrive.exe'
$targetGuiExe = Join-Path $repoRoot 'target\x86_64-pc-windows-msvc\release\tdrive-gui.exe'
foreach ($builtExe in @($targetExe, $targetGuiExe)) {
    if (-not (Test-Path -LiteralPath $builtExe)) {
        throw "Built executable not found: $builtExe"
    }
}

$installerBin = Join-Path $repoRoot 'windows\installer\target\release'
$packerExe = Join-Path $installerBin 'tdrive-packer.exe'
$setupStubExe = Join-Path $installerBin 'tdrive-setup.exe'
foreach ($tool in @($packerExe, $setupStubExe)) {
    if (-not (Test-Path -LiteralPath $tool)) {
        throw "Installer tool not found: $tool (run cargo build --release --manifest-path windows/installer/Cargo.toml)"
    }
}

$stage = Join-Path $repoRoot 'dist\windows-packaging'
$payload = Join-Path $stage 'payload'
New-Item -ItemType Directory -Force -Path $payload | Out-Null
Copy-Item -LiteralPath $targetExe -Destination (Join-Path $payload 'tdrive.exe') -Force
Copy-Item -LiteralPath $targetGuiExe -Destination (Join-Path $payload 'tdrive-gui.exe') -Force
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'tdrive.ico') -Destination (Join-Path $stage 'tdrive.ico') -Force

# 1. Single-file portable .exe
$portablePath = Join-Path $repoRoot "tdrive-windows-x86_64-portable-$Version.exe"
Copy-Item -LiteralPath $targetGuiExe -Destination $portablePath -Force

# 2. WiX v4 .msi installer
$wxsTemplate = Join-Path $PSScriptRoot 'tdrive.wxs'
$wxsPath = Join-Path $stage 'tdrive.wxs'
$wxsContent = (Get-Content -LiteralPath $wxsTemplate -Raw).Replace('@VERSION@', $Version)
[System.IO.File]::WriteAllText($wxsPath, $wxsContent)

$wix = Join-Path $env:USERPROFILE '.dotnet\tools\wix.exe'
if (-not (Test-Path -LiteralPath $wix)) {
    $wixCommand = Get-Command wix.exe -ErrorAction SilentlyContinue
    if ($null -eq $wixCommand) {
        throw 'wix.exe not found; install it with: dotnet tool install --global wix --version 4.0.6'
    }
    $wix = $wixCommand.Source
}

$msiPath = Join-Path $repoRoot "tdrive-windows-x86_64-$Version.msi"
$env:DOTNET_ROLL_FORWARD = 'Major'
& $wix build -arch x64 -pdbtype none -b $stage -o $msiPath $wxsPath
if ($LASTEXITCODE -ne 0) {
    throw "wix build failed with exit code $LASTEXITCODE"
}

# 3. Modern Windows 11 setup .exe installer
$manifestPath = Join-Path $stage 'setup-manifest.json'
$manifestObj = @{
    app_name         = 'TDrive'
    version          = $Version
    install_dir_name = 'TDrive'
    entry_exe        = 'tdrive-gui.exe'
    shortcut_name    = 'TDrive'
    uninstall_key    = 'TDrive'
}
[System.IO.File]::WriteAllText($manifestPath, ($manifestObj | ConvertTo-Json -Depth 4))

$setupPath = Join-Path $repoRoot "tdrive-windows-x86_64-setup-$Version.exe"
& $packerExe --stub $setupStubExe --source $payload --out $setupPath --manifest $manifestPath
if ($LASTEXITCODE -ne 0) {
    throw "tdrive-packer failed with exit code $LASTEXITCODE"
}

foreach ($artifact in @($portablePath, $msiPath, $setupPath)) {
    if (-not (Test-Path -LiteralPath $artifact)) {
        throw "Expected artifact was not created: $artifact"
    }
    $item = Get-Item -LiteralPath $artifact
    Write-Output ("created {0} ({1:N1} MiB)" -f $item.FullName, ($item.Length / 1MB))
}
