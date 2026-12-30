# 發布腳本的測試：每一種不該放出去的安裝檔都要擋下，上傳用假的 gh，不連網。
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true # 和 release.ps1 一樣
$env:GIT_CONFIG_GLOBAL = "$PSScriptRoot/沒有這個檔案" # 沒有設定信箱的電腦也要能用
$root = (Resolve-Path "$PSScriptRoot/..").Path
$tmp = (New-Item -ItemType Directory (Join-Path ([IO.Path]::GetTempPath()) "rondo-test-$PID")).FullName
function Assert([string]$What, $Ok) { if (-not $Ok) { throw "不對：$What" }; Write-Host "通過：$What" }
function Test-Fails([string]$What, [string]$Why, [scriptblock]$Do) {
    $says = try { (& $Do 6>&1) -join "`n"; $threw = $false } catch { $threw = $true; "$_" }
    $all = "$($script:lines)`n$says"
    Assert "擋下：$What" ($threw -and $all -match $Why)
}
$b64 = { param($s) [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($s)) }
$pub = & $b64 "untrusted comment: minisign public key: AAAA`nRWQaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa`n"
$other = & $b64 "untrusted comment: minisign public key: BBBB`nRWQbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb`n"
$secret = & $b64 "untrusted comment: rsign encrypted secret key`nRWRccccccccccccccccccccccccc`n"
$wide = { param($s) [Text.Encoding]::Latin1.GetString([Text.Encoding]::Unicode.GetBytes($s)) }
$utf8 = { param($s) [Text.Encoding]::Latin1.GetString([Text.Encoding]::UTF8.GetBytes($s)) }

