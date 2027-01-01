# 打包 MSIX（微软官方 makeappx，无需 Visual Studio）
# 上架 Microsoft Store 时用 -Publisher / -IdentityName 传入 Partner Center 保留的值。
param(
    [string]$Publisher = "CN=RecentFolderDock",
    [string]$IdentityName = "cscb603.RecentFolderDock",
    [string]$Version = "4.1.1.0",
    [string]$SignThumbprint = ""
)

$ErrorActionPreference = "Stop"
$root = $PSScriptRoot
$makeappx = "C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64\makeappx.exe"
$signtool = "C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64\signtool.exe"
$staging = Join-Path $root "_tmp\2027-01-01-msix\pkg"
$output = Join-Path $root "release\最近文件夹快跳.msix"

if (-not (Test-Path $makeappx)) { throw "未找到 makeappx.exe：$makeappx" }
if (-not (Test-Path (Join-Path $root "target\release\recent-folder-dock.exe"))) {
    throw "请先执行 cargo build --release"
}

# 组装打包目录（中间产物仅进 _tmp）
if (Test-Path $staging) { Remove-Item -LiteralPath $staging -Recurse -Force -Confirm:$false }
New-Item -ItemType Directory -Path (Join-Path $staging "assets") -Force | Out-Null
Copy-Item -LiteralPath (Join-Path $root "target\release\recent-folder-dock.exe") -Destination (Join-Path $staging "recent-folder-dock.exe")
Copy-Item -LiteralPath (Join-Path $root "assets\icon150.png") -Destination (Join-Path $staging "assets\icon150.png")
Copy-Item -LiteralPath (Join-Path $root "assets\icon44.png") -Destination (Join-Path $staging "assets\icon44.png")

$manifest = Get-Content -LiteralPath (Join-Path $root "AppxManifest.xml") -Raw -Encoding UTF8
$manifest = $manifest -replace 'Publisher="[^"]*"', "Publisher=`"$Publisher`""
$manifest = $manifest -replace 'Name="[^"]*"\s+Version="[^"]*"', "Name=`"$IdentityName`"`n            Version=`"$Version`""
[System.IO.File]::WriteAllText((Join-Path $staging "AppxManifest.xml"), $manifest, (New-Object System.Text.UTF8Encoding($false)))

# 打包
& $makeappx pack /d $staging /p $output /o
if ($LASTEXITCODE -ne 0) { throw "makeappx 打包失败，退出码 $LASTEXITCODE" }

# 可选签名（本地测试用自签名证书；上架 Store 由微软重签，无需签名）
if ($SignThumbprint -ne "") {
    if (-not (Test-Path $signtool)) { throw "未找到 signtool.exe：$signtool" }
    & $signtool sign /sha1 $SignThumbprint /fd SHA256 $output
    if ($LASTEXITCODE -ne 0) { throw "signtool 签名失败" }
}

# 成功后自动清理 staging
Remove-Item -LiteralPath $staging -Recurse -Force -Confirm:$false
Get-Item -LiteralPath $output | Select-Object FullName, Length
