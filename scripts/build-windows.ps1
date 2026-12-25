#Requires -Version 5.1
param(
    [ValidateSet("Debug", "Release")]
    [string]$Configuration = "Release",
    [switch]$SkipBindgen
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

$RepoRoot = Resolve-Path (Join-Path $PSScriptRoot "..")
Push-Location $RepoRoot

try {
    $Target = "x86_64-pc-windows-msvc"
    $CargoProfile = if ($Configuration -eq "Release") { "release" } else { "debug" }
    $CargoArgs = @("build", "--target", $Target, "-p", "drive-ffi")
    if ($Configuration -eq "Release") {
        $CargoArgs += "--release"
    }

    Write-Host "==> [1/4] Building drive_ffi.dll ($Target / $Configuration)" -ForegroundColor Cyan
    rustup target add $Target | Out-Null
    & cargo @CargoArgs
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }

    $DllPath = Join-Path $RepoRoot "target\$Target\$CargoProfile\drive_ffi.dll"
    if (-not (Test-Path $DllPath)) {
        throw "Expected native DLL not found at $DllPath"
    }

    if (-not $SkipBindgen) {
        Write-Host "==> [2/4] Generating C# UniFFI bindings (OpsDesk.Drive.Ffi)" -ForegroundColor Cyan
        if (-not (Get-Command uniffi-bindgen-cs -ErrorAction SilentlyContinue)) {
            Write-Host "Installing uniffi-bindgen-cs v0.12.1+v0.32.2..." -ForegroundColor Yellow
            cargo install --git https://github.com/NordSecurity/uniffi-bindgen-cs --tag v0.12.1+v0.32.2 --locked
            if ($LASTEXITCODE -ne 0) { throw "Failed to install uniffi-bindgen-cs" }
        }
        $FfiOutDir = Join-Path $RepoRoot "windows\OpsDeskDrive\Ffi"
        New-Item -ItemType Directory -Force -Path $FfiOutDir | Out-Null
        & uniffi-bindgen-cs --library $DllPath --config (Join-Path $RepoRoot "crates\drive-ffi\uniffi.toml") --out-dir $FfiOutDir
        if ($LASTEXITCODE -ne 0) { throw "uniffi-bindgen-cs failed" }
    } else {
        Write-Host "==> [2/4] Skipping C# bindgen (--SkipBindgen)" -ForegroundColor Yellow
    }

    Write-Host "==> [3/4] Copying drive_ffi.dll into WinUI 3 native folder" -ForegroundColor Cyan
    $NativeDir = Join-Path $RepoRoot "windows\OpsDeskDrive\Native\x64"
    New-Item -ItemType Directory -Force -Path $NativeDir | Out-Null
    Copy-Item -Force $DllPath (Join-Path $NativeDir "drive_ffi.dll")

    Write-Host "==> [4/4] Building WinUI 3 desktop app (OpsDeskDrive.csproj, net11.0)" -ForegroundColor Cyan
    & dotnet build (Join-Path $RepoRoot "windows\OpsDeskDrive\OpsDeskDrive.csproj") -c $Configuration -r win-x64 -p:Platform=x64
    if ($LASTEXITCODE -ne 0) { throw "dotnet build failed" }

    Write-Host "`nBuild succeeded! Run:" -ForegroundColor Green
    Write-Host "  windows\OpsDeskDrive\bin\x64\$Configuration\net11.0-windows10.0.19041.0\win-x64\OpsDeskDrive.exe"
}
finally {
    Pop-Location
}
