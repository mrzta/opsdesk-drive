#Requires -Version 5.1
# Builds the Microsoft Store package (an unsigned x64 .msix) of OpsDesk Drive.
# The Store signs it and installs it; nothing here is submitted or installed.
param(
    [Parameter(Mandatory)]
    [string]$Version
)

$ErrorActionPreference = "Stop"

# Verify .NET 11 SDK (11.0.1+) is installed before building
if (-not (Get-Command dotnet -ErrorAction SilentlyContinue)) {
    throw ".NET 11 SDK (11.0.1+) is required but 'dotnet' was not found in PATH."
}
$DotnetVersionRaw = (& dotnet --version).Trim()
if ($DotnetVersionRaw -match '^(\d+)\.') {
    $DotnetMajor = [int]$Matches[1]
    if ($DotnetMajor -lt 11) {
        Write-Warning "Detected .NET SDK $DotnetVersionRaw, which is older than 11.x. OpsDeskDrive targets net11.0-windows10.0.19041.0 and requires .NET 11 SDK (11.0.1+)."
    } else {
        Write-Host "Using .NET SDK $DotnetVersionRaw" -ForegroundColor DarkGray
    }
} else {
    Write-Warning "Could not parse 'dotnet --version' output: '$DotnetVersionRaw'. Ensure .NET 11 SDK (11.0.1+) is installed."
}

# The Store refuses a version that starts with 0, and needs the revision (the last part) to be 0.
# So the first part is always one higher (0.1.22 is 1.1.22.0, 1.0.0 is 2.0.0.0), which keeps newer
# versions higher. The app itself keeps showing the given version.
function ConvertTo-PackageVersion([string]$AppVersion) {
    $Parts = $AppVersion.TrimStart("v").Split(".")
    if ($Parts.Count -lt 1 -or $Parts.Count -gt 3) {
        throw "Version must look like 0.1.22 (got '$AppVersion')"
    }
    $Numbers = @($Parts | ForEach-Object {
            $Number = 0
            if (-not [int]::TryParse($_, [ref]$Number) -or $Number -lt 0) {
                throw "Version part '$_' is not a number (in '$AppVersion')"
            }
            $Number
        })
    while ($Numbers.Count -lt 3) { $Numbers += 0 }
    $Numbers[0]++
    "$($Numbers[0]).$($Numbers[1]).$($Numbers[2]).0"
}

$PackageVersion = ConvertTo-PackageVersion $Version
$InformationalVersion = if ($Version.StartsWith("v")) { $Version } else { "v$Version" }

$RepoRoot = Resolve-Path (Join-Path $PSScriptRoot "..")
Push-Location $RepoRoot

