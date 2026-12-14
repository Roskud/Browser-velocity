# Check that a delta update opens a real browser window, then let its
# test process tree exit before the uninstall test starts.
param(
    [Parameter(Mandatory)][string]$Executable,
    [Parameter(Mandatory)][datetime]$StartedAfter
)
$ErrorActionPreference = 'Stop'
$watch = [Diagnostics.Stopwatch]::StartNew()
function Get-RelaunchedProcess {
    Get-Process -Name velocity -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -eq $Executable -and $_.StartTime -ge $StartedAfter }
}

# Only the disposable installation on a clean Windows runner is in scope.
# A forced exit of a worker alone looks like a crash to its supervisor.
# Stop the root first, including its descendants, then await every exit.
$root = Get-RelaunchedProcess | Sort-Object StartTime | Select-Object -First 1
if (!$root) { throw 'No browser process survived the update.' }
while ($watch.Elapsed.TotalSeconds -lt 60) {
    $running = @(Get-RelaunchedProcess)
    # Wait for the worker's existing readiness event (toolbar initialized
    # and session saved), not merely a transient startup window.
    $ready = $false
    $channels = Get-ChildItem -LiteralPath ([IO.Path]::GetTempPath()) -Directory -Filter "velocity-supervisor-$($root.Id)-*"
    foreach ($channel in $channels) {
        $signal = $null
        if ([Threading.EventWaitHandle]::TryOpenExisting("Local\$($channel.Name)-ready", [ref]$signal)) {
            try { $ready = $signal.WaitOne(0) } finally { $signal.Dispose() }
            if ($ready) { break }
        }
    }
    if ($ready -and $running.Where({ $_.MainWindowHandle -ne 0 }).Count) {
        Write-Host "Updated browser opened a window in process tree $($root.Id)"
        try { $root.Kill($true) } catch {}
        $teardown = [Diagnostics.Stopwatch]::StartNew()
        while ($teardown.Elapsed.TotalSeconds -lt 15) {
            $left = @(Get-RelaunchedProcess)
            if (!$left.Count) {
                return
            }
            foreach ($process in $left) {
                try {
                    if (!$process.HasExited) {
                        $process.Kill($true)
                    }
                } catch {}
            }
            foreach ($process in $left) {
                try {
                    if (!$process.HasExited) {
                        [void]$process.WaitForExit(1000)
                    }
                } catch {}
            }
        }
        $left = @(Get-RelaunchedProcess)
        if ($left.Count) { throw "Browser still running after teardown: $($left.Id -join ',')" }
        return
    }
    if ($root.WaitForExit(250)) { throw 'Browser exited before showing a window.' }
}
throw 'Updated browser did not open a window.'
