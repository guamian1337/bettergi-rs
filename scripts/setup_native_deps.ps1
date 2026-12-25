param(
    [string]$OrtSourceDir = "",
    [switch]$DownloadOpenCv,
    [switch]$SyncNuGetAssets
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
$VendorDir = Join-Path $RepoRoot "vendor"
$OrtVendorDir = Join-Path $VendorDir "ort"
$OpenCvVendorDir = Join-Path $VendorDir "opencv51\opencv"

New-Item -ItemType Directory -Force -Path $OrtVendorDir | Out-Null

# 1. Copy ONNX Runtime dynamic library for ort (`load-dynamic`) when -OrtSourceDir is provided
if (-not [string]::IsNullOrWhiteSpace($OrtSourceDir)) {
    $ortDll = Join-Path $OrtSourceDir "onnxruntime.dll"
    if (Test-Path $ortDll) {
        Copy-Item $ortDll (Join-Path $OrtVendorDir "onnxruntime.dll") -Force
        Write-Host "[OK] Copied onnxruntime.dll to $OrtVendorDir"
    } else {
        Write-Warning "onnxruntime.dll not found at $ortDll"
    }

    foreach ($extra in @("DirectML.dll")) {
        $p = Join-Path $OrtSourceDir $extra
        if (Test-Path $p) {
            Copy-Item $p (Join-Path $OrtVendorDir $extra) -Force
        }
    }
} elseif (-not (Test-Path (Join-Path $OrtVendorDir "onnxruntime.dll"))) {
    Write-Warning "onnxruntime.dll not found in $OrtVendorDir (pass -OrtSourceDir <path> to copy it)"
}

# Also place copies beside debug/release/dist targets if target dir exists
function Copy-DllIfChanged([string]$Src, [string]$Dst) {
    if (Test-Path -LiteralPath $Dst -PathType Leaf) {
        $srcItem = Get-Item -LiteralPath $Src
        $dstItem = Get-Item -LiteralPath $Dst
        if ($srcItem.Length -eq $dstItem.Length) {
            $srcHash = (Get-FileHash -LiteralPath $Src -Algorithm SHA256).Hash
            $dstHash = (Get-FileHash -LiteralPath $Dst -Algorithm SHA256).Hash
            if ($srcHash -eq $dstHash) {
                return
            }
        }
    }
    Copy-Item -LiteralPath $Src -Destination $Dst -Force
}

foreach ($profile in @("debug", "release", "dist")) {
    $targetOut = Join-Path $RepoRoot "target\$profile"
    if (Test-Path $targetOut) {
        Get-ChildItem $OrtVendorDir -Filter "*.dll" | ForEach-Object {
            Copy-DllIfChanged -Src $_.FullName -Dst (Join-Path $targetOut $_.Name)
        }
        $cvBin = Join-Path $OpenCvVendorDir "build\x64\vc16\bin\opencv_world510.dll"
        if (Test-Path $cvBin) {
            Copy-DllIfChanged -Src $cvBin -Dst (Join-Path $targetOut "opencv_world510.dll")
        }
    }
}

# 2. Check OpenCV 5.1.0 SDK layout under vendor\opencv51\opencv
if ($DownloadOpenCv) {
    Write-Warning "Auto-download for OpenCV 4.11.0 has been removed. Place OpenCV 5.1.0 SDK under $OpenCvVendorDir."
}

# 3. Generate .cargo/config.toml (UTF-8 without BOM) while preserving existing linker / CLANG_PATH settings
$cargoDir = Join-Path $RepoRoot ".cargo"
New-Item -ItemType Directory -Force -Path $cargoDir | Out-Null
$cargoCfg = Join-Path $cargoDir "config.toml"

$existingLinkerLine = $null
$existingClangLine = $null
if (Test-Path -LiteralPath $cargoCfg -PathType Leaf) {
    foreach ($line in (Get-Content -LiteralPath $cargoCfg -Encoding UTF8)) {
        if ($line -match '^\s*linker\s*=') {
            $existingLinkerLine = $line.Trim()
        } elseif ($line -match '^\s*CLANG_PATH\s*=') {
            $existingClangLine = $line.Trim()
        }
    }
}

$lines = @()
if ($existingLinkerLine) {
    $lines += "[target.x86_64-pc-windows-msvc]"
    $lines += $existingLinkerLine
    $lines += ""
}
$lines += "[env]"
if ($existingClangLine) {
    $lines += $existingClangLine
}
$libclang = if (-not [string]::IsNullOrWhiteSpace($env:LIBCLANG_PATH)) { $env:LIBCLANG_PATH } else { "C:\Program Files\LLVM\bin" }
if (Test-Path (Join-Path $libclang "libclang.dll")) {
    $lines += "LIBCLANG_PATH = `"$($libclang.Replace('\', '\\'))`""
}

$cvInclude = Join-Path $OpenCvVendorDir "build\include"
$cvLib = Join-Path $OpenCvVendorDir "build\x64\vc16\lib"
$ucrtDir = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\Include" -Directory -ErrorAction SilentlyContinue |
    Where-Object { Test-Path (Join-Path $_.FullName "ucrt\stdio.h") } |
    Sort-Object Name -Descending |
    Select-Object -First 1 -ExpandProperty FullName

if ((Test-Path $cvInclude) -and (Test-Path (Join-Path $cvLib "opencv_world510.lib"))) {
    $incList = @($cvInclude)
    if ($ucrtDir) {
        $incList += (Join-Path $ucrtDir "ucrt")
        $incList += (Join-Path $ucrtDir "shared")
        $incList += (Join-Path $ucrtDir "um")
    }
    $incJoined = ($incList -join ",").Replace('\', '\\')
    $lines += "OPENCV_INCLUDE_PATHS = `"$incJoined`""
    $lines += "OPENCV_LINK_PATHS = `"$($cvLib.Replace('\', '\\'))`""
    $lines += 'OPENCV_LINK_LIBS = "opencv_world510"'
    Write-Host "[OK] OpenCV 5.1.0 SDK detected and written to .cargo/config.toml"
} else {
    Write-Host "[WARN] OpenCV 5.1.0 SDK not found at $OpenCvVendorDir"
}

$utf8NoBom = New-Object System.Text.UTF8Encoding($false)
[System.IO.File]::WriteAllText($cargoCfg, (($lines -join "`r`n") + "`r`n"), $utf8NoBom)
Write-Host "[OK] Wrote $cargoCfg (UTF-8 without BOM)"

if ($SyncNuGetAssets) {
    $nugetAssetsScript = Join-Path $PSScriptRoot "setup_nuget_assets.ps1"
    if (Test-Path -LiteralPath $nugetAssetsScript -PathType Leaf) {
        & $nugetAssetsScript
    }
}
