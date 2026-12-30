# 真的跑一次線上更新：臨時金鑰、本機 HTTPS 伺服器、真的安裝檔。只在 CI 執行，會安裝程式並信任一張測試憑證。
param([Parameter(Mandatory)][string]$Work, [string]$Shot = 'update.png')
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$root = (Resolve-Path "$PSScriptRoot/..").Path
$url = 'http://127.0.0.1:7474'
$port = 8443
New-Item -ItemType Directory -Force $Work | Out-Null
$Work = (Resolve-Path $Work).Path
$web = (New-Item -ItemType Directory -Force "$Work/web").FullName
$data = Join-Path $Work '使用者 許\資料'
$log = Join-Path $data 'rondo.log'

# ---------- 準備 ----------
$env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = 'test'
foreach ($k in 'test', 'other') { npx --yes '@tauri-apps/cli@2.13.1' signer generate --ci -p test -w "$Work/$k.key" | Out-Null }
$base = "https://localhost:$port"
@{ pubkey = (Get-Content "$Work/test.key.pub" -Raw).Trim(); stable = "$base/stable.json"; beta = "$base/beta.json"; files = "$base/dl/"; hosts = @() } | ConvertTo-Json | Set-Content "$Work/update.json"

function New-Release([string]$Version) {
    & "$PSScriptRoot/release.ps1" -Key "$Work/test.key" -Config "$Work/update.json" -Out "$Work/release" -Version $Version
}
New-Release '0.9.0'
New-Release '0.9.3'
# 開不起來的新版：附帶的 mpv 是壞的，資料庫已經打開之後才失敗
$mpv = "$PSScriptRoot/vendor/mpv/mpv.exe"
Move-Item $mpv "$Work/mpv.exe"
try { Set-Content $mpv '壞掉的 mpv'; New-Release '0.9.2' } finally { Move-Item "$Work/mpv.exe" $mpv -Force }

$cert = New-SelfSignedCertificate -DnsName localhost -CertStoreLocation Cert:\CurrentUser\My -NotAfter (Get-Date).AddDays(2)
Export-Certificate -Cert $cert -FilePath "$Work/cert.cer" | Out-Null
Import-Certificate -FilePath "$Work/cert.cer" -CertStoreLocation Cert:\LocalMachine\Root | Out-Null
$pw = ConvertTo-SecureString 'test' -AsPlainText -Force
Export-PfxCertificate -Cert $cert -FilePath "$Work/cert.pfx" -Password $pw -CryptoAlgorithmOption AES256_SHA256 | Out-Null
$openssl = (Get-Command openssl -ErrorAction SilentlyContinue)?.Source ?? "$env:ProgramFiles\Git\usr\bin\openssl.exe"
& $openssl pkcs12 -in "$Work/cert.pfx" -out "$Work/cert.pem" -nodes -passin pass:test
Set-Content "$web/mode.txt" ''
$server = Start-Process python -ArgumentList "`"$PSScriptRoot/update-server.py`" `"$web`" `"$Work/cert.pem`" $port" -PassThru -NoNewWindow

