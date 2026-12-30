# 靜默安裝、啟動、關窗、叫回、更新、移除，確認安裝檔真的能用。只在 CI 執行，會動到 C:\Rondo。
# 給了 -Old 就先裝舊版（0.4.0 以前在 Program Files）、放進資料、趁它還在執行時搬到新位置，再確認資料都在。
# CI 帳號是管理員，這裡測不到「不跳 UAC」，只能確認安裝檔宣告不要求提權。
param([Parameter(Mandatory)][string]$Setup, [string]$Old, [string]$OldVersion, [string]$Shot = 'window.png')
$ErrorActionPreference = 'Stop'
$dir = "$env:SystemDrive\Rondo"
$oldDir = "$env:ProgramFiles\Rondo"
$moves = $Old -and [Version]$OldVersion -lt [Version]'0.4.5' # 之後的版本已經在新位置
$from = if ($moves) { $oldDir } else { $dir }
$key = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\Rondo'
$mine = "$env:LOCALAPPDATA\Rondo" # 平常放資料的地方，安裝和移除都不能碰
$data = Join-Path $env:RUNNER_TEMP '使用者 許\資料'
$url = 'http://127.0.0.1:7474'

Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type -Namespace Win -Name Api -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool PostMessage(IntPtr w, uint msg, IntPtr a, IntPtr b);
[DllImport("user32.dll")] public static extern bool IsHungAppWindow(IntPtr w);
[DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr w);
[DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr w, out uint pid);
[DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowText(IntPtr w, System.Text.StringBuilder s, int max);
delegate bool Each(IntPtr w, IntPtr arg);
[DllImport("user32.dll")] static extern bool EnumWindows(Each f, IntPtr arg);
public static IntPtr Find(int[] pids, string end) {
    IntPtr found = IntPtr.Zero;
    EnumWindows((w, _) => {
        uint pid; GetWindowThreadProcessId(w, out pid);
        if (Array.IndexOf(pids, (int)pid) < 0 || !IsWindowVisible(w)) return true;
        var s = new System.Text.StringBuilder(512); GetWindowText(w, s, 512);
        if (!s.ToString().EndsWith(end, StringComparison.Ordinal)) return true;
        found = w; return false;
    }, IntPtr.Zero);
    return found;
}
'@

function Save-Shot {
    $b = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $bmp = [System.Drawing.Bitmap]::new($b.Width, $b.Height)
    [System.Drawing.Graphics]::FromImage($bmp).CopyFromScreen($b.Location, [System.Drawing.Point]::Empty, $b.Size)
    $bmp.Save((Join-Path (Get-Location) $Shot))
}
function Wait-For([string]$What, [scriptblock]$Test, [int]$Seconds = 60) {
    $end = (Get-Date).AddSeconds($Seconds)
    while (-not (& $Test)) {
        if ((Get-Date) -gt $end) {
            Save-Shot
            Get-Content "$data\rondo.log" -ErrorAction SilentlyContinue | Write-Host
            Get-Process rondo, mpv, msedgewebview2 -ErrorAction SilentlyContinue | Format-Table Id, Name, Responding, MainWindowTitle | Out-String | Write-Host
            Get-NetTCPConnection -LocalPort 7474 -ErrorAction SilentlyContinue | Format-Table State, RemotePort, OwningProcess | Out-String | Write-Host
            Write-Host "視窗 $(Get-Window)，沒有回應：$([Win.Api]::IsHungAppWindow((Get-Window)))"
            throw "等不到：$What"
        }
        Start-Sleep -Milliseconds 300
    }
    Write-Host "通過：$What"
}
function Get-App { Get-Process rondo -ErrorAction SilentlyContinue }
# 標題是「曲名 - Rondo」或「Rondo」；同一個程式還有單一執行個體用的 rondo.player-siw 視窗，不能算
function Get-Window { [Win.Api]::Find([int[]]@(Get-App | ForEach-Object Id), 'Rondo') }
function Test-Window { (Get-Window) -ne [IntPtr]::Zero }
# 介面載入後會一直連著 WebSocket
function Test-Page {
    $ids = @(Get-Process msedgewebview2 -ErrorAction SilentlyContinue).Id
    [bool](Get-NetTCPConnection -RemotePort 7474 -State Established -ErrorAction SilentlyContinue | Where-Object OwningProcess -In $ids)
}
function Start-App([string]$From = $dir) { Start-Process "$From\rondo.exe" -ArgumentList "--data `"$data`" --null-audio$args" }
# Invoke-RestMethod 把整個陣列當成一個物件送出來，先存起來再輸出才會拆開
function Get-List([string]$Path) { $r = Invoke-RestMethod "$url$Path"; $r }
function Send([string]$Path, $Body) { Invoke-RestMethod "$url$Path" -Method Post -ContentType 'application/json; charset=utf-8' -Body ([Text.Encoding]::UTF8.GetBytes((ConvertTo-Json $Body -Compress))) | Out-Null }

# 不用 -Wait：它會連安裝檔叫起來的 Rondo 一起等
function Install([string]$File, [int]$Want = 0, [string]$More = '') {
    $p = Start-Process $File -ArgumentList "/S $More" -PassThru
    if (-not $p.WaitForExit(180000)) { Save-Shot; throw "安裝沒有結束：$File $More" }
    if ($p.ExitCode -lt 0) { Start-Sleep 3; Get-WinEvent -FilterHashtable @{ LogName = 'Application'; Id = 1000 } -MaxEvents 2 -ErrorAction SilentlyContinue | ForEach-Object { Write-Host $_.Message } }
    if ($p.ExitCode -ne $Want) { throw "結束碼 $($p.ExitCode)，應該是 ${Want}：$File $More" }
}
# 頁堆積：每塊記憶體後面都是不能碰的，讀過頭一定會當，不必等運氣不好才發現
function Set-PageHeap([bool]$On) {
    foreach ($k in 'HKLM:\SOFTWARE', 'HKLM:\SOFTWARE\WOW6432Node') {
        $k = "$k\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\$(Split-Path $Setup -Leaf)"
        if (-not $On) { Remove-Item $k -ErrorAction SilentlyContinue; continue }
        New-Item $k -Force | Out-Null
        Set-ItemProperty $k GlobalFlag '0x02000000'
        Set-ItemProperty $k PageHeapFlags '0x3'
    }
}
function Get-Links { Get-ChildItem ([Environment]::GetFolderPath('Desktop'), [Environment]::GetFolderPath('CommonDesktopDirectory'), [Environment]::GetFolderPath('Programs'), [Environment]::GetFolderPath('CommonPrograms')) -Recurse -Filter 'Rondo*.lnk' -ErrorAction SilentlyContinue }
# 只有一份程式、一個解除安裝項目，捷徑都指到它，其他使用者不能改
function Test-Installed {
    foreach ($f in 'rondo.exe', 'rondo-tool.exe', 'mpv\mpv.exe', 'mpv\GPL-2.0.txt', 'mpv\README.txt', 'licenses\THIRD-PARTY.txt', 'licenses\THIRD-PARTY.md', 'licenses\nsis\COPYING.txt', 'licenses\opencc\LICENSE.txt', 'uninstall.exe') {
        if (-not (Test-Path "$dir\$f")) { throw "沒有安裝 $f" }
    }
    $legal = Get-Content "$dir\licenses\THIRD-PARTY.txt" -Raw
    foreach ($name in 'tauri', 'axum', 'rusqlite', 'webview2-com-sys', 'selectors') {
        if ($legal -notmatch "(?m)^$name \d") { throw "授權文字沒有 $name" }
    }
    if (Test-Path "$oldDir\rondo.exe") { throw '舊版還在' }
    if (Test-Path "HKLM:\$key") { throw '舊版的解除安裝項目還在' }
    if ((Get-ItemProperty "HKCU:\$key").InstallLocation.Trim('"') -ne $dir) { throw '解除安裝項目的位置不對' }
    $links = @(Get-Links)
    if ($links.Count -lt 1) { throw '沒有捷徑' }
    foreach ($l in $links) {
        $to = (New-Object -ComObject WScript.Shell).CreateShortcut($l.FullName).TargetPath
        if ($to -ne "$dir\rondo.exe") { throw "捷徑 $($l.FullName) 指到 $to" }
    }
    $ok = @([Security.Principal.WindowsIdentity]::GetCurrent().User.Value, 'S-1-5-18', 'S-1-5-32-544')
    $write = [Security.AccessControl.FileSystemRights]'Write, Delete, DeleteSubdirectoriesAndFiles, ChangePermissions, TakeOwnership'
    foreach ($f in $dir, "$dir\rondo.exe", "$dir\mpv", "$dir\mpv\mpv.exe") {
        foreach ($r in (Get-Acl -LiteralPath $f).GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
            if ($r.AccessControlType -eq 'Allow' -and ($r.FileSystemRights -band ($write -band -bnot [Security.AccessControl.FileSystemRights]::Synchronize)) -and $r.IdentityReference.Value -notin $ok) { throw "$f 可以被 $($r.IdentityReference) 修改" }
        }
    }
    if ((Get-Content "$mine\留著.txt") -ne '資料') { throw '資料夾被動到了' }
    Write-Host '通過：只有一份程式，捷徑、登記、權限都對'
}
function Test-Gone { if (Test-Path $dir) { throw "$dir 沒有清乾淨" }; if (Test-Path "HKCU:\$key") { throw '解除安裝項目還在' }; if (Get-Links) { throw '捷徑還在' } }

New-Item -ItemType Directory $mine -Force | Out-Null
Set-Content "$mine\留著.txt" '資料'
# 執行權限的宣告：不要求提權
$text = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($Setup))
$levels = @([regex]::Matches($text, 'requestedExecutionLevel\s+level="(\w+)"') | ForEach-Object { $_.Groups[1].Value })
if ("$levels" -ne 'asInvoker') { throw "安裝檔要求的權限：$levels" }

if ($Old) {
    # 一秒的無聲 WAV；沒有 tag 時用檔名當曲名
    $music = Join-Path $env:RUNNER_TEMP '音樂 ♪\專輯'
    New-Item -ItemType Directory $music -Force | Out-Null
    foreach ($n in 1..3) {
        $w = [IO.BinaryWriter]::new([IO.File]::Create("$music\曲 $n.wav"))
        $w.Write([Text.Encoding]::ASCII.GetBytes('RIFF')); $w.Write([int](36 + 88200)); $w.Write([Text.Encoding]::ASCII.GetBytes('WAVEfmt ')); $w.Write([int]16)
        $w.Write([int16]1); $w.Write([int16]1); $w.Write([int]44100); $w.Write([int]88200); $w.Write([int16]2); $w.Write([int16]16)
        $w.Write([Text.Encoding]::ASCII.GetBytes('data')); $w.Write([int]88200); $w.Write([byte[]]::new(88200)); $w.Close()
    }
    Install $Old
    if ((Get-Item "$from\rondo.exe").VersionInfo.ProductVersion -ne $OldVersion) { throw '裝到的不是舊版' }
    Start-App $from
    Wait-For '舊版啟動' { try { (Invoke-RestMethod "$url/api/settings").devices.Count -gt 0 } catch { $false } }
    Send '/api/folders' @{ folders = @((Split-Path $music)) }
    Wait-For '舊版掃描完成' { @(Get-List "/api/tracks").Count -eq 3 }
    $t = @(Get-List "/api/tracks")
    Send '/api/do/like' @{ id = $t[1].id; on = $true }
    Send '/api/do/volume' @{ to = 40 }
    # 手動配對：0.2.0 還沒有外部資料
    if ($OldVersion -ne '0.2.0') { Send "/api/ext/album/$($t[0].album_id)/options" @{ ref = 'none' } }
    Send '/api/do/play' @{ ids = @($t[0].id, $t[2].id) }
    Wait-For '舊版留下播放紀錄' { @(Get-List "/api/tracks?kind=recent").Count -ge 1 }
    Start-Sleep 2

    if ($moves) {
        # 舊版移除不了（和在 UAC 按「否」走同一條路）：舊版要完整留著並重新打開，新的一點都不留
        Move-Item "$oldDir\uninstall.exe" "$oldDir\keep.exe"
        Set-Content "$oldDir\uninstall.exe" '不能執行'
        Install $Setup 5
        if (Test-Path $dir) { throw '沒有搬成卻留下新的資料夾' }
        if (Test-Path "HKCU:\$key") { throw '沒有搬成卻留下登記' }
        if (-not (Test-Path "HKLM:\$key")) { throw '舊版的登記不見了' }
        Wait-For '沒有搬成時舊版重新打開' { try { (Get-App).Path -eq "$oldDir\rondo.exe" -and (Invoke-RestMethod "$url/api/settings").devices.Count -gt 0 } catch { $false } }
        Get-App | Stop-Process -Force
        Wait-For '舊版結束' { -not (Get-Process rondo, mpv -ErrorAction SilentlyContinue) }
        Move-Item "$oldDir\keep.exe" "$oldDir\uninstall.exe" -Force
        Start-App $oldDir
        Wait-For '舊版仍可使用' { try { (Invoke-RestMethod "$url/api/settings").tracks -eq 3 } catch { $false } }
    }
    Install $Setup
    if (Get-Process rondo, mpv -ErrorAction SilentlyContinue) { throw '搬完還有舊的程序' }
} else {
    # 別人的同名資料夾、放資料的地方都不能裝
    New-Item -ItemType Directory $dir | Out-Null; Set-Content "$dir\別人的.txt" '別動'
    Install $Setup 4
    if (@(Get-ChildItem $dir).Count -ne 1) { throw '動到別人的資料夾' }
    Remove-Item -Recurse $dir
    Install $Setup 4 "/D=$mine"
    if (@(Get-ChildItem $mine).Count -ne 1) { throw '裝進放資料的地方' }
    Set-PageHeap $true
    try { Install $Setup } finally { Set-PageHeap $false }
    Write-Host '通過：安裝檔沒有讀超過自己的記憶體'
}
Test-Installed

$new = [Version](Get-Item "$dir\rondo.exe").VersionInfo.ProductVersion
if ($new -le [Version]'0.4.0') { throw "版本不對：$new" }

Start-App $dir $(if ($Old) { ' --offline' }) # 全新的音樂庫沒有東西要查，照平常的方式開
Wait-For '伺服器回應，mpv 已連上' {
    try { (Invoke-RestMethod "$url/api/settings").devices.Count -gt 0 } catch { $false }
}
# 平常的安裝檔不能認得測試金鑰
if ((Get-Content "$PSScriptRoot/update.json" -Raw | ConvertFrom-Json).pubkey -eq '' -and (Invoke-RestMethod "$url/api/update").on) { throw '沒有設定金鑰卻有更新功能' }
Wait-For '視窗出現' { Test-Window }
Wait-For '介面載入' { Test-Page }
if ($Old) {
    $s = Invoke-RestMethod "$url/api/settings"
    $liked = @(Get-List "/api/tracks?kind=liked")
    if ($s.tracks -ne 3 -or $s.volume -ne 40 -or @($s.folders).Count -ne 1) { throw "設定或音樂庫沒有保留：$($s | ConvertTo-Json -Compress)" }
    if ($liked.Count -ne 1 -or $liked[0].id -ne $t[1].id) { throw '最愛沒有保留' }
    if (@(Get-List "/api/tracks?kind=recent").Count -lt 1) { throw '播放紀錄沒有保留' }
    if (@(Get-ChildItem "$data\backups\library-*.db").Count -ne 1) { throw '升級前沒有備份' }
    if ($OldVersion -ne '0.2.0' -and @(Get-ChildItem "$data\backups\external-*.db").Count -ne 1) { throw '升級前沒有備份外部資料' }
    if ($OldVersion -ne '0.2.0') {
        $o = Invoke-RestMethod "$url/api/ext/album/$($t[0].album_id)/options"
        if ($o.by -ne 'user' -or $o.state -ne 'off') { throw "手動配對沒有保留：$($o | ConvertTo-Json -Compress)" }
    }
    Write-Host "通過：從 $OldVersion 更新到 $new，資料都在"

    # 放進新專輯，不按掃描，10 秒內要出現；改名後最愛與編號不變；更正與還原備份
    $w = [Diagnostics.Stopwatch]::StartNew()
    Copy-Item $music "$music 新" -Recurse
    Wait-For '新專輯自己出現' { (Invoke-RestMethod "$url/api/settings").tracks -eq 6 }
    if ($w.Elapsed.TotalSeconds -gt 10) { throw "新專輯花了 $($w.Elapsed.TotalSeconds) 秒" }
    $file = Get-ChildItem $music -Filter *.wav | Select-Object -Index 1
    Rename-Item $file.FullName '改名.wav'
    Wait-For '改名的檔案認得' { $l = @(Get-List "/api/tracks?kind=liked"); $l.Count -eq 1 -and $l[0].id -eq $t[1].id -and $l[0].title -eq '改名' }
    Send '/api/edit' @{ kind = 'track'; ids = @($t[0].id); set = @{ title = '更正過' } }
    $bk = Join-Path $env:RUNNER_TEMP '備份 夾'; New-Item -ItemType Directory $bk -Force | Out-Null
    Send '/api/backup' @{ dir = $bk }
    Send '/api/edit' @{ kind = 'track'; ids = @($t[0].id); set = @{ title = '之後改的' } }
    $process = (Get-App).Id
    Send '/api/backup/restore' @{ path = (Get-ChildItem $bk -Filter *.rondo-backup).FullName }
    Wait-For '還原後在同一個網址重新開始' { try { @(Get-List "/api/tracks" | Where-Object title -EQ '更正過').Count -eq 1 } catch { $false } }
    if ((Get-App).Id -ne $process) { throw '還原時程式整個重開了' }
    if (@(Get-List "/api/tracks?kind=liked").Count -ne 1) { throw '還原後最愛不見了' }
}
# 手機遙控平常不聽，打開才聽，關掉就停；沒有配對只看得到配對畫面
function Test-Remote { [bool](Get-NetTCPConnection -LocalPort 7475 -State Listen -ErrorAction SilentlyContinue) }
if (Test-Remote) { throw '沒有打開手機遙控卻在聽' }
$local = @(Get-NetTCPConnection -LocalPort 7474 -State Listen).LocalAddress
if ("$local" -ne '127.0.0.1') { throw "本機介面聽到別的位址：$local" }
Send '/api/remote' @{ on = $true }
Wait-For '手機遙控開始聽' { Test-Remote }
if ((Invoke-WebRequest 'http://127.0.0.1:7475/').Content -notmatch 'pair\.js') { throw '沒有配對畫面' }
if ((Invoke-WebRequest 'http://127.0.0.1:7475/api/albums' -SkipHttpErrorCheck).StatusCode -ne 401) { throw '沒有配對卻讀得到' }
Send '/api/remote' @{ on = $false }
Wait-For '手機遙控停止聽' { -not (Test-Remote) }

$mpv = Get-Process mpv
if ($mpv.Path -ne "$dir\mpv\mpv.exe") { throw "用到別的 mpv：$($mpv.Path)" }
Start-Sleep 3
Save-Shot

$id = (Get-App).Id
[Win.Api]::PostMessage((Get-Window), 0x10, 0, 0) | Out-Null # WM_CLOSE
Wait-For '視窗關閉' { -not (Test-Window) -and -not (Test-Page) }
Start-Sleep 2
if ((Invoke-WebRequest $url).StatusCode -ne 200) { throw '關窗後伺服器沒有繼續執行' }
Start-App
Wait-For '再次啟動會叫回視窗' { (Test-Window) -and (Test-Page) }
Wait-For '只有一個執行個體' { @(Get-App).Count -eq 1 -and (Get-App).Id -eq $id }

# 執行中再更新一次：先存好再結束，資料、設定、開機啟動都留著
$run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
function Get-Run { (Get-ItemProperty $run -ErrorAction SilentlyContinue).Rondo }
$p = Invoke-RestMethod "$url/api/power"
if ($p.awake -or $p.startup -isnot [bool] -or $p.startup -or (Get-Run)) { throw "防止睡眠、開機啟動應該預設關閉：$($p | ConvertTo-Json -Compress)" }
Send '/api/power' @{ awake = $true; startup = $true }
$want = "`"$dir\rondo.exe`" --no-window --keep"
if ((Get-Run) -ne $want) { throw "開機啟動的指令不對：$(Get-Run)" }
Send '/api/do/volume' @{ to = 55 }
Install $Setup
if (Get-Process rondo, mpv -ErrorAction SilentlyContinue) { throw '更新後還有舊的程序' }
if ((Get-Run) -ne $want) { throw '更新把開機啟動刪掉了' }
Test-Installed
Start-App $dir ' --offline'
Wait-For '更新後資料還在' { try { (Invoke-RestMethod "$url/api/settings").volume -eq 55 } catch { $false } }
$p = Invoke-RestMethod "$url/api/power"
if (-not $p.awake -or -not $p.startup) { throw '更新後防止睡眠、開機啟動沒有保留' }
Send '/api/power' @{ awake = $false; startup = $false }
if ((Invoke-RestMethod "$url/api/power").awake -or (Get-Run)) { throw '防止睡眠、開機啟動關不掉' }
Send '/api/power' @{ startup = $true } # 移除程式時要一起清掉
$id = (Get-App).Id

Stop-Process -Id $id -Force
Wait-For '主程式被強制結束時 mpv 也結束' { -not (Get-Process mpv -ErrorAction SilentlyContinue) }

Install "$dir\uninstall.exe"
# 移除程式在背景繼續做：先刪資料夾，再刪捷徑、登記，最後是開機啟動
Wait-For '移除程式，連同登記與開機啟動' { -not (Test-Path $dir) -and -not (Test-Path "HKCU:\$key") -and -not (Get-Run) }
Test-Gone
if ((Get-Content "$mine\留著.txt") -ne '資料') { throw '移除程式時動到資料夾' }
if (-not (Test-Path "$data\library.db")) { throw '移除程式時資料不見了' }
