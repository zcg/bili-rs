<#
.SYNOPSIS
    把 bili-rs 打成自包含（self-contained）MSIX 并签名。

.DESCRIPTION
    为什么是「自包含」：
        build.rs 调 windows_reactor_setup::as_self_contained()，把 Windows App SDK
        2.5.1 的运行时（33 个 dll + 3 个 .pri + 语言资源）拷到 target/<profile>/ 下。
        本脚本把它们**原样打进 MSIX**，且 packaging\AppxManifest.xml 里**不声明任何
        Microsoft.WindowsAppRuntime 的 PackageDependency**。因此目标机器无需安装
        Windows App SDK / Windows App Runtime，WinUI 3 也能启动。

    由此产生两条硬约束，改脚本时必须守住：
        1. --skip-pri 不能去掉。包里的 resources.pri 是 **Windows App SDK 自带的**，
           不是应用的资源索引。让 winapp 跑 makepri 会把它覆盖成一张只含 Assets 的
           空表，XAML 控件随即加载失败。本脚本会在打包后校验其 SHA256 未变。
        2. 清单的 Publisher 必须与签名证书 Subject 逐字相同（都是 CN=BiliRs），
           否则 makeappx / signtool 报 0x800B0109 之类的证书链错。

    语言资源只保留 zh-CN + en-us：91 个语言目录占约 3 MB / 180 个文件，去掉 89 个
    只省 2.9 MB 但把包从 ~200 个文件降到 50 个，对下载体积几乎无影响，却能让
    非中/英系统的用户看到正确的界面框架文案。

.PARAMETER SkipCert
    只重新打包，用已有证书签名；不重新生成证书（换证书会使 thumbprint 变化，
    已经导入过旧 .cer 的用户必须重新导入）。

.PARAMETER SourceDir
    载荷来源目录。默认 target\x86_64-pc-windows-msvc\release —— 即 reactor-setup
    拷好自包含运行时的那份产物。

.EXAMPLE
    .\packaging\package-msix.ps1
    完整流程：暂存 → 打包 → 签名 → 校验。

.EXAMPLE
    .\packaging\package-msix.ps1 -SkipCert
    重新打包但不换证书（日常出包用这个）。
