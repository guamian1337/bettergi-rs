param(
    [string]$DestinationDir = "",
    [string]$CsprojPath = "",
    [string]$MapVersion = "",
    [string]$ModelVersion = "",
    [string]$OtherVersion = "",
    [string]$NuGetFeed = "https://api.nuget.org/v3-flatcontainer",
    [string]$GameTaskSourceDir = "",
    [switch]$SkipGameTask,
    [switch]$NoDownload,
    [switch]$Force
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($DestinationDir)) {
    $DestinationDir = Join-Path $RepoRoot "assets"
}
if ([string]::IsNullOrWhiteSpace($CsprojPath)) {
    $DefaultCsproj = Join-Path (Split-Path -Parent $RepoRoot) "better-genshin-impact\BetterGenshinImpact\BetterGenshinImpact.csproj"
    if (Test-Path -LiteralPath $DefaultCsproj -PathType Leaf) {
        $CsprojPath = $DefaultCsproj
    }
}

function Get-NuGetCacheRoot {
    if (-not [string]::IsNullOrWhiteSpace($env:NUGET_PACKAGES)) {
        return $env:NUGET_PACKAGES
    }
    $userHome = if (-not [string]::IsNullOrWhiteSpace($env:USERPROFILE)) { $env:USERPROFILE } else { $env:HOME }
    return (Join-Path $userHome ".nuget\packages")
}

function Read-CsprojVersions([string]$Path) {
    $map = @{}
    if ([string]::IsNullOrWhiteSpace($Path) -or -not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        return $map
    }
    [xml]$xml = Get-Content -LiteralPath $Path -Encoding UTF8
    foreach ($node in $xml.SelectNodes("//PackageReference")) {
        $id = $node.GetAttribute("Include")
        $ver = $node.GetAttribute("Version")
        if (-not [string]::IsNullOrWhiteSpace($id) -and -not [string]::IsNullOrWhiteSpace($ver)) {
            $map[$id.ToLowerInvariant()] = $ver
        }
    }
    return $map
}

function Ensure-NuGetPackageContent {
    param(
        [string]$PackageId,
        [string]$Version,
        [string]$CacheRoot,
        [string]$Feed,
        [bool]$DisableDownload
    )

    $idLower = $PackageId.ToLowerInvariant()
    $pkgRoot = Join-Path (Join-Path $CacheRoot $idLower) $Version
    $contentAssets = Join-Path $pkgRoot "contentFiles\any\any\Assets"

    if (-not (Test-Path -LiteralPath $contentAssets -PathType Container)) {
        if ($DisableDownload) {
            throw "NuGet package not found in cache and -NoDownload specified: $PackageId $Version ($contentAssets)"
        }
        $nupkgName = "$idLower.$Version.nupkg"
        $nupkgUrl = "$($Feed.TrimEnd('/'))/$idLower/$Version/$nupkgName"
        New-Item -ItemType Directory -Force -Path $pkgRoot | Out-Null
        $tmpZip = Join-Path ([System.IO.Path]::GetTempPath()) "bgi-$idLower-$Version-$([guid]::NewGuid().ToString('N')).zip"
        try {
            Write-Host "[DOWNLOAD] $PackageId $Version <- $nupkgUrl"
            Invoke-WebRequest -Uri $nupkgUrl -OutFile $tmpZip
            Expand-Archive -LiteralPath $tmpZip -DestinationPath $pkgRoot -Force
        } finally {
            Remove-Item -LiteralPath $tmpZip -Force -ErrorAction SilentlyContinue
        }
    }

    if (-not (Test-Path -LiteralPath $contentAssets -PathType Container)) {
        throw "NuGet package $PackageId $Version does not contain contentFiles/any/any/Assets at $contentAssets"
    }
    return $contentAssets
}

