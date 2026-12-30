# 下載 mpv，核對雜湊後放到 app/vendor/mpv，供打包與測試使用。執行檔不進版控。
param([string]$Cache = "$PSScriptRoot/vendor/download")
$ErrorActionPreference = 'Stop'
$url = 'https://sourceforge.net/projects/mpv-player-windows/files/release/mpv-0.41.0-x86_64.7z/download'
$sha = 'ef86fde0959d789d77a3ad7c3c2dca51c6999695363f493a6154f2c518634c0f'
$file = "$Cache/mpv-0.41.0-x86_64.7z"
$out = "$PSScriptRoot/vendor/mpv"

New-Item -ItemType Directory -Force $Cache, $out | Out-Null
if (-not (Test-Path $file)) {
    curl.exe -sSfL --retry 5 --retry-all-errors -o $file $url
    if ($LASTEXITCODE) { throw '下載 mpv 失敗' }
}
$got = (Get-FileHash $file -Algorithm SHA256).Hash
if ($got -ne $sha) {
    Remove-Item $file
    throw "mpv 的雜湊不符：$got"
}
$7z = (Get-Command 7z -ErrorAction SilentlyContinue)?.Source ?? "$env:ProgramFiles\7-Zip\7z.exe"
& $7z e -y "-o$out" $file mpv.exe | Out-Null
if ($LASTEXITCODE -or -not (Test-Path "$out/mpv.exe")) { throw '解壓縮 mpv 失敗' }
Copy-Item "$PSScriptRoot/licenses/mpv/*" $out
Write-Host "mpv 已就緒：$out"
