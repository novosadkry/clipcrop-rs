# Builds the release zip in target\package. Run fetch-windows.ps1 first.
#
#   powershell -ExecutionPolicy Bypass -File scripts\package-windows.ps1

$ErrorActionPreference = 'Stop'

$root = Split-Path $PSScriptRoot
$vendor = Join-Path $root 'vendor'
Push-Location $root
try {
    cargo build --release --locked
    if ($LASTEXITCODE -ne 0) { throw 'The build failed.' }
    $crates = cargo metadata --format-version 1 --locked --filter-platform x86_64-pc-windows-msvc
    if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed.' }
} finally {
    Pop-Location
}

$version = [regex]::Match((Get-Content -Raw "$root\Cargo.toml"), '(?m)^version = "(.+)"').Groups[1].Value
$name = "ClipCrop-$version-windows-x64"
$package = Join-Path $root 'target\package'
$folder = Join-Path $package $name
if (Test-Path $package) { Remove-Item -Recurse -Force $package }
New-Item -ItemType Directory "$folder\licenses" | Out-Null

Copy-Item "$root\target\release\clipcrop.exe" $folder
Copy-Item "$vendor\ffmpeg.exe", "$vendor\ffprobe.exe", "$vendor\libmpv-2.dll" $folder
Copy-Item "$root\LICENSE" "$folder\licenses\LICENSE-ClipCrop.txt"
Copy-Item "$vendor\LICENSE-FFmpeg.txt", "$vendor\LICENSE-mpv.txt", "$vendor\SOURCES.txt" "$folder\licenses"

# The Rust libraries inside clipcrop.exe. Many share the same text, so each text
# is written once with the names of its libraries.
$owners = [ordered]@{}
$folders = [regex]::Matches($crates, '"manifest_path":"((?:[^"\\]|\\.)+)"') |
    ForEach-Object { Split-Path ($_.Groups[1].Value -replace '\\\\', '\') }
$apache = Get-Item "$($folders | Where-Object { (Split-Path -Leaf $_) -match '^serde-\d' } | Select-Object -First 1)\LICENSE-APACHE"
foreach ($crate in $folders) {
    if ($crate -eq $root) { continue }
    $files = @(Get-ChildItem -File $crate | Where-Object Name -Match '^(licen[sc]e|copying|copyright|notice|unlicense)')
    if ($files.Count -eq 0) {
        $license = (Select-String -Pattern '^license = "(.+)"' "$crate\Cargo.toml").Matches[0].Groups[1].Value
        # The Boost license asks for no text beside a compiled program.
        if ($license -eq 'BSL-1.0') { continue }
        # egui and some others forgot the text, but let everybody choose this license.
        if ($license -notmatch 'Apache-2\.0') { throw "Found no license of $crate." }
        $files = @($apache)
    }
    # egui's fonts have licenses of their own.
    $files += @(Get-ChildItem -File "$crate\fonts\*.txt" -ErrorAction SilentlyContinue)
    foreach ($file in $files) {
        $text = (Get-Content -Raw -Encoding UTF8 $file.FullName).Trim() -replace "`r`n", "`n"
        $owners[$text] = @($owners[$text]) + (Split-Path -Leaf $crate) | Where-Object { $_ } | Select-Object -Unique
    }
}
$owners.GetEnumerator() | ForEach-Object {
    "$('=' * 80)`n$($_.Value -join ', ')`n$('=' * 80)`n`n$($_.Key)`n"
} | Set-Content -Encoding UTF8 "$folder\licenses\LICENSES-Rust.txt"

$zip = Join-Path $package "$name.zip"
Compress-Archive -Path $folder -DestinationPath $zip
Write-Host "Created $zip"
