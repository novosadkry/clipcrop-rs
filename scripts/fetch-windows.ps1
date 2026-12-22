# Downloads the pinned FFmpeg and libmpv builds for Windows into vendor\.
# Run it with:
#
#   powershell -ExecutionPolicy Bypass -File scripts\fetch-windows.ps1
#
# To update a pin, change its URL, checksum and sources together. Use an
# FFmpeg build from the last day of a month: BtbN keeps those for two years and
# deletes the others after 14 days.

$ErrorActionPreference = 'Stop'

$ffmpeg = @{
    Url    = 'https://github.com/BtbN/FFmpeg-Builds/releases/download/autobuild-2026-11-30-12-45/ffmpeg-n9.1-7-gb19b76de55-win64-gpl-9.1.zip'
    Sha256 = '9eed0a1d7afe36f2ecb44c03104a545c62ef87cc017f7d862ea18bffe0204a14'
    Source = 'https://github.com/FFmpeg/FFmpeg/archive/b19b76de55.tar.gz'
    Build  = 'https://github.com/BtbN/FFmpeg-Builds/tree/autobuild-2026-11-30-12-45'
}
$mpv = @{
    Url    = 'https://downloads.sourceforge.net/project/mpv-player-windows/libmpv/mpv-dev-x86_64-20261108-git-55d3feb45c.7z'
    Sha256 = '7c147cb7ceaba717414e782ef4398de728f679db6e86daaa8aeb175670cb7994'
    Source = 'https://github.com/mpv-player/mpv/archive/55d3feb45c.tar.gz'
    Build  = 'https://github.com/shinchiro/mpv-winbuild-cmake'
}
# The mpv archive has no license in it.
$mpvLicense = @{
    Url    = 'https://raw.githubusercontent.com/mpv-player/mpv/55d3feb45c/LICENSE.GPL'
    Sha256 = 'edaef632cbb643e4e7a221717a6c441a4c1a7c918e6e4d56debc3d8739b233f6'
}

$vendor = Join-Path (Split-Path $PSScriptRoot) 'vendor'
$downloads = Join-Path $vendor 'downloads'
New-Item -ItemType Directory -Force $downloads | Out-Null

function Get-Archive($pin) {
    $file = Join-Path $downloads ([IO.Path]::GetFileName($pin.Url))
    if (-not (Test-Path $file)) {
        Write-Host "Downloading $($pin.Url)"
        # curl.exe is part of Windows. Invoke-WebRequest is many times slower.
        curl.exe --fail --location --silent --show-error --retry 5 --retry-all-errors --output "$file.part" $pin.Url
        if ($LASTEXITCODE -ne 0) { throw "Download failed: $($pin.Url)" }
        Move-Item -Force "$file.part" $file
    }
    $actual = (Get-FileHash -Algorithm SHA256 $file).Hash
    if ($actual -ne $pin.Sha256) {
        Remove-Item $file
        throw "Wrong checksum for ${file}: expected $($pin.Sha256), got $actual"
    }
    return $file
}

function Expand-Into($archive, $name) {
    $folder = Join-Path $downloads $name
    if (Test-Path $folder) { Remove-Item -Recurse -Force $folder }
    New-Item -ItemType Directory $folder | Out-Null
    $sevenZip = @('7z.exe', "$env:ProgramFiles\7-Zip\7z.exe") |
        Where-Object { Get-Command $_ -ErrorAction SilentlyContinue } |
        Select-Object -First 1
    if ($sevenZip) {
        & $sevenZip x $archive "-o$folder" -y | Out-Null
    } else {
        # Named in full, because Git for Windows has a tar that reads neither format.
        & "$env:SystemRoot\System32\tar.exe" -xf $archive -C $folder
    }
    if ($LASTEXITCODE -ne 0) { throw "Could not unpack $archive. Install 7-Zip and try again." }
    return $folder
}

$folder = Expand-Into (Get-Archive $ffmpeg) 'ffmpeg'
$root = (Get-ChildItem -Directory $folder | Select-Object -First 1).FullName
Copy-Item "$root\bin\ffmpeg.exe", "$root\bin\ffprobe.exe" $vendor
Copy-Item "$root\LICENSE.txt" (Join-Path $vendor 'LICENSE-FFmpeg.txt')
Remove-Item -Recurse -Force $folder

$folder = Expand-Into (Get-Archive $mpv) 'mpv'
Copy-Item "$folder\libmpv-2.dll" $vendor
# The import library has the same short format as MSVC's own, so only the name
# has to change: libmpv2-sys links a library called `mpv`.
Copy-Item "$folder\libmpv.dll.a" (Join-Path $vendor 'mpv.lib')
Remove-Item -Recurse -Force $folder

Copy-Item (Get-Archive $mpvLicense) (Join-Path $vendor 'LICENSE-mpv.txt')

@"
ClipCrop comes with these programs. Their licenses are in this folder.

FFmpeg (ffmpeg.exe, ffprobe.exe), GPL version 3 or later
  Binary:        $($ffmpeg.Url)
  Source:        $($ffmpeg.Source)
  Build scripts: $($ffmpeg.Build)

mpv (libmpv-2.dll), GPL version 2 or later
  Binary:        $($mpv.Url)
  Source:        $($mpv.Source)
  Build scripts: $($mpv.Build)
"@ | Set-Content -Encoding UTF8 (Join-Path $vendor 'SOURCES.txt')

Write-Host "Ready. For cargo run and cargo test, add the folder to PATH:"
Write-Host "  `$env:PATH = `"$vendor;`$env:PATH`""
