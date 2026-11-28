[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$Version
)

$ErrorActionPreference = 'Stop'

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$coreDll = Join-Path $repoRoot 'windows\core\target\release\tdrive_core.dll'
if (-not (Test-Path -LiteralPath $coreDll)) {
    throw "Built tdrive_core.dll not found: $coreDll (run cargo build --release --manifest-path windows/core/Cargo.toml)"
}

$installerBin = Join-Path $repoRoot 'windows\installer\target\release'
$packerExe = Join-Path $installerBin 'tdrive-packer.exe'
$setupStubExe = Join-Path $installerBin 'tdrive-setup.exe'
$portableStubExe = Join-Path $installerBin 'tdrive-portable.exe'
foreach ($tool in @($packerExe, $setupStubExe, $portableStubExe)) {
    if (-not (Test-Path -LiteralPath $tool)) {
        throw "Installer tool not found: $tool (run cargo build --release --manifest-path windows/installer/Cargo.toml)"
    }
}

$stageRoot = Join-Path $repoRoot 'dist\windows-winui-packaging'
$stage = Join-Path $stageRoot 'payload'
if (Test-Path -LiteralPath $stageRoot) {
    Remove-Item -LiteralPath $stageRoot -Recurse -Force
}
New-Item -ItemType Directory -Force -Path $stage | Out-Null

$csproj = Join-Path $repoRoot 'windows\TDrive.WinUI\TDrive.WinUI.csproj'
& dotnet publish $csproj -c Release -p:Platform=x64 "-p:Version=$Version" -o $stage
if ($LASTEXITCODE -ne 0) {
    throw "dotnet publish failed with exit code $LASTEXITCODE"
}

# Prune non-English Windows App SDK satellite locale folders (saves ~15 MiB and avoids
# known Windows Installer ICE03 invalid-LCID errors on gd-gb / mi-NZ / ug-CN .mui files).
Get-ChildItem -LiteralPath $stage -Directory | Where-Object {
    $_.Name -match '^[a-z]{2,3}(-[A-Za-z]{2,4})+$' -and $_.Name -ine 'en-US'
} | Remove-Item -Recurse -Force

Copy-Item -LiteralPath $coreDll -Destination (Join-Path $stage 'tdrive_core.dll') -Force
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'tdrive.ico') -Destination (Join-Path $stageRoot 'tdrive.ico') -Force

$cliExe = Join-Path $repoRoot 'target\x86_64-pc-windows-msvc\release\tdrive.exe'
if (Test-Path -LiteralPath $cliExe) {
    Copy-Item -LiteralPath $cliExe -Destination (Join-Path $stage 'tdrive.exe') -Force
}

$manifestObj = @{
    app_name         = 'TDrive (WinUI 3)'
    version          = $Version
    install_dir_name = 'TDrive WinUI'
    entry_exe        = 'TDrive.WinUI.exe'
    shortcut_name    = 'TDrive (WinUI 3)'
    uninstall_key    = 'TDriveWinUI'
}
$manifestPath = Join-Path $stageRoot 'winui-manifest.json'
[System.IO.File]::WriteAllText($manifestPath, ($manifestObj | ConvertTo-Json -Depth 4))

# 1. Single-file portable .exe
$portablePath = Join-Path $repoRoot "tdrive-windows-x86_64-winui-portable-$Version.exe"
& $packerExe --stub $portableStubExe --source $stage --out $portablePath --manifest $manifestPath
if ($LASTEXITCODE -ne 0) {
    throw "tdrive-packer (portable) failed with exit code $LASTEXITCODE"
}

# 2. Modern Windows 11 setup .exe installer
$setupPath = Join-Path $repoRoot "tdrive-windows-x86_64-winui-setup-$Version.exe"
& $packerExe --stub $setupStubExe --source $stage --out $setupPath --manifest $manifestPath
if ($LASTEXITCODE -ne 0) {
    throw "tdrive-packer (setup) failed with exit code $LASTEXITCODE"
}

# 3. WiX v4 .msi installer (harvesting all published files cleanly)
$wix = Join-Path $env:USERPROFILE '.dotnet\tools\wix.exe'
if (-not (Test-Path -LiteralPath $wix)) {
    $wixCommand = Get-Command wix.exe -ErrorAction SilentlyContinue
    if ($null -eq $wixCommand) {
        throw 'wix.exe not found; install it with: dotnet tool install --global wix --version 4.0.6'
    }
    $wix = $wixCommand.Source
}

function Escape-Xml([string]$s) {
    return [System.Security.SecurityElement]::Escape($s)
}

$sbDirs = New-Object System.Text.StringBuilder
$sbComps = New-Object System.Text.StringBuilder
$sbRefs = New-Object System.Text.StringBuilder
$dirIndex = 0
$fileIndex = 0
$dirIds = @{ '' = 'INSTALLFOLDER' }

