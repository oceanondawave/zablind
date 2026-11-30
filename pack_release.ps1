$ErrorActionPreference = "Stop"

$RootDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$NativeDir = Join-Path $RootDir "zablind_native"
$ReleaseDir = Join-Path $NativeDir "target\release"
$CallDir = Join-Path $RootDir "zablind_call"
$ConfigPath = Join-Path $RootDir "zablind_main\zablind\config.js"

$Version = "2.0"
if (Test-Path $ConfigPath) {
    $cfgText = Get-Content $ConfigPath -Raw -Encoding UTF8
    if ($cfgText -match "version:\s*['""]([^'""]+)['""]") {
        $Version = $Matches[1]
    }
}
$InstallerName = "ZablindInstaller_v$Version"

Write-Host "=================================================="
Write-Host "  ZABLIND NATIVE RUST RELEASE PACKAGER"
Write-Host "=================================================="

$CargoBin = Join-Path $env:USERPROFILE ".cargo\bin"
if ((Test-Path $CargoBin) -and ($env:PATH -notlike "*$CargoBin*")) {
    $env:PATH = "$CargoBin;$env:PATH"
}
$CargoExe = Join-Path $CargoBin "cargo.exe"
if (-not (Test-Path $CargoExe)) {
    $CargoExe = "cargo"
}

Push-Location $NativeDir
try {
    Write-Host "`n--- 1. Running workspace tests ---"
    & $CargoExe test --workspace
    if ($LASTEXITCODE -ne 0) { throw "cargo test failed with exit code $LASTEXITCODE" }

    Write-Host "`n--- 2. Building ZablindCallHandler.exe (Native Rust) ---"
    & $CargoExe build --release -p zablind-call
    if ($LASTEXITCODE -ne 0) { throw "zablind-call release build failed" }

    $BuiltCallExe = Join-Path $ReleaseDir "zablind-call.exe"
    Copy-Item -Force $BuiltCallExe (Join-Path $CallDir "ZablindCallHandler.exe")
    $BinDir = Join-Path $RootDir "zablind_main\zablind\bin"
    New-Item -ItemType Directory -Force $BinDir | Out-Null
    Copy-Item -Force $BuiltCallExe (Join-Path $BinDir "ZablindCallHandler.exe")

    Write-Host "`n--- 3. Building $InstallerName.exe (Native Rust) ---"
    & $CargoExe build --release -p zablind-installer
    if ($LASTEXITCODE -ne 0) { throw "zablind-installer release build failed" }

    $BuiltInstExe = Join-Path $ReleaseDir "zablind-installer.exe"
    Copy-Item -Force $BuiltInstExe (Join-Path $RootDir "$InstallerName.exe")
    Copy-Item -Force $BuiltInstExe (Join-Path $RootDir "ZablindInstaller.exe")
} finally {
    Pop-Location
}

Write-Host "`n--- 4. Packaging zablind_release.zip ---"
$ZipPath = Join-Path $RootDir "zablind_release.zip"
if (Test-Path $ZipPath) { Remove-Item -Force $ZipPath }

Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem

$zip = [System.IO.Compression.ZipFile]::Open($ZipPath, [System.IO.Compression.ZipArchiveMode]::Create)
try {
    [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
        $zip, (Join-Path $CallDir "ZablindCallHandler.exe"), "ZablindCallHandler.exe",
        [System.IO.Compression.CompressionLevel]::Optimal
    ) | Out-Null
    [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
        $zip, (Join-Path $RootDir "zablind_main\preload-wrapper.js"), "preload-wrapper.js",
        [System.IO.Compression.CompressionLevel]::Optimal
    ) | Out-Null
    [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
        $zip, (Join-Path $RootDir "zablind_main\html\popup-viewer.html"), "popup-viewer.html",
        [System.IO.Compression.CompressionLevel]::Optimal
    ) | Out-Null

    $ZablindSrc = (Resolve-Path (Join-Path $RootDir "zablind_main\zablind")).Path
    Get-ChildItem -Path $ZablindSrc -Recurse -File | ForEach-Object {
        if ($_.Name -ieq "ZablindCallHandler.exe") { return }
        if ($_.Extension -in @(".pyc", ".tmp")) { return }
        $rel = $_.FullName.Substring($ZablindSrc.Length + 1).Replace('\', '/')
        if ($rel -like "*__pycache__*") { return }
        [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
            $zip, $_.FullName, "zablind/$rel",
            [System.IO.Compression.CompressionLevel]::Optimal
        ) | Out-Null
    }
} finally {
    $zip.Dispose()
}

Write-Host "`n=================================================="
Write-Host "Build finished successfully!"
Write-Host "Files created:"
Write-Host "  - $(Join-Path $RootDir "$InstallerName.exe")"
Write-Host "  - $ZipPath"
Write-Host "=================================================="
