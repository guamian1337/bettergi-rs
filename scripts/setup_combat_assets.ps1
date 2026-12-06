param(
    [string]$SourceDir = "",
    [string]$DestinationDir = ""
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($DestinationDir)) {
    $DestinationDir = Join-Path $RepoRoot "assets\Model\Common"
}
$models = [ordered]@{
    "avatar_side_classify_sim.onnx" = @(
        "eed6a4681c000ef81dd378fc6379955bf841ee3e3e0503ac90876281e91eeeb6",
        "8a9e3a13912da0696d1e379a2cc9fa39a7b163f9461553e547b2c1075618096b"
    )
    "e_classify_sim.onnx" = @("9dc03bc2295ca590a064ab8bd7549a14c4297adcb44bd40961b094875b6a4b19")
    "q_classify_sim.onnx" = @("da21c5e7eb65709d3cff0ce250c3da74bd8ffd08034da8ee9c93bc8a3ab3c612")
}

New-Item -ItemType Directory -Path $DestinationDir -Force | Out-Null
foreach ($name in $models.Keys) {
    $destination = Join-Path $DestinationDir $name
    $source = if ([string]::IsNullOrWhiteSpace($SourceDir)) { $destination } else { Join-Path $SourceDir $name }
    if (-not (Test-Path -LiteralPath $source -PathType Leaf)) {
        throw "缺少战斗模型: $source"
    }
    $hash = (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($models[$name] -notcontains $hash) {
        throw "战斗模型哈希不受支持: $source SHA256=$hash"
    }
    if ($source -ne $destination) {
        Copy-Item -LiteralPath $source -Destination $destination -Force
    }
    Write-Host "$name SHA256=$hash"
}
