# Pass the prebuilt coop_server_runtime-*.exe from the lib test build.
# Example: .\scripts\approval-soak.ps1 -TestBinary .\target\debug\deps\coop_server_runtime-<hash>.exe
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$TestBinary,
    [ValidateRange(1, 1000)][int]$Batches = 32,
    [ValidateRange(1, 1000)][int]$Rounds = 16,
    [ValidateRange(10, 3600)][int]$BatchTimeoutSeconds = 300
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$test = 'provider_execution::parent_wake::tests::approval_soak::approval_sqlite_soak'
$start = [System.Diagnostics.ProcessStartInfo]::new()
$start.FileName = (Get-Item -LiteralPath $TestBinary).FullName
$start.WorkingDirectory = Split-Path -Parent $PSScriptRoot
$start.Arguments = "--exact $test --nocapture --test-threads=1"
$start.UseShellExecute = $false
$start.CreateNoWindow = $true
$start.RedirectStandardOutput = $true
$start.EnvironmentVariables['COOP_APPROVAL_BATCHES'] = "$Batches"
$start.EnvironmentVariables['COOP_APPROVAL_ROUNDS'] = "$Rounds"

$child = [System.Diagnostics.Process]::new()
$child.StartInfo = $start
$started = $false
try {
    $started = $child.Start()
    if (!$started) { throw 'Could not start approval test' }
    $timer = [System.Diagnostics.Stopwatch]::StartNew()
    $deadline = $BatchTimeoutSeconds
    $peakHandles = $peakPrivate = $peakWorking = 0L
    $samples = $completed = $requests = 0
    $read = $child.StandardOutput.ReadLineAsync()
    while ($true) {
        if ($timer.Elapsed.TotalSeconds -ge $deadline) {
            throw "No batch completed within $BatchTimeoutSeconds seconds after batch $completed"
        }
        $ready = $read.Wait(100)
        if (!$child.HasExited) {
            try {
                $child.Refresh()
                $handles = [long]$child.HandleCount
                $privateBytes = $child.PrivateMemorySize64
                $working = $child.WorkingSet64
                $peakHandles = [Math]::Max($peakHandles, $handles)
                $peakPrivate = [Math]::Max($peakPrivate, $privateBytes)
                $peakWorking = [Math]::Max($peakWorking, $working)
                $samples++
            } catch [System.InvalidOperationException] {
                if (!$child.HasExited) { throw }
            }
        }
        if (!$ready) { continue }
        $line = $read.Result
        if ($null -eq $line) { break }
        if ($line -match 'approval-soak batch=(\d+)/(\d+) requests=(\d+) elapsed_ms=(\d+)') {
            $completed++
            $requests = [int]$Matches[3]
            if ([int]$Matches[1] -ne $completed -or [int]$Matches[2] -ne $Batches -or
                $requests -ne $completed * 4 * (5 * $Rounds + 1)) {
                throw "Inconsistent approval test progress - $line"
            }
            $deadline = $timer.Elapsed.TotalSeconds + $BatchTimeoutSeconds
            if ($samples -gt 0) {
                Write-Host ("{0} handles={1} privateMiB={2:N1} workingMiB={3:N1}" -f
                    $line, $handles, ($privateBytes / 1MB), ($working / 1MB))
            }
        } else {
            Write-Host $line
        }
        $read = $child.StandardOutput.ReadLineAsync()
    }
    if (!$child.WaitForExit(5000)) { throw 'Test did not exit after closing stdout' }
    if ($child.ExitCode -ne 0 -or $completed -ne $Batches -or $samples -eq 0) {
        throw "Approval test exit=$($child.ExitCode) batches=$completed/$Batches samples=$samples"
    }
    [pscustomobject]@{
        Batches = $completed
        Requests = $requests
        ElapsedSeconds = [Math]::Round($timer.Elapsed.TotalSeconds, 2)
        Samples = $samples
        SampledPeakHandles = $peakHandles
        SampledPeakPrivateMiB = [Math]::Round($peakPrivate / 1MB, 2)
        SampledPeakWorkingMiB = [Math]::Round($peakWorking / 1MB, 2)
    }
} finally {
    if ($started -and !$child.HasExited) {
        $child.Kill()
        $child.WaitForExit()
    }
    $child.Dispose()
}
