# 把 release.ps1 做好的檔案放上公開的更新儲存庫。沒有加 -Really 就只列出會做的事，什麼都不送出。
# 用法：./app/publish.ps1 -Dir release\1.2.3 -Source mpv-原始碼.zip [-Really]
param(
    [Parameter(Mandatory)][string]$Dir,
    [Parameter(Mandatory)][string]$Source,           # mpv 的對應原始碼，GPL 要求和安裝檔放在一起
    [string]$Config = "$PSScriptRoot/update.json",
    [switch]$Really
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$c = Get-Content $Config -Raw | ConvertFrom-Json
if ("$($c.files)" -notmatch '^https://github\.com/([\w.-]+/[\w.-]+)/releases/download/$') { throw 'app/update.json 還沒有填 GitHub 的網址' }
$repo = $Matches[1]
$file = @(Get-Item "$Dir/*-setup.exe")
if ($file.Count -ne 1) { throw "$Dir 裡要剛好有一個安裝檔" }
$file = $file[0]
$feeds = @('stable', 'beta' | Where-Object { Test-Path "$Dir/$_.json" })
if (-not $feeds) { throw "$Dir 裡沒有更新資訊" }
$info = Get-Content "$Dir/$($feeds[0]).json" -Raw | ConvertFrom-Json
$version = $info.version
$tag = "v$version"
$url = $info.platforms.'windows-x86_64'.url
if ($url -ne "$($c.files)$tag/$($file.Name)") { throw "更新資訊裡的網址和設定不符：$url" }
$sum = (Get-FileHash $file).Hash
if ((Get-Content "$Dir/SHA256.txt" -Raw).Split(' ')[0] -ne $sum) { throw '安裝檔和 SHA256.txt 不符' }
$Source = (Resolve-Path $Source).Path
$to = @{}
foreach ($f in $feeds) {
    if ("$($c.$f)" -notmatch "^https://raw\.githubusercontent\.com/$([regex]::Escape($repo))/([\w.-]+)/([\w./-]+)$") { throw "$f 的網址不在同一個儲存庫" }
    $to[$f] = $Matches[1], $Matches[2]
}

Write-Host "發布 $version 到 $repo"
Write-Host "1. 建立 $tag，上傳 $($file.Name)、$(Split-Path $Source -Leaf)、SHA256.txt"
Write-Host "2. 不登入下載一次，核對雜湊"
Write-Host "3. 更新 $(($feeds | ForEach-Object { $to[$_][1] }) -join '、')，這時別人才會收到"
if (-not $Really) { return Write-Host '這是演練，什麼都沒有送出' }
if ((Read-Host "輸入版本號 $version 才會發布") -ne $version) { throw '沒有發布' }

if ((gh api "repos/$repo" --jq .private) -ne 'false') { throw "$repo 不是公開的，別人下載不到" }
# 發布過的檔案不能換：同一個版本已經存在時 gh 會失敗
$more = if ($version -match 'beta') { @('--prerelease') } else { @() }
gh release create $tag --repo $repo --title $version --notes "$($info.notes)" @more $file.FullName $Source "$Dir/SHA256.txt"
$got = New-TemporaryFile
try {
    Invoke-WebRequest $url -OutFile $got -MaximumRetryCount 5 -RetryIntervalSec 3
    if ((Get-FileHash $got).Hash -ne $sum) { throw '下載回來的檔案不同，沒有更新 json，還沒有人會收到' }
} finally { Remove-Item $got }
foreach ($f in $feeds) {
    $branch, $path = $to[$f]
    $now = gh api "repos/$repo/contents/${path}?ref=$branch" --jq .sha
    $body = New-TemporaryFile
    try {
        @{ message = "$version"; branch = $branch; sha = "$now"; content = [Convert]::ToBase64String([IO.File]::ReadAllBytes((Resolve-Path "$Dir/$f.json"))) } | ConvertTo-Json | Set-Content $body
        gh api -X PUT "repos/$repo/contents/$path" --input $body.FullName | Out-Null
    } finally { Remove-Item $body }
}
Write-Host "已發布 $version。先在自己的電腦更新一次"
