# 在使用者自己的電腦上做一個可以發布的版本：編譯、簽章、產生更新資訊、檢查內容。不會上傳，上傳是 publish.ps1。
# 演練：./app/release.ps1　用臨時金鑰走完全部步驟，做出來的檔案最後會刪掉
# 正式：./app/release.ps1 -Key D:\鑰匙\rondo.key -Notes 更新內容.txt
param(
    [string]$Key,                                    # 私鑰檔，不可以放在儲存庫裡；沒給就是演練
    [string]$Notes,                                  # 更新內容的文字檔
    [string]$Out = "$PSScriptRoot/../release",
    [string]$Config = "$PSScriptRoot/update.json",   # 以下兩個只有測試才會改
    [string]$Version
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$root = (Resolve-Path "$PSScriptRoot/..").Path
$drill = -not $Key
if (-not (Get-Command 7z -ErrorAction SilentlyContinue) -and -not (Test-Path "$env:ProgramFiles\7-Zip\7z.exe")) { throw '需要 7-Zip：winget install 7zip.7zip' }
if ($drill) {
    $temp = (New-Item -ItemType Directory (Join-Path ([IO.Path]::GetTempPath()) "rondo-drill-$PID")).FullName
    try {
        npx --yes '@tauri-apps/cli@2.13.1' signer generate --ci -p drill -w "$temp/drill.key" | Out-Null
        $u = 'https://example.invalid/'
        @{ pubkey = (Get-Content "$temp/drill.key.pub" -Raw).Trim(); stable = "${u}stable.json"; beta = "${u}beta.json"; files = $u; hosts = @() } | ConvertTo-Json | Set-Content "$temp/update.json"
        $v = if ($Version) { $Version } else { [regex]::Match((Get-Content "$root/Cargo.toml" -Raw), '(?m)^version = "(.+?)"').Groups[1].Value }
        if (git -C $root status --porcelain) { Write-Host '注意：還有沒提交的修改，正式發布時會停下' }
        if (-not (Get-Content $Config -Raw | ConvertFrom-Json).pubkey) { Write-Host '注意：app/update.json 還沒有填公鑰與網址' }
        & "$PSScriptRoot/get-mpv.ps1"
        $old = $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD
        $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = 'drill'
        try { & $PSCommandPath -Key "$temp/drill.key" -Notes $Notes -Out "$temp/out" -Config "$temp/update.json" -Version $v } finally { $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = $old }
        Write-Host '演練完成：全部步驟都通過，沒有發布，臨時的檔案已刪除'
    } finally {
        Remove-Item $temp -Recurse -Force
        # 這個安裝檔認得臨時金鑰，不能留著被拿去用
        Remove-Item "$root/target/release/bundle/nsis/Rondo_*-setup.exe", "$root/target/release/rondo.exe" -ErrorAction SilentlyContinue
    }
    return
}
$Key = (Resolve-Path $Key).Path
$Config = (Resolve-Path $Config).Path
if ($Key.StartsWith($root, 'OrdinalIgnoreCase')) { throw '私鑰放在儲存庫裡，請先移到別的地方' }
$c = Get-Content $Config -Raw | ConvertFrom-Json
if (-not ($c.pubkey -and $c.stable -and $c.beta -and $c.files)) { throw 'app/update.json 還沒有填公鑰與網址' }
$real = -not $Version
if ($real) {
    if ($Config -ne (Resolve-Path "$PSScriptRoot/update.json").Path) { throw '正式發布只能用 app/update.json' }
    $Version = [regex]::Match((Get-Content "$root/Cargo.toml" -Raw), '(?m)^version = "(.+?)"').Groups[1].Value
    if (git -C $root status --porcelain) { throw '還有沒提交的修改，發布的版本必須對得上提交' }
}
if ($Version -notmatch '^\d+\.\d+\.\d+(-beta\.\d+)?$') { throw "版本只能是 1.2.3 或 1.2.3-beta.4：$Version" }

# 編譯時不需要私鑰，也不讓任何建置步驟看得到
$old = $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD
Get-ChildItem Env:TAURI_SIGNING_* | Remove-Item
$env:RONDO_UPDATE_CONFIG = $Config
# 程式裡會留下原始碼的完整路徑，也就是使用者名稱；換成固定的字
$flags = $env:CARGO_ENCODED_RUSTFLAGS
# 這個選項只管 Rust；套件裡的 C 程式照樣寫進完整路徑，所以套件要放在沒有使用者名稱的資料夾
$home0 = $env:CARGO_HOME
$cargo = if ($env:ProgramData) { "$env:ProgramData\rondo-cargo" } else { "$HOME/.cargo" }
if (-not (Test-Path $cargo)) {
    New-Item -ItemType Directory $cargo | Out-Null
    # 只有自己能寫，別的帳號不能動要編進去的程式
    if ($env:ProgramData) { icacls $cargo /inheritance:r /grant:r "*$([Security.Principal.WindowsIdentity]::GetCurrent().User.Value):(OI)(CI)F" | Out-Null }
}
$env:CARGO_ENCODED_RUSTFLAGS = @("--remap-path-prefix=$((Resolve-Path $cargo).Path)=cargo", "--remap-path-prefix=$root=rondo", '-Clink-arg=/PDBALTPATH:%_PDB%') -join [char]0x1f
$name = "Rondo_${Version}_x64-setup.exe"
$made = "$root/target/release/bundle/nsis/$name"
Remove-Item $made -ErrorAction SilentlyContinue
$override = Join-Path ([IO.Path]::GetTempPath()) "rondo-$PID.json"
try {
    @{ version = $Version } | ConvertTo-Json | Set-Content $override
    if ($real) { & "$PSScriptRoot/get-mpv.ps1" }
    Push-Location $PSScriptRoot
    $env:CARGO_HOME = $cargo
    cargo build --locked --release -p rondo-core
    npx --yes '@tauri-apps/cli@2.13.1' build --config installer.json --config $override
} finally {
    $env:CARGO_HOME = $home0
    Pop-Location
    Remove-Item $override
    Remove-Item Env:RONDO_UPDATE_CONFIG
    $env:CARGO_ENCODED_RUSTFLAGS = $flags
}

$dir = New-Item -ItemType Directory -Force "$Out/$Version"
$file = "$dir/$name"
Copy-Item $made $file
$env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = if ($null -ne $old) { $old } else { Read-Host '私鑰密碼' -MaskInput }
try {
    # 版本寫進簽章，舊的安裝檔就不能冒充新版
    npx --yes '@tauri-apps/cli@2.13.1' signer sign -f $Key --app-version $Version $file | Out-Null
} finally {
    if ($null -ne $old) { $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = $old } else { Remove-Item Env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD }
}
$sig = (Get-Content "$file.sig" -Raw).Trim()
$text = if ($Notes) { (Get-Content $Notes -Raw).Trim() } else { '' }
$info = [ordered]@{ version = $Version; notes = $text; pub_date = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
    platforms = @{ 'windows-x86_64' = @{ signature = $sig; url = "$($c.files)v$Version/$name" } } } | ConvertTo-Json -Depth 5
# 正式版兩個頻道都收得到
$feeds = if ($Version -match 'beta') { 'beta' } else { 'stable', 'beta' }
foreach ($f in $feeds) {
    [IO.File]::WriteAllText("$dir/$f.json", $info)
    & "$root/target/release/rondo-tool.exe" check-update $Config $f "$dir/$f.json" $file
}
(Get-FileHash $file -Algorithm SHA256).Hash.ToLower() + "  $name" | Set-Content "$dir/SHA256.txt"
Remove-Item "$file.sig"
$todo = & "$PSScriptRoot/check-setup.ps1" -Setup $file -Version $Version -Config $Config -Also ($feeds | ForEach-Object { "$dir/$_.json" })
Write-Host "完成：$dir"
$todo | ForEach-Object { Write-Host "給別人之前要補：$_" }
Write-Host "接下來：./app/publish.ps1 -Dir `"$dir`" -Source <mpv 的原始碼包>"