#>
[CmdletBinding()]
param(
    [switch]$SkipCert,
    [string]$SourceDir = "$PSScriptRoot\..\target\x86_64-pc-windows-msvc\release",
    [string]$OutDir    = "$PSScriptRoot\..\msix"
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$RepoRoot    = (Resolve-Path "$PSScriptRoot\..").Path
$SourceDir   = (Resolve-Path $SourceDir).Path
$OutDir      = [IO.Path]::GetFullPath($OutDir)
$Manifest    = Join-Path $PSScriptRoot 'AppxManifest.xml'
$AssetsDir   = Join-Path $PSScriptRoot 'Assets'
$StagingDir  = Join-Path $OutDir 'staging'
$PfxPath     = Join-Path $OutDir 'bili-rs.pfx'
$CerPath     = Join-Path $OutDir 'bili-rs.cer'
$PassPath    = Join-Path $OutDir 'bili-rs.pfx.pass'
$MsixPath    = Join-Path $OutDir 'bili-rs.msix'

# 保留的语言目录。其余 ~89 个是 Windows App SDK 全量语言包，对本项目无价值。
$KeepLanguages = @('zh-CN', 'en-us')

function Step($msg) { Write-Host "`n==> $msg" -ForegroundColor Cyan }
function Ok($msg)   { Write-Host "    [ok] $msg" -ForegroundColor Green }
function Warn($msg) { Write-Host "    [!!] $msg" -ForegroundColor Yellow }
function Die($msg)  { throw $msg }

# ---------------------------------------------------------------- 前置检查
Step '前置检查'
if (-not (Get-Command winapp -ErrorAction SilentlyContinue)) {
    Die '找不到 winapp CLI。安装：dotnet tool install -g Microsoft.WindowsAppSDK.CLI'
}
if (-not (Test-Path (Join-Path $SourceDir 'bili-rs.exe'))) {
    Die "来源目录没有 bili-rs.exe：$SourceDir`n先构建：cargo build --release --target x86_64-pc-windows-msvc"
}
if (-not (Test-Path $Manifest)) { Die "找不到清单：$Manifest" }
if (-not (Test-Path $AssetsDir)) { Die "找不到图标资源：$AssetsDir" }

# 清单 Publisher 必须与证书 Subject 一致，先从清单读出来备查
[xml]$manifestXml = Get-Content $Manifest -Raw
$ns = New-Object Xml.XmlNamespaceManager($manifestXml.NameTable)
$ns.AddNamespace('m', 'http://schemas.microsoft.com/appx/manifest/foundation/windows10')
$publisher = $manifestXml.SelectSingleNode('/m:Package/m:Identity', $ns).Publisher
$identity  = $manifestXml.SelectSingleNode('/m:Package/m:Identity', $ns).Name
$version   = $manifestXml.SelectSingleNode('/m:Package/m:Identity', $ns).Version
$exeInPkg  = $manifestXml.SelectSingleNode('/m:Package/m:Applications/m:Application', $ns).Executable
Ok "清单 Identity=$identity  Version=$version  Publisher=$publisher"
Ok "清单 Executable=$exeInPkg（包内相对路径，不能是 target\... ）"

if (-not (Test-Path $OutDir)) { New-Item -ItemType Directory -Path $OutDir -Force | Out-Null }

# ---------------------------------------------------------------- 证书
Step '签名证书'
if ($SkipCert -and (Test-Path $PfxPath)) {
    Ok "复用现有证书（-SkipCert）"
} else {
    if (-not (Test-Path $PassPath)) {
        # 32 字节随机 -> Base64 -> 去掉 +/= 三个 URL/命令行不安全字符
        $raw = New-Object byte[] 24
        [Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($raw)
        $pass = [Convert]::ToBase64String($raw).TrimEnd('=').Replace('+', 'a').Replace('/', 'b')
        Set-Content $PassPath $pass -NoNewline -Encoding ascii
    }
    $pass = Get-Content $PassPath -Raw
    Warn "重新生成证书 —— thumbprint 会变，务必把新 $CerPath 重新发给所有用户"
    & winapp cert generate --manifest $Manifest --output $PfxPath --password $pass `
        --valid-days 1095 --export-cer --if-exists Overwrite -q
    if ($LASTEXITCODE -ne 0) { Die "winapp cert generate 失败（exit $LASTEXITCODE）" }
}
if (-not (Test-Path $PfxPath)) { Die "证书不存在：$PfxPath" }
if (-not (Test-Path $PassPath)) { Die "找不到证书密码文件：$PassPath" }
$pass = Get-Content $PassPath -Raw

$pfx = [Security.Cryptography.X509Certificates.X509Certificate2]::new($PfxPath, $pass, 'Exportable, PersistKeySet')
Ok "证书 Subject=$($pfx.Subject)  有效期 $($pfx.NotBefore.ToString('yyyy-MM-dd')) → $($pfx.NotAfter.ToString('yyyy-MM-dd'))"
Ok "thumbprint = $($pfx.Thumbprint)"
if ($pfx.Subject -ne $publisher) {
    Die "证书 Subject ($($pfx.Subject)) 与清单 Publisher ($publisher) 不一致 —— signtool 会拒绝签名。请改清单或用 -SkipCert=false 重新生成。"
}
if (-not (Test-Path $CerPath)) { Die "缺少公开证书 $CerPath（用户导入的就是它）" }

# ---------------------------------------------------------------- 暂存布局
Step '暂存布局（自包含载荷）'
if (Test-Path $StagingDir) { Remove-Item $StagingDir -Recurse -Force }
New-Item -ItemType Directory -Path $StagingDir -Force | Out-Null

# 只取 dll / pri —— 排除 bili_rs.pdb（106 MB，仅供符号化，不进包）、
# bili-rs.d（cargo 依赖清单）、.cargo-* 锁文件
$payload = Get-ChildItem $SourceDir -File | Where-Object { $_.Extension -in '.dll', '.pri' }
$payload | Copy-Item -Destination $StagingDir
Copy-Item (Join-Path $SourceDir 'bili-rs.exe') $StagingDir

# 语言目录：只保留 $KeepLanguages
$langSrc = Get-ChildItem $SourceDir -Directory | Where-Object { $_.Name -match '^[a-z]{2}(-[A-Za-z]+)?$' }
$dropped = $langSrc | Where-Object { $_.Name -notin $KeepLanguages }
foreach ($l in $KeepLanguages) {
    $p = Join-Path $SourceDir $l
    if (Test-Path $p) { Copy-Item $p $StagingDir -Recurse } else { Warn "来源目录没有语言目录 $l" }
}

# XAML 框架自带资源目录（map.html / NoiseAsset_256x256_PNG.png）
$xamlRes = Join-Path $SourceDir 'Microsoft.UI.Xaml'
if (Test-Path $xamlRes) { Copy-Item $xamlRes $StagingDir -Recurse }
Copy-Item $AssetsDir $StagingDir -Recurse

# 打包前记下 resources.pri 的哈希，事后比对（见 .DESCRIPTION 约束 1）
$priName  = 'resources.pri'
$priPath  = Join-Path $StagingDir $priName
if (-not (Test-Path $priPath)) { Die "暂存目录缺少 $priName —— 自包含运行时没被拷过来，检查 build.rs 的 as_self_contained()" }
$priHashBefore = (Get-FileHash $priPath -Algorithm SHA256).Hash

$files = Get-ChildItem $StagingDir -Recurse -File
Ok ("暂存 {0} 个文件，{1:N1} MB（丢弃 {2} 个语言目录）" -f $files.Count, (($files | Measure-Object Length -Sum).Sum / 1MB), $dropped.Count)
Ok "resources.pri 基准 SHA256 = $priHashBefore"

# ---------------------------------------------------------------- 打包 + 签名
Step '打包并签名（makeappx + signtool）'
if (Test-Path $MsixPath) { Remove-Item $MsixPath -Force }
& winapp package $StagingDir --manifest $Manifest --output $MsixPath `
    --cert $PfxPath --cert-password $pass --skip-pri -q
if ($LASTEXITCODE -ne 0) { Die "winapp package 失败（exit $LASTEXITCODE）" }
if (-not (Test-Path $MsixPath)) { Die "没有产出 $MsixPath" }

# ---------------------------------------------------------------- 校验
Step '校验产出'
$msixMB = [math]::Round((Get-Item $MsixPath).Length / 1MB, 1)
Ok "MSIX: $MsixPath  ($msixMB MB)"

# 1) resources.pri 没被 makepri 覆盖
$unpack = Join-Path ([IO.Path]::GetTempPath()) "bili-msix-verify-$PID"
Remove-Item $unpack -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory $unpack -Force | Out-Null
Copy-Item $MsixPath (Join-Path $unpack 'p.zip')
Expand-Archive (Join-Path $unpack 'p.zip') (Join-Path $unpack 'x') -Force
$priHashAfter = (Get-FileHash (Join-Path $unpack "x\$priName") -Algorithm SHA256).Hash
if ($priHashAfter -ne $priHashBefore) {
    Die "$priName 被覆盖了（$priHashBefore -> $priHashAfter）。--skip-pri 必须保留。"
}
Ok "$priName 未被覆盖"

# 2) 清单里没有框架包依赖（自包含的关键判据）
#    用 SelectNodes 而非属性访问：Set-StrictMode 下访问不存在的节点属性会直接抛错，
#    而「没有 PackageDependency」恰恰是这里期望的结果。
[xml]$packed = Get-Content (Join-Path $unpack 'x\AppxManifest.xml') -Raw
$ns2 = New-Object Xml.XmlNamespaceManager($packed.NameTable)
$ns2.AddNamespace('m', 'http://schemas.microsoft.com/appx/manifest/foundation/windows10')
$pkgDepNodes = $packed.SelectNodes('/m:Package/m:PackageDependency', $ns2)
if ($pkgDepNodes.Count -gt 0) {
    $names = @($pkgDepNodes | ForEach-Object { $_.GetAttribute('Name') }) -join ', '
    Die "包内清单出现 PackageDependency：$names —— 这会让目标机去装框架包，自包含失效。"
}
Ok '包内清单无 PackageDependency（真自包含）'

# 2b) Executable 必须是包内相对路径，且该文件真的在包里
$exeNode = $packed.SelectSingleNode('/m:Package/m:Applications/m:Application', $ns2)
$exeName = $exeNode.GetAttribute('Executable')
if (-not (Test-Path (Join-Path $unpack "x\$exeName"))) {
    Die "清单声明的 Executable=$exeName 在包内不存在"
}
Ok "包内 Executable=$exeName 存在且为包根相对路径"

# 3) 签名可验证
& winapp tool signtool verify /pa $MsixPath 2>&1 | Out-Null
if ($LASTEXITCODE -ne 0) { Die 'signtool verify 失败' }
Ok 'Authenticode 签名验证通过'

Remove-Item $unpack -Recurse -Force -ErrorAction SilentlyContinue

# ---------------------------------------------------------------- 交付
Write-Host ''
Write-Host '================ 交付物 ================' -ForegroundColor Yellow
Write-Host "  安装包   : $MsixPath  ($msixMB MB)"
Write-Host "  用户导入 : $CerPath"
Write-Host "             Subject   = $($pfx.Subject)"
Write-Host "             Thumbprint= $($pfx.Thumbprint)"
Write-Host "             有效期     = $($pfx.NotBefore.ToString('yyyy-MM-dd')) → $($pfx.NotAfter.ToString('yyyy-MM-dd'))"
Write-Host ''
Write-Host '用户侧安装步骤（发给用户的两步）:' -ForegroundColor Yellow
Write-Host "  1) 双击 $CerPath → 「安装证书」→ 选「本地计算机」→ 需管理员"
Write-Host '     （必须装到「本地计算机」，只装「当前用户」Add-AppxPackage 会报 0x800B0109）'
Write-Host "  2) 双击 $MsixPath → 「安装」"
Write-Host ''
Write-Host '首次安装证书后，签名状态会变成「已信任」；证书到期前若换证书需重新分发 .cer。' -ForegroundColor DarkGray