# ---------- 工具 ----------
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
function Save-Shot([string]$To = $Shot) {
    $b = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $bmp = [System.Drawing.Bitmap]::new($b.Width, $b.Height)
    [System.Drawing.Graphics]::FromImage($bmp).CopyFromScreen($b.Location, [System.Drawing.Point]::Empty, $b.Size)
    $bmp.Save((Join-Path (Get-Location) $To))
}
function Wait-For([string]$What, [scriptblock]$Test, [int]$Seconds = 60) {
    $end = (Get-Date).AddSeconds($Seconds)
    while (-not (& $Test)) {
        if ((Get-Date) -gt $end) {
            Save-Shot
            Get-Content $log -ErrorAction SilentlyContinue | Write-Host
            Get-ChildItem "$data\update" -ErrorAction SilentlyContinue | Format-Table Name, Length | Out-String | Write-Host
            Get-Content "$data\update\*.json" -ErrorAction SilentlyContinue | Write-Host
            Get-Process rondo, rondo-guard, mpv, Rondo_* -ErrorAction SilentlyContinue | Format-Table Id, Name, Path | Out-String | Write-Host
            throw "等不到：$What"
        }
        Start-Sleep -Milliseconds 300
    }
    Write-Host "通過：$What"
}
function Assert([string]$What, $Ok) { if (-not $Ok) { Get-Content $log -ErrorAction SilentlyContinue | Write-Host; throw "不對：$What" }; Write-Host "通過：$What" }
function Get-Json([string]$Path) { $r = Invoke-RestMethod "$url$Path"; $r }
function Send([string]$Path, $Body) { Invoke-RestMethod "$url$Path" -Method Post -ContentType 'application/json; charset=utf-8' -Body ([Text.Encoding]::UTF8.GetBytes((ConvertTo-Json $Body -Compress))) -SkipHttpErrorCheck }
function Get-Up { try { Invoke-RestMethod "$url/api/update" } catch { $null } }
function Get-Exe { (Get-Item "$dir\rondo.exe").VersionInfo.ProductVersion }
# 更新資訊與檔案；參數可以故意不一致
function Publish([string]$Feed, [string]$Version, [string]$File, [string]$Signature, [string]$Url) {
    $name = "Rondo_${Version}_x64-setup.exe"
    New-Item -ItemType Directory -Force "$web/dl/v$Version" | Out-Null
    Copy-Item $File "$web/dl/v$Version/$name" -Force
    $u = if ($Url) { $Url } else { "$base/dl/v$Version/$name" }
    [IO.File]::WriteAllText("$web/$Feed.json", (@{ version = $Version; notes = '測試'; platforms = @{ 'windows-x86_64' = @{ signature = $Signature; url = $u } } } | ConvertTo-Json -Depth 5))
}
function Get-Setup([string]$V) { "$Work/release/$V/Rondo_${V}_x64-setup.exe" }
function Get-Sig([string]$V) { (Get-Content "$Work/release/$V/beta.json" -Raw | ConvertFrom-Json).platforms.'windows-x86_64'.signature }
function New-Sig([string]$File, [string]$Version, [string]$K = 'test') {
    npx --yes '@tauri-apps/cli@2.13.1' signer sign -f "$Work/$K.key" --app-version $Version $File | Out-Null
    $s = (Get-Content "$File.sig" -Raw).Trim(); Remove-Item "$File.sig"; $s
}
# 找得到、下載了，但是驗不過
function Test-Refused([string]$What) {
    Send '/api/update' @{ do = 'check' } | Out-Null
    Assert "$What：找到新版" ((Get-Up).phase -eq 'found')
    Send '/api/update' @{ do = 'get' } | Out-Null
    Wait-For "$What：拒絕" { $u = Get-Up; $u.phase -eq 'found' -and $u.error }
    Write-Host "　　$((Get-Up).error)"
    Assert "$What：沒有留下檔案，程式沒變" (-not (Test-Path "$data\update\setup.exe") -and (Get-Exe) -eq '0.9.0')
}
# 查的時候就不接受
function Test-NotOffered([string]$What, [bool]$Says) {
    $r = Send '/api/update' @{ do = 'check' }
    Assert "$What：不提供（$($r.error)）" ((Get-Up).phase -eq 'idle' -and [bool]$r.error -eq $Says)
}

