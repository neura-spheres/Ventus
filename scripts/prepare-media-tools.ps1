# Prepare the two private executables for Inno Setup. Nothing here runs on the user's PC.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$manifest = Get-Content -Raw -LiteralPath (Join-Path $root 'installer\media-tools.json') | ConvertFrom-Json
$cache = New-Item -ItemType Directory -Force -Path (Join-Path $root 'target\media-packages')
$stage = New-Item -ItemType Directory -Force -Path (Join-Path $root 'target\media-tools')

function Get-VerifiedMediaPackage([string]$Url, [string]$Hash, [string]$FileName) {
    $path = Join-Path $cache.FullName $FileName
    if (!(Test-Path -LiteralPath $path) -or (Get-FileHash -Algorithm SHA256 -LiteralPath $path).Hash -ne $Hash) {
        Write-Host "Fetching $FileName for Ventus Setup"
        & curl.exe --fail --silent --show-error --location --proto '=https' --retry 2 --max-time 600 --output $path $Url
        if ($LASTEXITCODE -ne 0) { throw "Download failed for $FileName" }
    }
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $path).Hash -ne $Hash) {
        throw "Failed SHA-256 verification for $FileName"
    }
    return $path
}

$yt = $manifest.'yt-dlp'
$ff = $manifest.ffmpeg
$ytVersion = ([uri]$yt.url).Segments[-2].TrimEnd('/')
$ytPackage = Get-VerifiedMediaPackage $yt.url $yt.sha256 "yt-dlp-$ytVersion.exe"
$ffPackage = Get-VerifiedMediaPackage $ff.url $ff.archive_sha256 "$($ff.root).zip"

# Only copy the expected files, never extract arbitrary archive paths.
Add-Type -AssemblyName System.IO.Compression.FileSystem
$archive = [IO.Compression.ZipFile]::OpenRead($ffPackage)
try {
    foreach ($pair in @{
        'bin/ffmpeg.exe' = 'ffmpeg.exe'
        'LICENSE' = 'GPL-3.0.txt'
        'README.txt' = 'FFmpeg-README.txt'
    }.GetEnumerator()) {
        $entry = $archive.GetEntry("$($ff.root)/$($pair.Key)")
        if (!$entry) { throw "Missing FFmpeg archive member $($pair.Key)" }
        [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, (Join-Path $stage.FullName $pair.Value), $true)
    }
} finally {
    $archive.Dispose()
}
Copy-Item -LiteralPath $ytPackage -Destination (Join-Path $stage.FullName 'yt-dlp.exe') -Force
foreach ($tool in @('yt-dlp', 'ffmpeg')) {
    $file = Join-Path $stage.FullName "$tool.exe"
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $file).Hash -ne $manifest.$tool.sha256) {
        throw "Failed final SHA-256 verification for $tool"
    }
    Write-Host "Verified $tool.exe"
}
