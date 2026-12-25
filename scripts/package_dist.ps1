param(
    [ValidateSet("dist", "release")]
    [string]$Profile = "dist",
    [string]$OutputDir = "",
    [switch]$IncludeVcRedist,
    [string]$VcRedistPath = "",
    [switch]$AllowCleanOutput,
    [switch]$SkipUnusedModels
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
$TargetDir = Join-Path $RepoRoot "target\$Profile"
$AssetsRoot = Join-Path $RepoRoot "assets"
$VendorRoot = Join-Path $RepoRoot "vendor"

if ([string]::IsNullOrWhiteSpace($OutputDir)) {
    $OutputDir = Join-Path $RepoRoot "dist\bettergi-$Profile"
}

function Require-File([string]$Path, [string]$Hint) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "缺少必需文件: $Path ($Hint)"
    }
}

function Copy-FileToRel([string]$Src, [string]$DstRoot, [string]$RelPath) {
    $dst = Join-Path $DstRoot $RelPath
    $parent = Split-Path -Parent $dst
    if (-not (Test-Path -LiteralPath $parent -PathType Container)) {
        New-Item -ItemType Directory -Force -Path $parent | Out-Null
    }
    Copy-Item -LiteralPath $Src -Destination $dst -Force
}

function Copy-DirWhitelist {
    param(
        [string]$SrcDir,
        [string]$DstDir,
        [string[]]$ExcludeExtensions = @(),
        [string[]]$ExcludeNames = @()
    )
    if (-not (Test-Path -LiteralPath $SrcDir -PathType Container)) {
        throw "缺少必需目录: $SrcDir"
    }
    $count = 0
    foreach ($file in (Get-ChildItem -LiteralPath $SrcDir -Recurse -File)) {
        if ($ExcludeNames -contains $file.Name) {
            continue
        }
        if ($ExcludeExtensions -contains $file.Extension.ToLowerInvariant()) {
            continue
        }
        $rel = $file.FullName.Substring($SrcDir.Length).TrimStart('\', '/')
        Copy-FileToRel -Src $file.FullName -DstRoot $DstDir -RelPath $rel
        $count++
    }
    return $count
}

# 1. Pre-flight validation
$exePath = Join-Path $TargetDir "bettergi.exe"
$cvDllPath = Join-Path $VendorRoot "opencv51\opencv\build\x64\vc16\bin\opencv_world510.dll"
$ortDllPath = Join-Path $VendorRoot "ort\onnxruntime.dll"
$directMlPath = Join-Path $VendorRoot "ort\DirectML.dll"

Require-File $exePath "请先执行 cargo build --profile $Profile -p bgi-app"
Require-File $cvDllPath "请放置 OpenCV 5.1.0 SDK 到 vendor\opencv51\opencv"
Require-File $ortDllPath "请先执行 scripts\setup_native_deps.ps1 -OrtSourceDir <path>"
Require-File (Join-Path $RepoRoot "LICENSE") "缺少仓库根目录 GPL-3.0 LICENSE"
Require-File (Join-Path $RepoRoot "THIRD_PARTY_NOTICES.md") "缺少 THIRD_PARTY_NOTICES.md"
Require-File (Join-Path $AssetsRoot "index.json") "缺少 assets\index.json"
Require-File (Join-Path $AssetsRoot "GameTask\AutoTrackPath\Assets\tp.json") "请先执行 scripts\setup_nuget_assets.ps1 同步 GameTask"
Require-File (Join-Path $AssetsRoot "GameTask\AutoLeyLineOutcrop\Assets\config.json") "缺少地脉花配置 config.json"
Require-File (Join-Path $AssetsRoot "GameTask\Common\Element\Assets\Json\冒险家协会_蒙德.json") "缺少冒险家协会路线"
Require-File (Join-Path $AssetsRoot "Model\Common\avatar_side_classify_sim.onnx") "缺少战斗模型"
Require-File (Join-Path $AssetsRoot "Model\Common\e_classify_sim.onnx") "缺少战斗模型"
Require-File (Join-Path $AssetsRoot "Model\Common\q_classify_sim.onnx") "缺少战斗模型"
Require-File (Join-Path $AssetsRoot "Model\Mine\bgi_mine.onnx") "缺少挖矿模型"
Require-File (Join-Path $AssetsRoot "Model\Domain\bgi_tree.onnx") "缺少石化古树模型"
Require-File (Join-Path $AssetsRoot "Model\World\bgi_world.onnx") "缺少大世界模型"
Require-File (Join-Path $AssetsRoot "Model\ItemV2\item.onnx") "缺少物品模型"
Require-File (Join-Path $AssetsRoot "Model\ItemV2\item.csv") "缺少物品标签表"

$requiredTinyOcr = @(
    @{ rel = "Model\PaddleOCR\Det\V6\PP-OCRv6_tiny_det_infer\slim.onnx";     sha256 = "193bab7a04fca699a6c82e6abb5b81bdb28177f0abd4062552b04908dafb19f8" },
    @{ rel = "Model\PaddleOCR\Det\V6\PP-OCRv6_tiny_det_infer\inference.yml"; sha256 = "3ac018be6f97499a08faa3bbdeb33640968d9307f6736d152902747a9f259593" },
    @{ rel = "Model\PaddleOCR\Rec\V6\PP-OCRv6_tiny_rec_infer\slim.onnx";     sha256 = "9ef676d6ed3c88256a2d92c640c44f25b0c40947e111b14b8be8f594091563e6" },
    @{ rel = "Model\PaddleOCR\Rec\V6\PP-OCRv6_tiny_rec_infer\inference.yml"; sha256 = "66170210bad538e83fff3c4a3867e547d6bf20b50d64b20347c4b913f3034ea1" }
)
foreach ($item in $requiredTinyOcr) {
    $p = Join-Path $AssetsRoot $item.rel
    Require-File $p "PP-OCRv6_tiny 为核心必需模型，请先执行 scripts\setup_nuget_assets.ps1 自动下载"
    $actualHash = (Get-FileHash -LiteralPath $p -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actualHash -ne $item.sha256) {
        throw "PP-OCRv6_tiny 模型哈希不匹配: $p (got=$actualHash expected=$($item.sha256))"
    }
}

if (Test-Path -LiteralPath $OutputDir) {
    if ($AllowCleanOutput) {
        Remove-Item -LiteralPath $OutputDir -Recurse -Force
    } else {
        $existing = Get-ChildItem -LiteralPath $OutputDir -Force -ErrorAction SilentlyContinue
        if ($existing) {
            throw "输出目录非空: $OutputDir (请指定新目录或传 -AllowCleanOutput)"
        }
    }
}
New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null

# 2. Copy binary & native runtime DLLs (never copy .pdb)
Copy-FileToRel -Src $exePath -DstRoot $OutputDir -RelPath "bettergi.exe"
Copy-FileToRel -Src $cvDllPath -DstRoot $OutputDir -RelPath "opencv_world510.dll"
Copy-FileToRel -Src $ortDllPath -DstRoot $OutputDir -RelPath "onnxruntime.dll"
if (Test-Path -LiteralPath $directMlPath -PathType Leaf) {
    Copy-FileToRel -Src $directMlPath -DstRoot $OutputDir -RelPath "DirectML.dll"
}

if ($IncludeVcRedist) {
    $redist = $VcRedistPath
    if ([string]::IsNullOrWhiteSpace($redist)) {
        $found = Get-ChildItem "C:\Program Files\Microsoft Visual Studio" -Recurse -Filter "vc_redist.x64.exe" -ErrorAction SilentlyContinue |
            Sort-Object FullName -Descending |
            Select-Object -First 1 -ExpandProperty FullName
        if ($found) {
            $redist = $found
        }
    }
    if ([string]::IsNullOrWhiteSpace($redist) -or -not (Test-Path -LiteralPath $redist -PathType Leaf)) {
        throw "指定了 -IncludeVcRedist 但未找到 vc_redist.x64.exe（可传 -VcRedistPath <path>）"
    }
    Copy-FileToRel -Src $redist -DstRoot $OutputDir -RelPath "vc_redist.x64.exe"
}

# 3. Copy whitelisted assets (explicitly excludes .nuget-assets-manifest.json, User/, Repos/, log/, *.pdb, *.etl)
$dstAssets = Join-Path $OutputDir "assets"
foreach ($topFile in @("index.json", "logo.ico", "logo.png", "MiSans-Regular.ttf")) {
    $p = Join-Path $AssetsRoot $topFile
    if (Test-Path -LiteralPath $p -PathType Leaf) {
        Copy-FileToRel -Src $p -DstRoot $dstAssets -RelPath $topFile
    }
}

[void](Copy-DirWhitelist -SrcDir (Join-Path $AssetsRoot "Templates") -DstDir (Join-Path $dstAssets "Templates"))
[void](Copy-DirWhitelist -SrcDir (Join-Path $AssetsRoot "Config") -DstDir (Join-Path $dstAssets "Config"))
[void](Copy-DirWhitelist -SrcDir (Join-Path $AssetsRoot "Map") -DstDir (Join-Path $dstAssets "Map"))

# GameTask subset actually used by bettergi-rs
[void](Copy-DirWhitelist -SrcDir (Join-Path $AssetsRoot "GameTask\AutoBoss\Assets") -DstDir (Join-Path $dstAssets "GameTask\AutoBoss\Assets"))
[void](Copy-DirWhitelist -SrcDir (Join-Path $AssetsRoot "GameTask\AutoLeyLineOutcrop\Assets") -DstDir (Join-Path $dstAssets "GameTask\AutoLeyLineOutcrop\Assets"))
Copy-FileToRel -Src (Join-Path $AssetsRoot "GameTask\AutoTrackPath\Assets\tp.json") -DstRoot $dstAssets -RelPath "GameTask\AutoTrackPath\Assets\tp.json"
foreach ($file in (Get-ChildItem -LiteralPath (Join-Path $AssetsRoot "GameTask\Common\Element\Assets\Json") -Filter "冒险家协会_*.json" -File)) {
    Copy-FileToRel -Src $file.FullName -DstRoot $dstAssets -RelPath "GameTask\Common\Element\Assets\Json\$($file.Name)"
}

# Model files
$modelSrc = Join-Path $AssetsRoot "Model"
$modelDst = Join-Path $dstAssets "Model"
if ($SkipUnusedModels) {
    $keepRelDirs = @(
        "Common",
        "Domain",
        "ItemV2",
        "Mine",
        "World",
        "PaddleOCR\Det\V6\PP-OCRv6_tiny_det_infer",
        "PaddleOCR\Rec\V6\PP-OCRv6_tiny_rec_infer"
    )
    Copy-FileToRel -Src (Join-Path $modelSrc "LICENSE") -DstRoot $modelDst -RelPath "LICENSE"
    Copy-FileToRel -Src (Join-Path $modelSrc "PaddleOCR\README.md") -DstRoot $modelDst -RelPath "PaddleOCR\README.md"
    foreach ($relDir in $keepRelDirs) {
        $src = Join-Path $modelSrc $relDir
        if (Test-Path -LiteralPath $src -PathType Container) {
            [void](Copy-DirWhitelist -SrcDir $src -DstDir (Join-Path $modelDst $relDir) -ExcludeExtensions @(".jpg", ".png", ".sh"))
        }
    }
} else {
    [void](Copy-DirWhitelist -SrcDir $modelSrc -DstDir $modelDst -ExcludeExtensions @(".jpg", ".png", ".sh"))
}

# 4. Copy license notices
Copy-FileToRel -Src (Join-Path $RepoRoot "LICENSE") -DstRoot $OutputDir -RelPath "LICENSE"
Copy-FileToRel -Src (Join-Path $RepoRoot "THIRD_PARTY_NOTICES.md") -DstRoot $OutputDir -RelPath "THIRD_PARTY_NOTICES.md"
$dstLicenses = Join-Path $OutputDir "licenses"
Copy-FileToRel -Src (Join-Path $AssetsRoot "Model\LICENSE") -DstRoot $dstLicenses -RelPath "BetterGI-Model-LICENSE.txt"
$vadLic = Join-Path $AssetsRoot "Model\Vad\LICENSE"
if ((-not $SkipUnusedModels) -and (Test-Path -LiteralPath $vadLic -PathType Leaf)) {
    Copy-FileToRel -Src $vadLic -DstRoot $dstLicenses -RelPath "Silero-VAD-LICENSE.txt"
}
$cvLic = Join-Path $VendorRoot "opencv51\opencv\LICENSE.txt"
if (Test-Path -LiteralPath $cvLic -PathType Leaf) {
    Copy-FileToRel -Src $cvLic -DstRoot $dstLicenses -RelPath "OpenCV-LICENSE.txt"
}
$cvEtcLic = Join-Path $VendorRoot "opencv51\opencv\build\etc\licenses"
if (Test-Path -LiteralPath $cvEtcLic -PathType Container) {
    [void](Copy-DirWhitelist -SrcDir $cvEtcLic -DstDir (Join-Path $dstLicenses "opencv-3rdparty") -ExcludeNames @("ffmpeg-license.txt"))
}

# 5. Summary & sanity verification
$forbidden = Get-ChildItem -LiteralPath $OutputDir -Recurse -File | Where-Object {
    $_.Extension -in @(".pdb", ".etl") -or $_.Name -eq ".nuget-assets-manifest.json"
}
if ($forbidden) {
    throw "打包产物中检测到禁止文件: $($forbidden.FullName -join ', ')"
}

$stats = Get-ChildItem -LiteralPath $OutputDir -Recurse -File | Measure-Object -Property Length -Sum
$totalMb = [math]::Round($stats.Sum / 1MB, 2)
Write-Host "[OK] Packaged bettergi ($Profile) -> $OutputDir"
Write-Host "     Files: $($stats.Count), Total size: $totalMb MB"
Write-Host "     OCR V6 tiny verified: 4/4 files SHA-256 OK"
Write-Host "     Note: Target machine requires VC++ 2015-2022 Redistributable (x64); Windows N/KN requires Media Feature Pack."
