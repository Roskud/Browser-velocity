<#
.SYNOPSIS
Signs files of a Velocity Browser build with the certificate set up for the
build (Authenticode, SHA-256, RFC 3161 time stamp) and checks each signature.

.DESCRIPTION
How it signs is chosen by what the environment holds (in CI: the repository's
secrets; see docs/CODE_SIGNING.md):

  Azure Artifact Signing (formerly Trusted Signing): a certificate Microsoft
  issues to a publisher it has verified; the private key never leaves
  Microsoft's hardware.
    AZURE_SIGNING_ENDPOINT   https://<region>.codesigning.azure.net
    AZURE_SIGNING_ACCOUNT    the Artifact Signing account
    AZURE_SIGNING_PROFILE    its certificate profile
    AZURE_TENANT_ID, AZURE_CLIENT_ID, AZURE_CLIENT_SECRET
                             an app registration allowed to sign with it

  A certificate file: a certificate whose private key can be exported.
    SIGN_PFX_BASE64          the .pfx file in base64
    SIGN_PFX_PASSWORD        its password

With neither, nothing is signed. SIGN_TIMESTAMP_URL overrides the time stamp
server (by default Microsoft's for Artifact Signing, DigiCert's otherwise).

  sign-windows.ps1 -ShowMode              prints azure, pfx or none
  sign-windows.ps1 <file> [<file> ...]    signs each file, then checks it
  sign-windows.ps1 -Cleanup               removes what signing left on disk

-AllowUntrusted accepts a signature by a certificate Windows does not trust.
It exists for the build's own check of this script with a throwaway
certificate, on copies that are never published - never for a release.