try {
    # ---------- 內容檢查 ----------
    $cfg = "$tmp/update.json"
    @{ pubkey = $pub; stable = 'https://raw.githubusercontent.com/o/r/main/stable.json'; beta = 'https://raw.githubusercontent.com/o/r/main/beta.json'; files = 'https://github.com/o/r/releases/download/'; hosts = @() } | ConvertTo-Json | Set-Content $cfg
    function New-Tree([string]$More = '', [string]$Key = $pub, [string]$Version = '1.2.3') {
        $d = "$tmp/tree"; Remove-Item $d -Recurse -ErrorAction SilentlyContinue
        New-Item -ItemType Directory "$d/mpv", "$d/licenses/nsis", "$d/licenses/opencc" | Out-Null
        Copy-Item "$root/app/licenses/mpv/*" "$d/mpv"; Copy-Item "$root/app/licenses/nsis/*" "$d/licenses/nsis"; Copy-Item "$root/app/licenses/opencc/*" "$d/licenses/opencc"; Copy-Item "$root/app/licenses/THIRD-PARTY.md" "$d/licenses"; Set-Content "$d/licenses/THIRD-PARTY.txt" '套件'
        [IO.File]::WriteAllText("$d/rondo.exe", "MZ$(& $wide "ProductVersion")`0`0`0`0$(& $wide $Version)`0`0`0`0 $Key `0 $More", [Text.Encoding]::Latin1)
        Set-Content "$d/rondo-tool.exe" 'MZ -----BEGIN PRIVATE KEY----- 只是程式裡的字'
        # mpv 的作者自己的路徑，不算
        Set-Content "$d/mpv/mpv.exe" 'MZ C:\Users\builder\mpv\'
        $d
    }
    $check = { param($d) $script:lines = ''; & "$PSScriptRoot/check-setup.ps1" -Setup $d -Version 1.2.3 -Config $cfg -Mine 'DESKTOP-測試電腦' 6>&1 | ForEach-Object { $script:lines += "$_`n" } }
    & $check (New-Tree)
    Assert '正常的安裝檔' ($lines -match '通過')
    Test-Fails '使用者資料夾' '使用者資料夾' { & $check (New-Tree 'C:\Users\someone\.cargo\registry\x.rs') }
    Test-Fails '使用者資料夾（UTF-16）' '使用者資料夾' { & $check (New-Tree (& $wide 'C:\Users\someone\x.pdb')) }
    Test-Fails '電腦名稱' '個人資料' { & $check (New-Tree (& $utf8 'desktop-測試電腦')) }
    Test-Fails '電腦名稱（UTF-16）' '個人資料' { & $check (New-Tree (& $wide 'DESKTOP-測試電腦')) }
    Test-Fails '原始碼的位置' '個人資料' { & $check (New-Tree "$root/core/src/lib.rs") }
    Test-Fails '測試公鑰' '不認得的更新公鑰' { & $check (New-Tree $other) }
    Test-Fails '只有測試公鑰' '沒有設定檔的公鑰' { & $check (New-Tree '' $other) }
    Test-Fails '更新用的私鑰' '更新用的私鑰' { & $check (New-Tree $secret) }
    # Tauri 真正簽出來的寫法；更新資訊裡一定會有
    $feed = "$tmp/feed.json"
    @{ signature = (& $b64 "untrusted comment: signature from tauri secret key`nRURddddddddddddddddddddddddd`ntrusted comment: timestamp:1`tfile:a.exe`tversion:1.2.3`neeee`n") } | ConvertTo-Json | Set-Content $feed
    & "$PSScriptRoot/check-setup.ps1" -Setup (New-Tree) -Version 1.2.3 -Config $cfg -Also $feed 6>&1 | Out-Null
    Assert '更新資訊裡的簽章不是私鑰' $true
    Test-Fails '更新資訊裡的私鑰' 'feed.json 裡有更新用的私鑰' { Set-Content $feed $secret; $script:lines = ''; & "$PSScriptRoot/check-setup.ps1" -Setup (New-Tree) -Version 1.2.3 -Config $cfg -Also $feed 6>&1 | ForEach-Object { $script:lines += "$_`n" } }
    Test-Fails '一般私鑰' '有私鑰' { & $check (New-Tree "-----BEGIN PRIVATE KEY-----`n$('A' * 64)") }
    Test-Fails '權杖' '權杖' { & $check (New-Tree "ghp_$('a' * 36)") }
    Test-Fails '版本不對' '版本不是' { & $check (New-Tree '' $pub '1.2.30') }
    Test-Fails '少了授權' '少了授權：mpv/GPL-3' { $d = New-Tree; Remove-Item "$d/mpv/GPL-3.0.txt"; & $check $d }
    Test-Fails '少了 Rust 套件的授權' '少了 licenses/THIRD-PARTY.txt' { $d = New-Tree; Remove-Item "$d/licenses/THIRD-PARTY.txt"; & $check $d }
    Test-Fails '授權被改過' '不同' { $d = New-Tree; Add-Content "$d/licenses/THIRD-PARTY.md" 'x'; & $check $d }
    Test-Fails '多出來的檔案' '不認得的檔案：data/library.db' { $d = New-Tree; New-Item "$d/data/library.db" -Force | Out-Null; & $check $d }

    # ---------- 上傳 ----------
    $rel = (New-Item -ItemType Directory "$tmp/1.2.3").FullName
    $name = 'Rondo_1.2.3_x64-setup.exe'
    Set-Content "$rel/$name" 'setup'; Set-Content "$tmp/mpv-source.zip" 'source'
    "$((Get-FileHash "$rel/$name").Hash.ToLower())  $name" | Set-Content "$rel/SHA256.txt"
    foreach ($f in 'stable', 'beta') { @{ version = '1.2.3'; notes = '內容'; platforms = @{ 'windows-x86_64' = @{ signature = 's'; url = "https://github.com/o/r/releases/download/v1.2.3/$name" } } } | ConvertTo-Json -Depth 5 | Set-Content "$rel/$f.json" }
    $fake = @{ did = @(); down = "$rel/$name"; typed = '1.2.3'; private = 'false' }
    function gh { $fake.did += "$args"; $global:LASTEXITCODE = 0; if ("$args" -match 'private') { $fake.private } elseif ("$args" -match 'sha$') { 'abc' } }
    function Invoke-WebRequest($Uri, $OutFile) { $fake.did += "download $Uri"; Copy-Item $fake.down $OutFile -Force }
    function Read-Host { $fake.typed }
    $go = { param([switch]$Really) $fake.did = @(); $script:lines = ''; & "$PSScriptRoot/publish.ps1" -Dir $rel -Source "$tmp/mpv-source.zip" -Config $cfg -Really:$Really 6>&1 | ForEach-Object { $script:lines += "$_`n" } }
    & $go
    Assert '預設只演練，沒有呼叫 gh' ($fake.did.Count -eq 0 -and $lines -match '演練')
    & $go -Really
    Assert '先上傳、再下載核對、最後才更新 json' (($fake.did -join '|') -match '^api repos/o/r --jq .private\|release create v1\.2\.3 .*mpv-source\.zip.*\|download .*\|.*sha\|api -X PUT repos/o/r/contents/stable\.json .*\|.*sha\|api -X PUT repos/o/r/contents/beta\.json')
    $fake.typed = 'no'
    Test-Fails '沒有輸入版本號' '沒有發布' { & $go -Really }
    Assert '沒有輸入版本號時沒有呼叫 gh' ($fake.did.Count -eq 0)
    $fake.typed = '1.2.3'; $fake.private = 'true'
    Test-Fails '儲存庫不是公開的' '不是公開' { & $go -Really }
    $fake.private = 'false'; $fake.down = "$tmp/mpv-source.zip"
    Test-Fails '下載回來的不同' '沒有更新 json' { & $go -Really }
    Assert '下載不對時沒有更新 json' (-not ($fake.did -match 'PUT'))
    Add-Content "$rel/$name" 'x'
    Test-Fails '安裝檔被換過' 'SHA256' { & $go }
    Test-Fails '還沒設定網址' '還沒有填' { & "$PSScriptRoot/publish.ps1" -Dir $rel -Source "$tmp/mpv-source.zip" -Config "$PSScriptRoot/update.json" }
    Test-Fails '私鑰放在儲存庫裡' '私鑰放在儲存庫裡' { $k = "$root/release-test.key"; Set-Content $k x; try { & "$PSScriptRoot/release.ps1" -Key $k -Config $cfg } finally { Remove-Item $k } }
    Test-Fails '正式發布用別的設定' '只能用 app/update.json' { Set-Content "$tmp/a.key" x; & "$PSScriptRoot/release.ps1" -Key "$tmp/a.key" -Config $cfg }
} finally { Remove-Item $tmp -Recurse -Force }
