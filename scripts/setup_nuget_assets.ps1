param(
    [string]$DestinationDir = "",
    [string]$CsprojPath = "",
    [string]$MapVersion = "",
    [string]$ModelVersion = "",
    [string]$OtherVersion = "",
    [string]$NuGetFeed = "https://api.nuget.org/v3-flatcontainer",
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
        version = if (-not [string]::IsNullOrWhiteSpace($OtherVersion)) { $OtherVersion } elseif ($csprojVersions["bettergi.assets.other"]) { $csprojVersions["bettergi.assets.other"] } else { "1.0.31" }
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

if ($manifestMatches) {
    Write-Host "[OK] NuGet assets in $DestinationDir already match target versions:"
    foreach ($pkg in $packages) {
        Write-Host "  - $($pkg.id) $($pkg.version)"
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
$manifestObj | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $manifestPath -Encoding UTF8
Write-Host "[OK] Wrote manifest $manifestPath"
