param(
    [Parameter(Mandatory = $false)]
    [string]$ProcessName = "bettergi",

    [Parameter(Mandatory = $false)]
    [int]$TargetPid = 0,

    [Parameter(Mandatory = $false)]
    [string]$OutFile = "mem_bettergi.etl",

    [Parameter(Mandatory = $false)]
    [switch]$VirtualOnly,

    [Parameter(Mandatory = $false)]
    [switch]$ValidateOnly
)

$ErrorActionPreference = "Stop"

# Resolve target PID if not specified
if ($TargetPid -le 0) {
    if ($ValidateOnly) {
        $TargetPid = 1234
    } else {
        $proc = Get-Process -Name $ProcessName -ErrorAction SilentlyContinue | Select-Object -First 1
        if (-not $proc) {
            Write-Error "Process '$ProcessName' is not running. Start bettergi.exe first, or pass -TargetPid <pid>."
            exit 1
        }
        $TargetPid = $proc.Id
    }
}

$tempWprp = Join-Path $env:TEMP "wpr-bettergi-mem-$TargetPid.wprp"

if ($VirtualOnly) {
    $profileName = "BetterGI.MemVirt"
    $wprpXml = @"
<?xml version="1.0" encoding="utf-8"?>
<WindowsPerformanceRecorder Version="1.0" Author="BetterGI-RS" Company="BetterGI">
  <Profiles>
    <SystemCollector Id="SystemCollector_Mem" Name="NT Kernel Logger">
      <BufferSize Value="1024" />
      <Buffers Value="64" />
    </SystemCollector>
    <SystemProvider Id="SystemProvider_VirtualAlloc">
      <Keywords>
        <Keyword Value="CpuConfig" />
        <Keyword Value="ProcessThread" />
        <Keyword Value="Loader" />
        <Keyword Value="VirtualAllocation" />
        <Keyword Value="MemoryInfo" />
        <Keyword Value="MemoryInfoWS" />
      </Keywords>
      <Stacks>
        <Stack Value="VirtualAllocation" />
      </Stacks>
    </SystemProvider>
    <Profile Id="$profileName.Verbose.File" Name="$profileName" Description="VirtualAllocation tracing for PID $TargetPid" LoggingMode="File" DetailLevel="Verbose">
      <Collectors>
        <SystemCollectorId Value="SystemCollector_Mem">
          <SystemProviderId Value="SystemProvider_VirtualAlloc" />
        </SystemCollectorId>
      </Collectors>
    </Profile>
  </Profiles>
</WindowsPerformanceRecorder>
"@
} else {
    $profileName = "BetterGI.Mem"
    $wprpXml = @"
<?xml version="1.0" encoding="utf-8"?>
<WindowsPerformanceRecorder Version="1.0" Author="BetterGI-RS" Company="BetterGI">
  <Profiles>
    <SystemCollector Id="SystemCollector_Mem" Name="NT Kernel Logger">
      <BufferSize Value="1024" />
      <Buffers Value="64" />
    </SystemCollector>
    <HeapEventCollector Id="HeapCollector_BetterGI" Name="WPR Internal Heap Collector">
      <BufferSize Value="1024" />
      <Buffers Value="64" />
    </HeapEventCollector>
    <SystemProvider Id="SystemProvider_Mem">
      <Keywords>
        <Keyword Value="CpuConfig" />
        <Keyword Value="ProcessThread" />
        <Keyword Value="Loader" />
        <Keyword Value="VirtualAllocation" />
        <Keyword Value="MemoryInfo" />
        <Keyword Value="MemoryInfoWS" />
      </Keywords>
      <Stacks>
        <Stack Value="VirtualAllocation" />
        <Stack Value="HeapAllocation" />
        <Stack Value="HeapReallocation" />
      </Stacks>
    </SystemProvider>
    <HeapEventProvider Id="HeapEventProvider_BetterGI">
      <HeapProcessIds Operation="Set">
        <HeapProcessId Value="$TargetPid" />
      </HeapProcessIds>
    </HeapEventProvider>
    <Profile Id="$profileName.Verbose.File" Name="$profileName" Description="Heap + VirtualAllocation for PID $TargetPid" LoggingMode="File" DetailLevel="Verbose">
      <Collectors>
        <SystemCollectorId Value="SystemCollector_Mem">
          <SystemProviderId Value="SystemProvider_Mem" />
        </SystemCollectorId>
        <HeapEventCollectorId Value="HeapCollector_BetterGI">
          <HeapEventProviders>
            <HeapEventProviderId Value="HeapEventProvider_BetterGI" />
          </HeapEventProviders>
        </HeapEventCollectorId>
      </Collectors>
    </Profile>
  </Profiles>
</WindowsPerformanceRecorder>
"@
}

Set-Content -Path $tempWprp -Value $wprpXml -Encoding UTF8

if ($ValidateOnly) {
    try {
        wpr -profiledetails "$tempWprp!$profileName"
        exit $LASTEXITCODE
    } finally {
        Remove-Item -Path $tempWprp -Force -ErrorAction SilentlyContinue
    }
}

Write-Host "Target PID: $TargetPid ($ProcessName)"
Write-Host "Generated profile: $tempWprp"
Write-Host "Starting WPR ($profileName) -> $OutFile ..."
Write-Host "Tip: For unified Rust+C++ Heap stacks, build with: cargo build --release --features sys-alloc"
wpr -start "$tempWprp!$profileName" -filemode
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}

try {
    Read-Host "Recording... Reproduce memory growth in BetterGI, then press Enter to stop"
} finally {
    Write-Host "Stopping WPR and writing $OutFile ..."
    wpr -stop "$OutFile"
    Remove-Item -Path $tempWprp -Force -ErrorAction SilentlyContinue
}
Write-Host "Done. Open '$OutFile' in WPA (wpa.exe), add local PDB symbol path (target\release), and filter Type=AIFO."