try {
    # ---------- 裝好 0.9.0，放進資料 ----------
    $music = (New-Item -ItemType Directory -Force "$Work\音樂 ♪\專輯").FullName
    foreach ($n in 1..3) {
        $w = [IO.BinaryWriter]::new([IO.File]::Create("$music\曲 $n.wav")); $size = 8000 * 2 * 120
        $w.Write([Text.Encoding]::ASCII.GetBytes('RIFF')); $w.Write([int](36 + $size)); $w.Write([Text.Encoding]::ASCII.GetBytes('WAVEfmt ')); $w.Write([int]16)
        $w.Write([int16]1); $w.Write([int16]1); $w.Write([int]8000); $w.Write([int]16000); $w.Write([int16]2); $w.Write([int16]16)
        $w.Write([Text.Encoding]::ASCII.GetBytes('data')); $w.Write([int]$size); $w.Write([byte[]]::new($size)); $w.Close()
    }
    Start-Process (Get-Setup '0.9.0') -ArgumentList '/S' -Wait
    $key = 'HKCU:', 'HKLM:' | ForEach-Object { "$_\Software\Microsoft\Windows\CurrentVersion\Uninstall\Rondo" } | Where-Object { Test-Path $_ } | Select-Object -First 1
    $dir = (Get-ItemProperty $key).InstallLocation.Trim('"').TrimEnd('\')
    Assert "裝到 $dir" ((Get-Exe) -eq '0.9.0')
    # 安裝檔放進去的都在退回時會換回來的清單裡
    $known = 'rondo.exe', 'rondo-tool.exe', 'uninstall.exe', 'mpv', 'licenses'
    Assert '安裝的檔案都備份得到' (-not (Get-ChildItem $dir | Where-Object Name -NotIn $known))
    Start-Process "$dir\rondo.exe" -ArgumentList "--data `"$data`" --null-audio"
    Wait-For '0.9.0 啟動' { (Get-Up).on }
    Send '/api/folders' @{ folders = @((Split-Path $music)) } | Out-Null
    Wait-For '掃描完成' { @(Get-Json '/api/tracks').Count -eq 3 }
    $t = @(Get-Json '/api/tracks')
    Send '/api/do/like' @{ id = $t[1].id; on = $true } | Out-Null
    Send '/api/do/volume' @{ to = 40 } | Out-Null
    Send '/api/update' @{ auto = $false } | Out-Null # 免得和下面的檢查撞在一起

    # ---------- 不該接受的 ----------
    $good, $sig = (Get-Setup '0.9.3'), (Get-Sig '0.9.3')
    Publish 'stable' '0.9.3' $good (New-Sig $good '0.9.3' 'other')
    Test-Refused '別的金鑰簽的'
    $bad = "$Work/bad.exe"; Copy-Item $good $bad
    $f = [IO.File]::OpenWrite($bad); $f.Position = $f.Length - 9; $f.WriteByte(1); $f.WriteByte(2); $f.Close()
    Publish 'stable' '0.9.3' $bad $sig
    Test-Refused '內容改過'
    Publish 'stable' '0.9.3' $good $sig
    Set-Content "$web/mode.txt" 'short'; Test-Refused '檔案截斷'
    Set-Content "$web/mode.txt" 'cut'; Test-Refused '中途斷線'
    Set-Content "$web/mode.txt" 'redirect'; Test-Refused '轉到別的網域'
    Set-Content "$web/mode.txt" ''
    Publish 'stable' '0.9.5' (Get-Setup '0.9.0') (Get-Sig '0.9.0')
    Test-Refused '舊檔案冒充 0.9.5'
    Publish 'stable' '0.8.0' (Get-Setup '0.9.0') (New-Sig (Get-Setup '0.9.0') '0.8.0')
    Test-NotOffered '降版' $false
    Publish 'stable' '0.9.3' $good $sig "https://127.0.0.1:$port/dl/v0.9.3/Rondo_0.9.3_x64-setup.exe"
    Test-NotOffered '檔案放在別的地方' $true
    $beta = New-Sig $good '0.9.4-beta.1'
    Publish 'stable' '0.9.4-beta.1' $good $beta
    Test-NotOffered '正式頻道出現測試版' $true
    Publish 'beta' '0.9.4-beta.1' $good $beta
    Send '/api/update' @{ channel = 'beta' } | Out-Null
    Send '/api/update' @{ do = 'check' } | Out-Null
    Assert '測試頻道收得到測試版' ((Get-Up).version -eq '0.9.4-beta.1')
    Send '/api/update' @{ channel = 'stable' } | Out-Null

    # ---------- 新版開不起來 ----------
    Send '/api/do/play' @{ ids = @($t[0].id, $t[1].id, $t[2].id); start = $t[1].id } | Out-Null
    Wait-For '播放中' { $q = Get-Json '/api/queue'; @(Get-Process mpv -ErrorAction SilentlyContinue).Count -eq 1 -and $q.tracks.Count -eq 3 }
    Start-Sleep 2
    Send '/api/do/seek' @{ to = 50 } | Out-Null
    Publish 'stable' '0.9.2' (Get-Setup '0.9.2') (Get-Sig '0.9.2')
    Send '/api/update' @{ do = 'check' } | Out-Null
    Send '/api/update' @{ do = 'get' } | Out-Null
    $first = (Get-Process rondo).Id
    Wait-For '下載好，等使用者按' { (Get-Up).phase -eq 'ready' }
    Start-Sleep 3
    Assert '播放中沒有自己重開' ((Get-Process rondo).Id -eq $first)
    Send '/api/update' @{ do = 'go' } | Out-Null
    Wait-For '開不起來，換回 0.9.0 並重新開啟' { (Test-Path "$data\update\failed.json") -and (Get-Up).now -eq '0.9.0' } 240
    Assert '程式與清單上的版本' ((Get-Exe) -eq '0.9.0' -and (Get-ItemProperty $key).DisplayVersion -eq '0.9.0')
    Assert '附帶的 mpv 換回來了' ((Get-Item "$dir\mpv\mpv.exe").Length -gt 1MB)
    Assert '說明更新失敗' ((Get-Content $log -Raw) -match '更新到 0\.9\.2 失敗，退回 0\.9\.0')
    function Test-Data([string]$When) {
        $s = Get-Json '/api/settings'; $l = @(Get-Json '/api/tracks?kind=liked'); $q = Get-Json '/api/queue'
        Assert "${When}：音樂庫、設定、最愛、佇列" ($s.tracks -eq 3 -and $s.volume -eq 40 -and @($s.folders).Count -eq 1 -and $l.Count -eq 1 -and $l[0].id -eq $t[1].id -and $q.tracks.Count -eq 3)
        $ws = [Net.WebSockets.ClientWebSocket]::new()
        $ws.ConnectAsync("$($url -replace '^http', 'ws')/ws", [Threading.CancellationToken]::None).Wait()
        $buf = [byte[]]::new(65536); $n = $ws.ReceiveAsync([ArraySegment[byte]]::new($buf), [Threading.CancellationToken]::None).Result.Count
        $st = ([Text.Encoding]::UTF8.GetString($buf, 0, $n) | ConvertFrom-Json).state
        $ws.Dispose()
        Assert "${When}：停在同一首的 $($st.pos) 秒，沒有自己出聲" ($st.index -eq 1 -and $st.pos -ge 50 -and $st.pos -lt 90 -and -not $st.playing)
    }
    Test-Data '退回後'
    Send '/api/update' @{ do = 'check' } | Out-Null
    Assert '開不起來的版本不再提供' ((Get-Up).phase -eq 'idle')

    # ---------- 正常更新 ----------
    Publish 'stable' '0.9.3' $good $sig
    Send '/api/update' @{ do = 'check' } | Out-Null
    Send '/api/update' @{ do = 'get' } | Out-Null # 沒在播放，下載好就直接更新
    Wait-For '更新到 0.9.3 並重新開啟' { (Get-Up).now -eq '0.9.3' } 240
    Wait-For '旁邊的程式結束，沒有沒做完的更新' { -not (Get-Process rondo-guard -ErrorAction SilentlyContinue) -and -not (Test-Path "$data\update\job.json") }
    Assert '程式與清單上的版本' ((Get-Exe) -eq '0.9.3' -and (Get-ItemProperty $key).DisplayVersion -eq '0.9.3')
    Assert '只有一個 Rondo、一個 mpv' (@(Get-Process rondo).Count -eq 1 -and @(Get-Process mpv).Count -eq 1)
    Assert '下次登入不會再動' (-not (Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\RunOnce' -ErrorAction SilentlyContinue).RondoUpdate)
    Test-Data '更新後'
    Assert '更新前的備份都在' (@(Get-ChildItem "$data\backups\update" -Directory -Filter '0.9.0-*' | Where-Object { Test-Path "$($_.FullName)\library.db" }).Count -eq 2)
    Save-Shot

    # ---------- 送出去的內容 ----------
    $sent = Get-Content "$web/requests.jsonl" | ForEach-Object { $_ | ConvertFrom-Json }
    $names = $sent.headers | ForEach-Object { $_[0].ToLower() } | Sort-Object -Unique
    Assert "只有必要的標頭：$($names -join ', ')" (-not ($names | Where-Object { $_ -notin 'host', 'accept', 'user-agent', 'accept-encoding', 'connection' }))
    Assert '網址沒有附帶任何資料' (-not ($sent.path | Where-Object { $_ -notmatch '^/(stable|beta)\.json$|^/dl/v[\w.-]+/Rondo_[\w.-]+_x64-setup\.exe$' }))
    $all = Get-Content "$web/requests.jsonl" -Raw
    foreach ($x in $env:USERNAME, $env:COMPUTERNAME, '使用者', '專輯') { Assert "沒有送出 $x" (-not $all.Contains($x)) }
} finally {
    Stop-Process $server -Force -ErrorAction SilentlyContinue
    Copy-Item $log 'update.log' -ErrorAction SilentlyContinue
}