try {
    $Target = "x86_64-pc-windows-msvc"
    $NativeDir = Join-Path $RepoRoot "windows\OpsDeskDrive\Native"

    Write-Host "==> [1/6] Building drive_ffi.dll, OpsDeskDriveSync.exe and OpsDeskDriveMenu.dll ($Target / release)" -ForegroundColor Cyan
    $env:OPSDESK_APP_VERSION = $InformationalVersion
    & cargo build --release --locked --target $Target -p drive-ffi -p drive-sync -p drive-menu
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }

    $OutDir = Join-Path $RepoRoot "target\$Target\release"
    $FfiDll = Join-Path $OutDir "drive_ffi.dll"
    $SyncExe = Join-Path $OutDir "OpsDeskDriveSync.exe"
    $MenuDll = Join-Path $OutDir "OpsDeskDriveMenu.dll"
    foreach ($File in @($FfiDll, $SyncExe, $MenuDll)) {
        if (-not (Test-Path $File)) { throw "Expected build output not found at $File" }
    }

    Write-Host "==> [2/6] Copying the native files into the app" -ForegroundColor Cyan
    New-Item -ItemType Directory -Force -Path (Join-Path $NativeDir "x64"), (Join-Path $NativeDir "store") | Out-Null
    Copy-Item -Force $FfiDll (Join-Path $NativeDir "x64\drive_ffi.dll")
    Copy-Item -Force $SyncExe, $MenuDll (Join-Path $NativeDir "store")

    # App-local Visual C++ x64 runtime DLLs, as the GitHub installer bundles them.
    $CrtNames = @(
        "vcruntime140.dll",
        "vcruntime140_1.dll",
        "msvcp140.dll",
        "msvcp140_1.dll",
        "msvcp140_2.dll",
        "concrt140.dll"
    )
    $VsRedist = Get-ChildItem -Directory -ErrorAction SilentlyContinue -Path @(
        "C:\Program Files\Microsoft Visual Studio\*\*\VC\Redist\MSVC\*\x64\Microsoft.VC14*.CRT"
        "C:\Program Files (x86)\Microsoft Visual Studio\*\*\VC\Redist\MSVC\*\x64\Microsoft.VC14*.CRT"
    ) |
        Sort-Object { [version]$_.Parent.Parent.Name } -Descending |
        Select-Object -First 1
    foreach ($Crt in $CrtNames) {
        $Source = $null
        if ($VsRedist -and (Test-Path (Join-Path $VsRedist.FullName $Crt))) {
            $Source = Join-Path $VsRedist.FullName $Crt
        } elseif (Test-Path (Join-Path "C:\Windows\System32" $Crt)) {
            $Source = Join-Path "C:\Windows\System32" $Crt
        }
        if (-not $Source) { throw "Visual C++ runtime DLL not found: $Crt" }
        Copy-Item -Force $Source (Join-Path $NativeDir "store\$Crt")
        Write-Host "  $Crt <- $Source" -ForegroundColor DarkGray
    }

    Write-Host "==> [3/6] Writing the Store manifest for package version $PackageVersion" -ForegroundColor Cyan
    $ManifestDir = Join-Path $RepoRoot "windows\OpsDeskDrive\obj\store"
    $Manifest = Join-Path $ManifestDir "Package.appxmanifest"
    New-Item -ItemType Directory -Force -Path $ManifestDir | Out-Null
    $ManifestText = Get-Content (Join-Path $RepoRoot "windows\OpsDeskDrive\Store\Package.appxmanifest") -Raw
    $ManifestText = $ManifestText -replace '(?<=\s)Version="\d+\.\d+\.\d+\.\d+"', "Version=`"$PackageVersion`""
    Set-Content -Path $Manifest -Value $ManifestText -Encoding utf8

    Write-Host "==> [4/6] Building the unsigned x64 .msix (app version $Version)" -ForegroundColor Cyan
    $DistDir = Join-Path $RepoRoot "dist\store"
    New-Item -ItemType Directory -Force -Path $DistDir | Out-Null
    & dotnet build (Join-Path $RepoRoot "windows\OpsDeskDrive\OpsDeskDrive.csproj") `
        -c Release `
        -r win-x64 `
        -p:Platform=x64 `
        -p:StorePackage=true `
        "-p:StoreManifest=$Manifest" `
        "-p:Version=$Version" `
        "-p:InformationalVersion=$InformationalVersion" `
        "-p:AppxPackageDir=$DistDir\"
    if ($LASTEXITCODE -ne 0) { throw "dotnet build failed" }

    # Starts the app that is in the package: the window opens and drive_ffi.dll answers.
    Write-Host "==> [5/6] Checking that the app starts with its native library" -ForegroundColor Cyan
    $App = Get-ChildItem -Path (Join-Path $RepoRoot "windows\OpsDeskDrive\bin\x64\Release") -Recurse -Filter "OpsDeskDrive.exe" |
        Sort-Object LastWriteTime -Descending |
        Select-Object -First 1
    if (-not $App) { throw "The built app was not found" }
    $SmokeOut = Join-Path $DistDir "smoke.txt"
    Remove-Item -Force -ErrorAction SilentlyContinue $SmokeOut
    $Smoke = Start-Process -FilePath $App.FullName -ArgumentList "--smoke-test", "`"--smoke-test-out=$SmokeOut`"" -PassThru
    if (-not $Smoke.WaitForExit(60000)) {
        $Smoke.Kill()
        throw "The app did not finish its check. Is the screen locked?"
    }
    $SmokeText = if (Test-Path $SmokeOut) { Get-Content $SmokeOut -Raw } else { "no result" }
    if (-not $SmokeText.StartsWith("SMOKE_TEST_OK")) { throw "The app failed its check: $SmokeText" }
    Write-Host "  $($SmokeText.Trim())" -ForegroundColor DarkGray

    Write-Host "==> [6/6] Looking for the package" -ForegroundColor Cyan
    $Msix = Get-ChildItem -Path $DistDir -Recurse -Filter "*.msix" |
        Sort-Object LastWriteTime -Descending |
        Select-Object -First 1
    if (-not $Msix) { throw "No .msix was written under $DistDir" }

    Write-Host "`nBuilt $($Msix.FullName)" -ForegroundColor Green
    Write-Host "Package version $PackageVersion; the app shows $InformationalVersion." -ForegroundColor Green
    Write-Host "Unsigned: the Microsoft Store signs it on submission." -ForegroundColor Green
}
finally {
    Pop-Location
}