$csprojVersions = Read-CsprojVersions -Path $CsprojPath
$packages = @(
    [ordered]@{
        id      = "BetterGI.Assets.Map"
        version = if (-not [string]::IsNullOrWhiteSpace($MapVersion)) { $MapVersion } elseif ($csprojVersions["bettergi.assets.map"]) { $csprojVersions["bettergi.assets.map"] } else { "1.0.28" }
    },
    [ordered]@{
        id      = "BetterGI.Assets.Model"
        version = if (-not [string]::IsNullOrWhiteSpace($ModelVersion)) { $ModelVersion } elseif ($csprojVersions["bettergi.assets.model"]) { $csprojVersions["bettergi.assets.model"] } else { "1.0.41" }
    },
    [ordered]@{
        id      = "BetterGI.Assets.Other"
        version = if (-not [string]::IsNullOrWhiteSpace($OtherVersion)) { $OtherVersion } elseif ($csprojVersions["bettergi.assets.other"]) { $csprojVersions["bettergi.assets.other"] } else { "1.0.32" }
    }
)

$cacheRoot = Get-NuGetCacheRoot
New-Item -ItemType Directory -Force -Path $DestinationDir | Out-Null
$manifestPath = Join-Path $DestinationDir ".nuget-assets-manifest.json"

