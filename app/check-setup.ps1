# 發布前檢查安裝檔的內容：個人資料、金鑰、授權、版本。有問題就停下，會列出全部的問題。
# 用法：./app/check-setup.ps1 -Setup Rondo_1.2.3_x64-setup.exe -Version 1.2.3
param(
    [Parameter(Mandatory)][string]$Setup,            # 安裝檔，或已經解開的資料夾
    [Parameter(Mandatory)][string]$Version,
    [string]$Config = "$PSScriptRoot/update.json",
    [string[]]$Mine = @(),                           # 另外不能出現的字
    [string[]]$Also = @()                            # 要一起發布的其他檔案，例如更新資訊
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot/..").Path
$bad = [Collections.Generic.List[string]]::new()
$latin = [Text.Encoding]::Latin1
$made = $null
$from = Get-Item $Setup
if ($from.PSIsContainer) { $dir = $from.FullName } else {
    $7z = (Get-Command 7z -ErrorAction SilentlyContinue)?.Source ?? "$env:ProgramFiles\7-Zip\7z.exe"
    if (-not (Test-Path $7z)) { throw '需要 7-Zip：winget install 7zip.7zip' }
    $dir = $made = (New-Item -ItemType Directory (Join-Path ([IO.Path]::GetTempPath()) "rondo-check-$([guid]::NewGuid().ToString('N'))")).FullName
    & $7z x -y "-o$dir" $from.FullName | Out-Null
    if ($LASTEXITCODE) { Remove-Item $dir -Recurse; throw '安裝檔解不開' }
}
try {
    $files = @{}
    foreach ($f in Get-ChildItem $dir -Recurse -File -Force) { $files[[IO.Path]::GetRelativePath($dir, $f.FullName).Replace('\', '/')] = $f.FullName }

    # ---------- 只有該有的檔案 ----------
    $same = @{ 'licenses/THIRD-PARTY.md' = "$root/app/licenses/THIRD-PARTY.md" }
    foreach ($f in Get-ChildItem "$root/app/licenses/mpv" -File) { $same["mpv/$($f.Name)"] = $f.FullName }
    foreach ($f in Get-ChildItem "$root/app/licenses" -Directory | Where-Object Name -NotIn 'mpv', 'rust' | Get-ChildItem -File) { $same["licenses/$($f.Directory.Name)/$($f.Name)"] = $f.FullName }
    # rust 資料夾是產生 THIRD-PARTY.txt 用的材料，不單獨附上
    foreach ($n in 'rondo.exe', 'rondo-tool.exe', 'mpv/mpv.exe', 'licenses/THIRD-PARTY.txt') { if (-not $files[$n]) { $bad.Add("少了 $n") } }
    foreach ($n in $files.Keys) {
        if ($n -notin 'rondo.exe', 'rondo-tool.exe', 'uninstall.exe', 'mpv/mpv.exe', 'licenses/THIRD-PARTY.txt' -and $n -notlike '$PLUGINSDIR/*' -and -not $same.ContainsKey($n)) { $bad.Add("多了不認得的檔案：$n") }
    }

    # ---------- 授權 ----------
    foreach ($n in $same.Keys) {
        if (-not $files[$n]) { $bad.Add("少了授權：$n") }
        elseif ([IO.File]::ReadAllText($files[$n]).Replace("`r", '') -cne [IO.File]::ReadAllText($same[$n]).Replace("`r", '')) { $bad.Add("授權和版控裡的不同：$n") }
    }

    # ---------- 個人資料與金鑰 ----------
    $words = @($Mine) + $root + $HOME + $env:COMPUTERNAME + (git -C $root config --default '' user.email) + ($HOME -replace '^.*[\\/](?=[^\\/]+[\\/][^\\/]+$)')
    # 太短的名字到處都是，只在路徑裡找
    $words = $words | Where-Object { "$_".Length -ge 5 } | ForEach-Object { $_; $_.Replace('\', '/'); $_.Replace('\', '\\') } | Sort-Object -Unique
    $pub = "$((Get-Content $Config -Raw | ConvertFrom-Json).pubkey)".Trim()
    $scan = @{} + $files
    if (-not $from.PSIsContainer) { $scan[$from.Name] = $from.FullName }
    foreach ($f in $Also) { $scan[(Split-Path $f -Leaf)] = (Resolve-Path $f).Path }
    $found = $false
    foreach ($n in $scan.Keys) {
        $raw = $latin.GetString([IO.File]::ReadAllBytes($scan[$n]))
        $flat = $raw.Replace("`0", '') # UTF-16 的英數字拿掉 0 就和 UTF-8 一樣
        foreach ($w in $words) {
            if ($flat.Contains($latin.GetString([Text.Encoding]::UTF8.GetBytes($w)), 'OrdinalIgnoreCase') -or $raw.Contains($latin.GetString([Text.Encoding]::Unicode.GetBytes($w)), 'OrdinalIgnoreCase')) { $bad.Add("$n 裡有個人資料：$w") }
        }
        # 別人做的 mpv 裡有它自己的建置路徑，不是我們的
        if ($n -ne 'mpv/mpv.exe') {
            $m = [regex]::Match($flat, '(?i)[a-z]:[\\/]+Users[\\/]+[^\\/\x00-\x1f"<>|:*?]{1,40}[\\/]')
            if ($m.Success) { $bad.Add("$n 裡有使用者資料夾：$($m.Value)") }
        }
        if ($flat -match 'gh[pousr]_[A-Za-z0-9]{36}|github_pat_[A-Za-z0-9_]{40}') { $bad.Add("$n 裡有 GitHub 權杖") }
        if ($flat -match '-----BEGIN [A-Z ]*PRIVATE KEY-----\s+[A-Za-z0-9+/=]{40}') { $bad.Add("$n 裡有私鑰") }
        # minisign 的公鑰、私鑰、簽章都是這個開頭；程式裡只能有設定檔的那一把公鑰
        foreach ($m in [regex]::Matches($flat, 'dW50cnVzdGVkIGNvbW1lbnQ6[A-Za-z0-9+/]+=*')) {
            $what = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($m.Value.TrimEnd('=').PadRight([math]::Ceiling($m.Value.TrimEnd('=').Length / 4) * 4, '=')))
            # 正常的簽章也會寫「signature from tauri secret key」，不是私鑰
            if ($what -match '^untrusted comment: (?!signature from )[^\n]*secret key') { $bad.Add("$n 裡有更新用的私鑰") }
            elseif ($n -in $Also.ForEach({ Split-Path $_ -Leaf })) { }
            elseif ($pub -and $m.Value.TrimEnd('=') -eq $pub.TrimEnd('=')) { if ($n -eq 'rondo.exe') { $found = $true } }
            else { $bad.Add("$n 裡有不認得的更新公鑰") }
        }
    }
    if ($pub -and -not $found) { $bad.Add('rondo.exe 裡沒有設定檔的公鑰') }

    # ---------- 版本 ----------
    $wide = { param($s) [regex]::Escape(($s.ToCharArray() -join "`0") + "`0") }
    $says = "$(& $wide 'ProductVersion')\0+$(& $wide $Version)\0\0"
    $check = @('rondo.exe') + $(if (-not $from.PSIsContainer) { $from.Name })
    foreach ($n in $check) { if ($scan[$n] -and $latin.GetString([IO.File]::ReadAllBytes($scan[$n])) -notmatch $says) { $bad.Add("$n 的版本不是 $Version") } }
    if (-not $from.PSIsContainer -and $from.Name -ne "Rondo_${Version}_x64-setup.exe") { $bad.Add("檔名不對：$($from.Name)") }

    if ($bad.Count) { $bad | Sort-Object | ForEach-Object { Write-Host "不行：$_" }; throw "安裝檔有 $($bad.Count) 個問題，不能發布" }
    Write-Host "通過：$($files.Count) 個檔案，沒有個人資料與測試金鑰，授權齊全，版本 $Version"
} finally {
    if ($made) { Remove-Item $made -Recurse -Force }
}