The installer script calls this for the uninstaller and the installer
(`!uninstfinalize`, `!finalize`): it must exit with 0 only when the file is
signed and the signature checks out.
#>
[CmdletBinding()]
param(
    [switch] $ShowMode,
    [switch] $Cleanup,
    [switch] $AllowUntrusted,
    [Parameter(Position = 0, ValueFromRemainingArguments = $true)]
    [string[]] $Files
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

# The client of Artifact Signing for signtool, from NuGet, accepted only with
# this SHA-256 (taken from the package nuget.org serves for this version).
$ClientVersion = '1.0.151'
$ClientSha256 = '35375A4BC4E1102DA729FC3D8D9925F774C3BAAE6B8B7FF6398D948CA9AB0D8A'

$Work = Join-Path $(if ($env:RUNNER_TEMP) { $env:RUNNER_TEMP } else { [IO.Path]::GetTempPath() }) 'velocity-signing'

function Get-SigningMode {
    # @( ... ) around the whole pipeline: an empty result is an empty array.
    $azure = @(@($env:AZURE_SIGNING_ENDPOINT, $env:AZURE_SIGNING_ACCOUNT, $env:AZURE_SIGNING_PROFILE) |
        Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
    if ($azure.Count -eq 3) { return 'azure' }
    if ($azure.Count -gt 0) {
        throw 'Artifact Signing is set up only in part: AZURE_SIGNING_ENDPOINT, AZURE_SIGNING_ACCOUNT and AZURE_SIGNING_PROFILE are all needed'
    }
    if (-not [string]::IsNullOrWhiteSpace($env:SIGN_PFX_BASE64)) { return 'pfx' }
    return 'none'
}

function Invoke-WithRetry([scriptblock] $Action, [string] $What) {
    for ($attempt = 1; ; $attempt++) {
        try {
            return & $Action
        } catch {
            if ($attempt -ge 3) { throw }
            Write-Host "$What failed (attempt $attempt): $($_.Exception.Message); trying again"
            Start-Sleep -Seconds (10 * $attempt)
        }
    }
}

function Get-SignTool {
    $kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
    $candidates = Get-ChildItem -LiteralPath $kits -Filter 'signtool.exe' -Recurse -ErrorAction SilentlyContinue |
        Where-Object { $_.Directory.Name -eq 'x64' }
    $best = $candidates | Sort-Object -Descending -Property {
        $version = [version]'0.0'
        [void][version]::TryParse($_.Directory.Parent.Name, [ref]$version)
        $version
    } | Select-Object -First 1
    if (-not $best) { throw "signtool.exe (x64) was not found under ${kits}: the Windows SDK is needed" }
    return $best.FullName
}

function Get-ArtifactSigningClient {
    $dir = Join-Path $Work "artifact-signing-$ClientVersion"
    $dlib = Join-Path $dir 'bin\x64\Azure.CodeSigning.Dlib.dll'
    if (Test-Path -LiteralPath $dlib) { return $dlib }
    New-Item -ItemType Directory -Force -Path $Work | Out-Null
    $package = Join-Path $Work "artifact-signing-$ClientVersion.zip"
    $url = "https://api.nuget.org/v3-flatcontainer/microsoft.artifactsigning.client/$ClientVersion/microsoft.artifactsigning.client.$ClientVersion.nupkg"
    Invoke-WithRetry { Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $package } 'downloading the Artifact Signing client' | Out-Null
    $hash = (Get-FileHash -LiteralPath $package -Algorithm SHA256).Hash
    if ($hash -ne $ClientSha256) {
        Remove-Item -LiteralPath $package -Force
        throw "the Artifact Signing client package has SHA-256 $hash, not the pinned $ClientSha256"
    }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    # What an earlier, interrupted run left half unpacked goes first.
    if (Test-Path -LiteralPath $dir) { Remove-Item -LiteralPath $dir -Recurse -Force }
    [IO.Compression.ZipFile]::ExtractToDirectory($package, $dir)
    if (-not (Test-Path -LiteralPath $dlib)) { throw "the Artifact Signing client package has no $dlib" }
    return $dlib
}

function Get-ArtifactSigningMetadata {
    $endpoint = [uri]$env:AZURE_SIGNING_ENDPOINT.Trim()
    if ($endpoint.Scheme -ne 'https' -or -not $endpoint.Host.EndsWith('.codesigning.azure.net')) {
        throw 'AZURE_SIGNING_ENDPOINT must be the https address of the account''s region, ending in .codesigning.azure.net'
    }
    foreach ($name in 'AZURE_TENANT_ID', 'AZURE_CLIENT_ID', 'AZURE_CLIENT_SECRET') {
        if ([string]::IsNullOrWhiteSpace([Environment]::GetEnvironmentVariable($name))) {
            throw "$name is needed to sign with Artifact Signing"
        }
    }
    New-Item -ItemType Directory -Force -Path $Work | Out-Null
    $path = Join-Path $Work 'metadata.json'
    # Only the credential from the environment: nothing on a build machine
    # should try a browser login or a managed identity first.
    @{
        Endpoint               = $endpoint.AbsoluteUri.TrimEnd('/')
        CodeSigningAccountName = $env:AZURE_SIGNING_ACCOUNT.Trim()
        CertificateProfileName = $env:AZURE_SIGNING_PROFILE.Trim()
        ExcludeCredentials     = @(
            'ManagedIdentityCredential', 'WorkloadIdentityCredential', 'SharedTokenCacheCredential',
            'VisualStudioCredential', 'VisualStudioCodeCredential', 'AzureCliCredential',
            'AzurePowerShellCredential', 'AzureDeveloperCliCredential', 'InteractiveBrowserCredential'
        )
    } | ConvertTo-Json | ForEach-Object {
        # UTF-8 without a byte order mark, in every PowerShell.
        [IO.File]::WriteAllText($path, $_, [Text.UTF8Encoding]::new($false))
    }
    return $path
}

function Get-CertificateFile {
    New-Item -ItemType Directory -Force -Path $Work | Out-Null
    $path = Join-Path $Work 'certificate.pfx'
    if (-not (Test-Path -LiteralPath $path)) {
        [IO.File]::WriteAllBytes($path, [Convert]::FromBase64String($env:SIGN_PFX_BASE64.Trim()))
    }
    return $path
}

function Test-Signature([string] $File) {
    $signature = Get-AuthenticodeSignature -LiteralPath $File
    if (-not $signature.SignerCertificate) { throw "$File carries no signature" }
    if (-not $signature.TimeStamperCertificate) {
        throw "$File is signed without a time stamp: its signature would expire with the certificate"
    }
    if ($signature.Status -ne 'Valid' -and -not $AllowUntrusted) {
        throw "the signature of $File is not valid: $($signature.Status) - $($signature.StatusMessage)"
    }
    Write-Host ("signed: {0} by {1} ({2}, time stamp by {3})" -f $File, $signature.SignerCertificate.Subject,
        $signature.Status, $signature.TimeStamperCertificate.Subject)
}

if ($Cleanup) {
    if (Test-Path -LiteralPath $Work) { Remove-Item -LiteralPath $Work -Recurse -Force }
    return
}

$mode = Get-SigningMode
if ($ShowMode) {
    Write-Output $mode
    return
}
if (-not $Files) { throw 'no file to sign was named' }
if ($mode -eq 'none') { throw 'no signing certificate is set up (see docs/CODE_SIGNING.md)' }

$signtool = Get-SignTool
$timestamp = if ($env:SIGN_TIMESTAMP_URL) { $env:SIGN_TIMESTAMP_URL }
             elseif ($mode -eq 'azure') { 'http://timestamp.acs.microsoft.com' }
             else { 'http://timestamp.digicert.com' }
$common = @('sign', '/fd', 'SHA256', '/tr', $timestamp, '/td', 'SHA256')
$how = switch ($mode) {
    'azure' { @('/dlib', (Get-ArtifactSigningClient), '/dmdf', (Get-ArtifactSigningMetadata)) }
    'pfx' { @('/f', (Get-CertificateFile), '/p', $env:SIGN_PFX_PASSWORD) }
}

foreach ($file in $Files) {
    $full = (Resolve-Path -LiteralPath $file).Path
    Invoke-WithRetry {
        # The command line holds the certificate's password: it is not echoed.
        & $signtool @common @how $full | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "signtool exited with code $LASTEXITCODE" }
    } "signing $full" | Out-Null
    Test-Signature $full
}
