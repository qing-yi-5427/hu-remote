# Measure a single LAN peer independently of any active Hu session.
# Only local elapsed time and echo duration are saved.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$ComputerName,
    [Parameter(Mandatory)][string]$OutputPath,
    [ValidateRange(5,120)][int]$Seconds = 30
)
$ErrorActionPreference = 'Stop'
if (Test-Path -LiteralPath $OutputPath) { throw 'Output already exists.' }
$ip = [System.Net.Dns]::GetHostAddresses($ComputerName) |
    Where-Object AddressFamily -eq InterNetwork | Select-Object -First 1
if (-not $ip) { throw 'No IPv4 address for this peer.' }
$bytes = $ip.GetAddressBytes()
if (-not ($bytes[0] -eq 10 -or ($bytes[0] -eq 172 -and $bytes[1] -ge 16 -and $bytes[1] -le 31) -or
    ($bytes[0] -eq 192 -and $bytes[1] -eq 168) -or $bytes[0] -eq 127)) {
    throw 'Use the same private IPv4 LAN peer as the Studio test.'
}
$sender = [System.Net.NetworkInformation.Ping]::new()
$rows = [System.Collections.Generic.List[object]]::new()
$timer = [System.Diagnostics.Stopwatch]::StartNew()
try {
    while ($timer.Elapsed.TotalSeconds -lt $Seconds) {
        $reply = $sender.Send($ip, 800)
        $end = $timer.Elapsed.TotalMilliseconds
        $rtt = if ($reply.Status -eq 'Success') { $reply.RoundtripTime } else { $null }
        $rows.Add([pscustomobject]@{end_ms = [Math]::Round($end, 4); rtt_ms = $rtt})
        [System.Threading.Thread]::Sleep(25)
    }
} finally {
    $sender.Dispose()
}
$output = [System.IO.Path]::GetFullPath($OutputPath, $PWD.Path)
$stream = [System.IO.File]::Open($output, 'CreateNew', 'Write', 'None')
try {
    $data = [System.Text.Encoding]::UTF8.GetBytes((ConvertTo-Json -InputObject $rows -Compress))
    $stream.Write($data, 0, $data.Length)
} finally {
    $stream.Dispose()
}
Write-Output "Saved $($rows.Count) echo observations."