$existingManifest = $null
if ((-not $Force) -and (Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
    try {
        $existingManifest = Get-Content -LiteralPath $manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
    } catch {
        $existingManifest = $null
    }
}

$manifestMatches = $false
if ($null -ne $existingManifest -and $null -ne $existingManifest.packages) {
    $allOk = $true
    foreach ($pkg in $packages) {
        $recorded = $existingManifest.packages | Where-Object { $_.id -eq $pkg.id } | Select-Object -First 1
        if ($null -eq $recorded -or $recorded.version -ne $pkg.version) {
            $allOk = $false
            break
        }
    }
    if ($allOk -and
        (Test-Path -LiteralPath (Join-Path $DestinationDir "Map\Teyvat")) -and
        (Test-Path -LiteralPath (Join-Path $DestinationDir "Model\PaddleOCR\Det\V6")) -and
        (Test-Path -LiteralPath (Join-Path $DestinationDir "Config\Pick"))) {
        $manifestMatches = $true
    }
}

function Test-GameTaskComplete([string]$AssetsRoot) {
    $required = @(
        "GameTask\AutoTrackPath\Assets\tp.json",
        "GameTask\AutoLeyLineOutcrop\Assets\config.json",
        "GameTask\AutoLeyLineOutcrop\Assets\pathing",
        "GameTask\AutoBoss\Assets\Pathing",
        "GameTask\Common\Element\Assets\Json\冒险家协会_蒙德.json"
    )
    foreach ($rel in $required) {
        if (-not (Test-Path -LiteralPath (Join-Path $AssetsRoot $rel))) {
            return $false
        }
    }
    return $true
}

function Sync-GameTaskSubset {
    param(
        [string]$SourceRoot,
        [string]$DestAssetsRoot,
        [bool]$ForceCopy
    )
    if (-not $ForceCopy -and (Test-GameTaskComplete -AssetsRoot $DestAssetsRoot)) {
        Write-Host "[OK] GameTask assets already present under $(Join-Path $DestAssetsRoot 'GameTask')"
        return
    }
    if ([string]::IsNullOrWhiteSpace($SourceRoot)) {
        $defaultSource = Join-Path (Split-Path -Parent $RepoRoot) "better-genshin-impact\BetterGenshinImpact\GameTask"
        if (Test-Path -LiteralPath $defaultSource -PathType Container) {
            $SourceRoot = $defaultSource
        }
    }
    if ([string]::IsNullOrWhiteSpace($SourceRoot) -or -not (Test-Path -LiteralPath $SourceRoot -PathType Container)) {
        Write-Warning "assets/GameTask 不完整且未找到来源目录（可传 -GameTaskSourceDir <BetterGenshinImpact/GameTask>）。缺失将导致 AutoDomain/AutoLeyLine/AutoBoss/冒险家协会/MapMask 不可用或秘境列表为空。"
        return
    }

    $copied = 0
    foreach ($subDir in @("AutoBoss\Assets", "AutoLeyLineOutcrop\Assets")) {
        $src = Join-Path $SourceRoot $subDir
        if (Test-Path -LiteralPath $src -PathType Container) {
            foreach ($file in (Get-ChildItem -LiteralPath $src -Recurse -File)) {
                $rel = $file.FullName.Substring($SourceRoot.Length).TrimStart('\', '/')
                $destFile = Join-Path (Join-Path $DestAssetsRoot "GameTask") $rel
                $destParent = Split-Path -Parent $destFile
                if (-not (Test-Path -LiteralPath $destParent -PathType Container)) {
                    New-Item -ItemType Directory -Force -Path $destParent | Out-Null
                }
                Copy-Item -LiteralPath $file.FullName -Destination $destFile -Force
                $copied++
            }
        }
    }

    $tpSrc = Join-Path $SourceRoot "AutoTrackPath\Assets\tp.json"
    if (Test-Path -LiteralPath $tpSrc -PathType Leaf) {
        $tpDest = Join-Path $DestAssetsRoot "GameTask\AutoTrackPath\Assets\tp.json"
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $tpDest) | Out-Null
        Copy-Item -LiteralPath $tpSrc -Destination $tpDest -Force
        $copied++
    }

    $guildSrcDir = Join-Path $SourceRoot "Common\Element\Assets\Json"
    if (Test-Path -LiteralPath $guildSrcDir -PathType Container) {
        $guildDestDir = Join-Path $DestAssetsRoot "GameTask\Common\Element\Assets\Json"
        New-Item -ItemType Directory -Force -Path $guildDestDir | Out-Null
        foreach ($file in (Get-ChildItem -LiteralPath $guildSrcDir -Filter "冒险家协会_*.json" -File)) {
            Copy-Item -LiteralPath $file.FullName -Destination (Join-Path $guildDestDir $file.Name) -Force
            $copied++
        }
    }

    Write-Host "[OK] Synced GameTask subset ($copied files) <- $SourceRoot"
    if (-not (Test-GameTaskComplete -AssetsRoot $DestAssetsRoot)) {
        Write-Warning "GameTask 同步后仍缺少关键文件，请检查来源目录: $SourceRoot"
    }
}

function Ensure-OcrV6TinyModels {
    param(
        [string]$AssetsRoot,
        [bool]$DisableDownload
    )
    $files = @(
        [ordered]@{
            rel    = "Model\PaddleOCR\Det\V6\PP-OCRv6_tiny_det_infer\slim.onnx"
            url    = "https://huggingface.co/PaddlePaddle/PP-OCRv6_tiny_det_onnx/resolve/2ba1506c0380b8f0b03dd142459aac66d4421f6c/inference.onnx"
            sha256 = "193bab7a04fca699a6c82e6abb5b81bdb28177f0abd4062552b04908dafb19f8"
        },
        [ordered]@{
            rel    = "Model\PaddleOCR\Det\V6\PP-OCRv6_tiny_det_infer\inference.yml"
            url    = "https://huggingface.co/PaddlePaddle/PP-OCRv6_tiny_det_onnx/resolve/2ba1506c0380b8f0b03dd142459aac66d4421f6c/inference.yml"
            sha256 = "3ac018be6f97499a08faa3bbdeb33640968d9307f6736d152902747a9f259593"
        },
        [ordered]@{
            rel    = "Model\PaddleOCR\Rec\V6\PP-OCRv6_tiny_rec_infer\slim.onnx"
            url    = "https://huggingface.co/PaddlePaddle/PP-OCRv6_tiny_rec_onnx/resolve/2612ab37152ae0a677521bae4e1e3d4fb4cf7c30/inference.onnx"
            sha256 = "9ef676d6ed3c88256a2d92c640c44f25b0c40947e111b14b8be8f594091563e6"
        },
        [ordered]@{
            rel    = "Model\PaddleOCR\Rec\V6\PP-OCRv6_tiny_rec_infer\inference.yml"
            url    = "https://huggingface.co/PaddlePaddle/PP-OCRv6_tiny_rec_onnx/resolve/2612ab37152ae0a677521bae4e1e3d4fb4cf7c30/inference.yml"
            sha256 = "66170210bad538e83fff3c4a3867e547d6bf20b50d64b20347c4b913f3034ea1"
        }
    )

    foreach ($item in $files) {
        $dest = Join-Path $AssetsRoot $item.rel
        $needDownload = $true
        if (Test-Path -LiteralPath $dest -PathType Leaf) {
            $existingHash = (Get-FileHash -LiteralPath $dest -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($existingHash -eq $item.sha256) {
                $needDownload = $false
            } else {
                Write-Warning "PP-OCRv6_tiny 文件哈希不匹配: $dest (got=$existingHash expected=$($item.sha256))"
            }
        }
        if (-not $needDownload) {
            continue
        }
        if ($DisableDownload) {
            throw "缺少或校验失败必需的 PP-OCRv6_tiny 模型（已指定 -NoDownload）: $dest"
        }
        $parent = Split-Path -Parent $dest
        if (-not (Test-Path -LiteralPath $parent -PathType Container)) {
            New-Item -ItemType Directory -Force -Path $parent | Out-Null
        }
        $tmpFile = "$dest.download"
        try {
            Write-Host "[DOWNLOAD] $($item.rel) <- $($item.url)"
            Invoke-WebRequest -Uri $item.url -OutFile $tmpFile -TimeoutSec 60
            $dlHash = (Get-FileHash -LiteralPath $tmpFile -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($dlHash -ne $item.sha256) {
                throw "PP-OCRv6_tiny 下载文件 SHA256 校验失败: $($item.rel) (got=$dlHash expected=$($item.sha256))"
            }
            Move-Item -LiteralPath $tmpFile -Destination $dest -Force
        } finally {
            Remove-Item -LiteralPath $tmpFile -Force -ErrorAction SilentlyContinue
        }
    }
    Write-Host "[OK] PP-OCRv6_tiny models verified (4/4 files SHA-256 OK)"
}

if ($manifestMatches) {
    Write-Host "[OK] NuGet assets in $DestinationDir already match target versions:"
    foreach ($pkg in $packages) {
        Write-Host "  - $($pkg.id) $($pkg.version)"
    }
    Ensure-OcrV6TinyModels -AssetsRoot $DestinationDir -DisableDownload $NoDownload.IsPresent
    if (-not $SkipGameTask) {
        Sync-GameTaskSubset -SourceRoot $GameTaskSourceDir -DestAssetsRoot $DestinationDir -ForceCopy $Force.IsPresent
    }
    return
}

$synced = @()
foreach ($pkg in $packages) {
    $srcAssets = Ensure-NuGetPackageContent -PackageId $pkg.id -Version $pkg.version -CacheRoot $cacheRoot -Feed $NuGetFeed -DisableDownload $NoDownload.IsPresent
    $files = Get-ChildItem -LiteralPath $srcAssets -Recurse -File
    foreach ($file in $files) {
        $rel = $file.FullName.Substring($srcAssets.Length).TrimStart('\', '/')
        # Preserve repo-managed index.json / Templates / fonts / icons if any future NuGet package ships them.
        if ($rel -eq "index.json" -or $rel.StartsWith("Templates\") -or $rel.StartsWith("Templates/")) {
            continue
        }
        $destFile = Join-Path $DestinationDir $rel
        $destParent = Split-Path -Parent $destFile
        if (-not (Test-Path -LiteralPath $destParent -PathType Container)) {
            New-Item -ItemType Directory -Force -Path $destParent | Out-Null
        }
        Copy-Item -LiteralPath $file.FullName -Destination $destFile -Force
    }
    Write-Host "[OK] Synced $($pkg.id) $($pkg.version) ($($files.Count) files) -> $DestinationDir"
    $synced += [ordered]@{
        id         = $pkg.id
        version    = $pkg.version
        file_count = $files.Count
        source     = $srcAssets
    }
}

$manifestObj = [ordered]@{
    schema      = 1
    synced_at   = (Get-Date).ToString("o")
    nuget_cache = $cacheRoot
    packages    = $synced
}
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)
[System.IO.File]::WriteAllText($manifestPath, (($manifestObj | ConvertTo-Json -Depth 4) + "`r`n"), $utf8NoBom)
Write-Host "[OK] Wrote manifest $manifestPath"

Ensure-OcrV6TinyModels -AssetsRoot $DestinationDir -DisableDownload $NoDownload.IsPresent
if (-not $SkipGameTask) {
    Sync-GameTaskSubset -SourceRoot $GameTaskSourceDir -DestAssetsRoot $DestinationDir -ForceCopy $Force.IsPresent
}
