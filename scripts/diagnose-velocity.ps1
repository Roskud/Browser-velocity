# Read-only diagnostics for Velocity Browser: versions, extension manifests
# (only the options and popup pages), and log lines about windows, options
# pages and file dialogs. It writes one text report to the Desktop and prints
# it. It does not read cookies, passwords, history or browsing data, and it
# changes nothing except that report and a temporary folder it removes.
#
# Run from PowerShell:
#   powershell -ExecutionPolicy Bypass -File .\diagnose-velocity.ps1
# Optional: -Exe "C:\path\to\velocity.exe"   -SkipEngineCheck

param(
    [string]$Exe = "",
    [switch]$SkipEngineCheck
)

$ErrorActionPreference = "Continue"
$me = $env:USERNAME
$stamp = Get-Date -Format "yyyyMMdd-HHmmss"
$desktop = [Environment]::GetFolderPath("Desktop")
$report = Join-Path $desktop ("velocity-diagnose-" + $stamp + ".txt")
$script:lines = New-Object System.Collections.Generic.List[string]

function Say([string]$text) {
    $script:lines.Add($text)
    Write-Host $text
}

function Section([string]$title) {
    Say ""
    Say ("=== " + $title + " ===")
}

# Hides the Windows user name in every line that is written down.
function Clean([string]$text) {
    if ($null -eq $text) { return "" }
    if ($me) { return $text.Replace($me, "<user>") }
    return $text
}

Section "Windows"
Say ("date: " + (Get-Date).ToString("u"))
$os = Get-CimInstance Win32_OperatingSystem
Say ("os: " + $os.Caption + " " + $os.Version + " (build " + $os.BuildNumber + ")")
Say ("powershell: " + $PSVersionTable.PSVersion.ToString())

Section "WebView2 Runtime"
$client = "{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"
$webviewFound = $false
$webviewKeys = @(
    "HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\$client",
    "HKLM:\SOFTWARE\Microsoft\EdgeUpdate\Clients\$client",
    "HKCU:\Software\Microsoft\EdgeUpdate\Clients\$client"
)
foreach ($key in $webviewKeys) {
    $pv = (Get-ItemProperty -Path $key -Name pv -ErrorAction SilentlyContinue).pv
    if ($pv) {
        Say ("version: " + $pv + " (registry " + $key + ")")
        $webviewFound = $true
        break
    }
}
if (-not $webviewFound) { Say "not found in the registry" }

Section "Velocity install"
$candidates = @()
if ($Exe) { $candidates += $Exe }
$candidates += (Join-Path $env:LOCALAPPDATA "Programs\Velocity Browser\velocity.exe")
$candidates += (Join-Path $env:ProgramFiles "Velocity Browser\velocity.exe")
$exePath = $null
foreach ($candidate in $candidates) {
    if ($candidate -and (Test-Path -LiteralPath $candidate)) {
        $exePath = $candidate
        break
    }
}
if ($exePath) {
    $item = Get-Item -LiteralPath $exePath
    $info = $item.VersionInfo
    Say (Clean ("file: " + $exePath))
    Say ("file version: " + $info.FileVersion + ", product version: " + $info.ProductVersion)
    Say ("size: " + $item.Length + " bytes, modified: " + $item.LastWriteTime)
} else {
    Say "velocity.exe not found in the default folders (pass -Exe to point at it)"
}
$uninstall = Get-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\VelocityBrowser" -ErrorAction SilentlyContinue
if ($uninstall) {
    Say ("installed entry: " + $uninstall.DisplayName + " " + $uninstall.DisplayVersion)
} else {
    Say "no uninstall entry (portable copy, or not installed)"
}

Section "Running"
$running = @(Get-Process -Name velocity -ErrorAction SilentlyContinue)
Say ("velocity processes: " + $running.Count)

$data = Join-Path $env:LOCALAPPDATA "Velocity Browser"

Section "Data folder (folder names only)"
if (Test-Path -LiteralPath $data) {
    Say (Clean ("data folder: " + $data))
    Get-ChildItem -LiteralPath $data -Directory -ErrorAction SilentlyContinue | ForEach-Object {
        Say ("  " + $_.Name)
    }
} else {
    Say "no data folder yet"
}

Section "Extension manifests (name, version, options and popup pages)"
if (Test-Path -LiteralPath $data) {
    $manifests = @(Get-ChildItem -LiteralPath $data -Recurse -Filter manifest.json -File -ErrorAction SilentlyContinue)
    Say ("manifest files found: " + $manifests.Count + " (first 50 shown)")
    $shown = 0
    foreach ($file in $manifests) {
        $shown++
        if ($shown -gt 50) { break }
        Say (Clean ("  " + $file.FullName.Substring($data.Length)))
        try {
            $json = Get-Content -LiteralPath $file.FullName -Raw -Encoding UTF8 | ConvertFrom-Json
            Say ("    name: " + $json.name + ", version: " + $json.version + ", manifest_version: " + $json.manifest_version)
            Say ("    options_page: " + $json.options_page + ", options_ui.page: " + $json.options_ui.page)
            $popup = $null
            if ($json.action) { $popup = $json.action.default_popup }
            if (-not $popup -and $json.browser_action) { $popup = $json.browser_action.default_popup }
            if (-not $popup -and $json.page_action) { $popup = $json.page_action.default_popup }
            Say ("    popup: " + $popup)
        } catch {
            Say ("    could not read this manifest: " + $_.Exception.Message)
        }
    }
} else {
    Say "no data folder, so no extensions are installed here"
}

Section "Log lines about windows, options pages and file dialogs"
$log = Join-Path $data "logs\velocity.log"
if (Test-Path -LiteralPath $log) {
    $pattern = "NewWindow|new window|popup|option|edge://|file.?dialog|file_access|dialog|FocusLost|extension|ERR|WARN|error"
    $hits = @(Select-String -LiteralPath $log -Pattern $pattern -ErrorAction SilentlyContinue)
    $tail = @($hits | Select-Object -Last 150)
    foreach ($hit in $tail) {
        Say (Clean ("  " + $hit.Line))
    }
    Say ("(" + $tail.Count + " of " + $hits.Count + " matching lines shown; the log may be larger)")
} else {
    Say ("no log file at " + (Clean $log))
}

if ($exePath -and -not $SkipEngineCheck) {
    Section "Engine check (velocity.exe --diagnose, temporary data folder)"
    $temp = Join-Path $env:TEMP ("velocity-diagnose-" + $stamp)
    New-Item -ItemType Directory -Path $temp -Force | Out-Null
    $process = Start-Process -FilePath $exePath -ArgumentList @("--diagnose", "--user-data-dir", $temp) -PassThru -WindowStyle Hidden
    $finished = $process.WaitForExit(90000)
    if (-not $finished) {
        $process.Kill()
        Say "did not finish within 90 seconds"
    } else {
        Say ("exit code: " + $process.ExitCode)
    }
    $diagnoseFile = Join-Path $temp "diagnose.json"
    if (Test-Path -LiteralPath $diagnoseFile) {
        Say (Clean (Get-Content -LiteralPath $diagnoseFile -Raw))
    } else {
        Say "no diagnose.json was written"
    }
    Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
}

$script:lines | Out-File -FilePath $report -Encoding UTF8
Write-Host ""
Write-Host ("Report written to: " + $report)
Write-Host "Open it, check it for anything personal, and send its text."
