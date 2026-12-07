param(
    [Parameter(Mandatory = $true)]
    [ValidateSet('Stop', 'Wait')]
    [string] $Action,
    [Parameter(Mandatory = $true)]
    [string] $ExecutablePath,
    [int] $TimeoutSeconds = 180
)

$ErrorActionPreference = 'Stop'
$checkExecutable = [System.IO.Path]::GetFullPath($ExecutablePath)
if ([System.IO.Path]::GetFileName($checkExecutable) -ne 'velocity.exe') {
    throw 'The check executable must be velocity.exe'
}

# A self-hosted runner shares a desktop with other browser installations.
# Match the complete executable path, including CEF subprocesses and the
# unelevated copy, rather than killing or waiting for every velocity.exe.
$deadline = [DateTime]::UtcNow.AddSeconds($TimeoutSeconds)
do {
    $running = @(Get-CimInstance Win32_Process -Filter "Name='velocity.exe'" |
        Where-Object { $_.ExecutablePath -and $_.ExecutablePath -eq $checkExecutable })
    if ($running.Count -eq 0) {
        exit 0
    }
    if ($Action -eq 'Stop') {
        foreach ($browserProcess in $running) {
            Stop-Process -Id $browserProcess.ProcessId -Force -ErrorAction SilentlyContinue
        }
    }
    Start-Sleep -Milliseconds 250
} while ([DateTime]::UtcNow -lt $deadline)

throw "CEF check processes did not exit within $TimeoutSeconds seconds: $checkExecutable"