$allDirs = Get-ChildItem -LiteralPath $stage -Directory -Recurse | Sort-Object FullName
foreach ($d in $allDirs) {
    $rel = $d.FullName.Substring($stage.Length).TrimStart('\')
    $dirIndex++
    $dirIds[$rel] = "Dir_$dirIndex"
}

function Emit-SubDirs([string]$parentRel, [int]$indent) {
    $pad = ' ' * $indent
    $children = $allDirs | Where-Object {
        $r = $_.FullName.Substring($stage.Length).TrimStart('\')
        $p = Split-Path -Path $r -Parent
        if ($null -eq $p) { $p = '' }
        $p -eq $parentRel
    }
    foreach ($c in $children) {
        $rel = $c.FullName.Substring($stage.Length).TrimStart('\')
        $id = $dirIds[$rel]
        $name = Escape-Xml $c.Name
        [void]$sbDirs.AppendLine("$pad<Directory Id=""$id"" Name=""$name"">")
        Emit-SubDirs $rel ($indent + 2)
        [void]$sbDirs.AppendLine("$pad</Directory>")
    }
}
Emit-SubDirs '' 8

$allFiles = Get-ChildItem -LiteralPath $stage -File -Recurse | Sort-Object FullName
foreach ($f in $allFiles) {
    $rel = $f.FullName.Substring($stage.Length).TrimStart('\')
    $parentRel = Split-Path -Path $rel -Parent
    if ($null -eq $parentRel) { $parentRel = '' }
    $dirId = $dirIds[$parentRel]
    $fileIndex++
    $fileId = if ($rel -ieq 'TDrive.WinUI.exe') { 'TdriveWinUiExe' } else { "WinUiFile_$fileIndex" }
    $compId = if ($rel -ieq 'TDrive.WinUI.exe') { 'TdriveWinUiMainComp' } else { "WinUiComp_$fileIndex" }
    $srcRel = Escape-Xml ("payload\$rel")
    [void]$sbComps.AppendLine("    <DirectoryRef Id=""$dirId"">")
    [void]$sbComps.AppendLine("      <Component Id=""$compId"">")
    [void]$sbComps.AppendLine("        <File Id=""$fileId"" KeyPath=""yes"" Checksum=""yes"" Source=""$srcRel"" />")
    [void]$sbComps.AppendLine("      </Component>")
    [void]$sbComps.AppendLine("    </DirectoryRef>")
    [void]$sbRefs.AppendLine("      <ComponentRef Id=""$compId"" />")
}

$wxsContent = @"
<Wix xmlns="http://wixtoolset.org/schemas/v4/wxs">
  <Package Name="TDrive (WinUI 3)"
           Language="1033"
           Version="$Version"
           Manufacturer="Coobyk"
           UpgradeCode="B6D369E2-5C8F-48A1-9F14-7D8E22A4C09B"
           Scope="perMachine">
    <MajorUpgrade DowngradeErrorMessage="A newer version of [ProductName] is already installed." Schedule="afterInstallInitialize" />
    <MediaTemplate CompressionLevel="high" EmbedCab="yes" />
    <Icon Id="TdriveProductIcon" SourceFile="tdrive.ico" />
    <Property Id="ARPPRODUCTICON" Value="TdriveProductIcon" />

    <Component Id="TdriveWinUiShortcuts" Directory="INSTALLFOLDER">
      <Shortcut Id="StartMenuShortcut"
                Name="TDrive (WinUI 3)"
                Description="Telegram-backed cloud drive"
                Target="[#TdriveWinUiExe]"
                Icon="TdriveProductIcon"
                IconIndex="0"
                Directory="ApplicationProgramsFolder"
                WorkingDirectory="INSTALLFOLDER" />
      <RemoveFolder Id="CleanupStartMenuShortcut"
                    Directory="ApplicationProgramsFolder"
                    On="uninstall" />
      <RegistryValue Root="HKCU"
                     Key="Software\Coobyk\TDriveWinUI"
                     Name="Installed"
                     Type="integer"
                     Value="1"
                     KeyPath="yes" />
    </Component>

$($sbComps.ToString())
    <Feature Id="ProductFeature" Title="TDrive (WinUI 3)" Level="1" ConfigurableDirectory="INSTALLFOLDER">
$($sbRefs.ToString())      <ComponentRef Id="TdriveWinUiShortcuts" />
    </Feature>

    <StandardDirectory Id="ProgramFiles6432Folder">
      <Directory Id="INSTALLFOLDER" Name="TDrive WinUI">
$($sbDirs.ToString())      </Directory>
    </StandardDirectory>
    <StandardDirectory Id="ProgramMenuFolder">
      <Directory Id="ApplicationProgramsFolder" Name="TDrive WinUI" />
    </StandardDirectory>
  </Package>
</Wix>
"@

$wxsPath = Join-Path $stageRoot 'tdrive-winui.wxs'
[System.IO.File]::WriteAllText($wxsPath, $wxsContent)

$msiPath = Join-Path $repoRoot "tdrive-windows-x86_64-winui-$Version.msi"
$env:DOTNET_ROLL_FORWARD = 'Major'
& $wix build -arch x64 -pdbtype none -b $stageRoot -o $msiPath $wxsPath
if ($LASTEXITCODE -ne 0) {
    throw "wix build (WinUI 3) failed with exit code $LASTEXITCODE"
}

foreach ($artifact in @($portablePath, $msiPath, $setupPath)) {
    if (-not (Test-Path -LiteralPath $artifact)) {
        throw "Expected artifact was not created: $artifact"
    }
    $item = Get-Item -LiteralPath $artifact
    Write-Output ("created {0} ({1:N1} MiB)" -f $item.FullName, ($item.Length / 1MB))
}
