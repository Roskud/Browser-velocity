# Test helper for the "options page opens as a tab" fix in Velocity Browser.
# It shows which velocity.exe is running (and whether it is the CI build of
# commit f25ee5b), waits while you do the test, then writes the log lines that
# appeared during the test to one text report on the Desktop.
# It does not read cookies, passwords or browsing data. Log lines can contain
# web addresses, so check the report before sending it.
#
# Run from PowerShell:
#   powershell -ExecutionPolicy Bypass -File .\test-options-page.ps1

$ErrorActionPreference = "Continue"
$me = $env:USERNAME
$stamp = Get-Date -Format "yyyyMMdd-HHmmss"
$desktop = [Environment]::GetFolderPath("Desktop")
$report = Join-Path $desktop ("velocity-options-test-" + $stamp + ".txt")
$script:lines = New-Object System.Collections.Generic.List[string]

# SHA-256 of velocity.exe in the CI artifacts (velocity-browser-windows-x64):
# commit f25ee5b (run 46712544940) and commit bc9eae6 (run 46738365091).
$ciHashes = @{
    "bedf2cd678e412dde32d9c3feb4d82b286e7bb09e23f3d67752b71bd74bea022" = "f25ee5b"
    "320e1487b5bd8c77b803b39c44138d568be8bbc9e2a74f6f62fed5ab646ef017" = "bc9eae6"
}

function Say([string]$text) {
    $script:lines.Add($text)
    Write-Host $text
}

# Hides the Windows user name in every line that is written down.
function Clean([string]$text) {
    if ($null -eq $text) { return "" }
    if ($me) { return $text.Replace($me, "<user>") }
    return $text
}

function Describe-Exe([string]$path) {
    $item = Get-Item -LiteralPath $path
    $hash = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLower()
    Say (Clean ("  path: " + $path))
    Say ("  file version: " + $item.VersionInfo.FileVersion + ", size: " + $item.Length + " bytes, modified: " + $item.LastWriteTime)
    Say ("  sha256: " + $hash)
    if ($ciHashes.ContainsKey($hash)) {
        Say ("  result: SAME as the CI build of commit " + $ciHashes[$hash])
    } else {
        Say "  result: NOT one of the CI builds (f25ee5b, bc9eae6); an older or other build"
    }
}

Say "=== 1. Which velocity.exe is running ==="
$running = @(Get-Process -Name velocity -ErrorAction SilentlyContinue)
Say ("velocity processes running: " + $running.Count)
if ($running.Count -eq 0) {
    Say "Velocity is not running. Start the build you want to test, then run this script again."
    Read-Host "Press Enter to close"
    exit 1
}
$seenPaths = @{}
foreach ($proc in $running) {
    $path = $null
    try { $path = $proc.Path } catch { }
    if ($path -and -not $seenPaths.ContainsKey($path)) {
        $seenPaths[$path] = $true
        Describe-Exe $path
    }
}

$log = Join-Path $env:LOCALAPPDATA "Velocity Browser\logs\velocity.log"
Say ""
Say "=== 2. Log before the test ==="
$before = 0
if (Test-Path -LiteralPath $log) {
    $before = @(Get-Content -LiteralPath $log -Encoding UTF8).Count
    Say (Clean ("log: " + $log + ", lines so far: " + $before))
} else {
    Say (Clean ("no log file yet at " + $log + "; it is read again after the test"))
}

Write-Host ""
Write-Host "=== 3. Do the test in Velocity ==="
Write-Host "A. Open a normal https site, for example https://example.com (not a new tab and not a velocity:// page)."
Write-Host "B. Click the Cookie-Editor icon in the toolbar, then its options button (See All Options)."
Write-Host "C. Wait a few seconds and note what opened: a new tab, a separate window with an error, or nothing."
Write-Host "D. Optional: on the velocity://extensions page, press the options button of an extension and note the result."
Write-Host ""
$what = Read-Host "When done, describe in one line what opened, then press Enter"
Say (Clean ("What the tester saw: " + $what))

Say ""
Say "=== 4. Log lines written during the test ==="
if (Test-Path -LiteralPath $log) {
    $all = @(Get-Content -LiteralPath $log -Encoding UTF8)
    $fresh = @()
    if ($all.Count -gt $before) { $fresh = @($all | Select-Object -Skip $before) }
    $pattern = "window|popup|option|edge://|chrome://|extension|navigat|NewWindow|dialog|file|error|fail|ERR|WARN"
    $hits = @($fresh | Where-Object { $_ -match $pattern })
    $shown = @($hits | Select-Object -First 300)
    foreach ($line in $shown) { Say (Clean ("  " + $line)) }
    Say ("(" + $shown.Count + " of " + $hits.Count + " matching new lines shown; " + $fresh.Count + " new lines in total)")
} else {
    Say "no log file"
}

$script:lines | Out-File -FilePath $report -Encoding UTF8
Write-Host ""
Write-Host ("Report written to: " + $report)
Write-Host "Check it for anything personal (log lines can contain web addresses), then send its text."
Read-Host "Press Enter to close"
