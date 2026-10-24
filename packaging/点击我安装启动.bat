@echo off
chcp 65001 >nul 2>&1
setlocal EnableDelayedExpansion

rem ============================================================================
rem  Bili-rs 一键安装
rem
rem  双击后自动：提权 -> 导入证书 -> 安装 MSIX -> 结束
rem  装好后从开始菜单打开 Bili-rs（本脚本不自动启动应用）。
rem
rem  设计要点（都踩过坑，别随意简化）：
rem   1) 必须提权。证书要写进"本地计算机"的受信任人存储，非管理员 certutil
rem      直接返回 0x80070005 拒绝访问。
rem   2) 证书必须装到 LocalMachine 而非 CurrentUser。MSIX 包签名校验走机器级
rem      信任存储，只装当前用户的话 Add-AppxPackage 报 0x800B0109。
rem   3) 文件必须是 UTF-8 无 BOM + CRLF 换行。带 BOM 时 cmd 会解析失败整脚本
rem      静默不执行；纯 LF 换行同理（Linux 下编辑后务必转回 CRLF）。
rem   4) 自提权不能对 .bat 直接 Start-Process -Verb RunAs，要用 $env:ComSpec /c。
rem ============================================================================

title Bili-rs 安装程序

rem ---------------------------------------------------------------- 自提权
rem  net session 探测管理员；不是就用 RunAs 重新拉起本脚本。
rem
rem  两个坑（都验证过）：
rem   1) 不能对 .bat 直接 Start-Process -Verb RunAs —— 系统没给 .bat 注册 RunAs
rem      关联，会报 "No application is associated with the specified file"。
rem      必须用 $env:ComSpec + '/c' 包一层。
rem   2) 路径两侧的引号不能写字面量 \" —— cmd 转义会把它们吃掉，子进程拿不到
rem      正确路径而静默退出。用 [char]34 拼引号，绕开整层转义。
net session >nul 2>&1
if not "%errorlevel%"=="0" (
    echo.
    echo   需要管理员权限，正在请求提升，请在弹窗中点"是"...
    echo.
    powershell -NoProfile -ExecutionPolicy Bypass -Command ^
        "try { Start-Process -FilePath $env:ComSpec -ArgumentList '/c',([string][char]34 + '%~f0' + [string][char]34) -Verb RunAs -Wait -ErrorAction Stop } catch { Write-Host '提权被取消或失败。' -ForegroundColor Red; exit 1 }"
    if not "!errorlevel!"=="0" (
        echo.
        echo [提示] 提权未完成。可右键本文件 - "以管理员身份运行"。
        pause
    )
    exit /b 0
)

set "SCRIPT_DIR=%~dp0"
set "MSIX_PATH=%SCRIPT_DIR%bili-rs.msix"
set "CER_PATH=%SCRIPT_DIR%bili-rs.cer"
set "PKG_NAME=BiliRs"

echo ============================================================
echo    Bili-rs 安装程序
echo ============================================================
echo.

if not exist "%MSIX_PATH%" (
    echo [错误] 找不到安装包：%MSIX_PATH%
    echo        请把本脚本与 bili-rs.msix、bili-rs.cer 放在同一文件夹。
    goto :fail
)
if not exist "%CER_PATH%" (
    echo [错误] 找不到证书：%CER_PATH%
    echo        请把本脚本与 bili-rs.msix、bili-rs.cer 放在同一文件夹。
    goto :fail
)

rem ---------------------------------------------------------------- 导入证书
echo [1/2] 导入签名证书...
certutil -addstore -f "TrustedPeople" "%CER_PATH%" >nul 2>&1
if not "%errorlevel%"=="0" (
    echo [错误] 证书导入失败。
    echo        请以管理员身份手动执行：
    echo        certutil -addstore -f TrustedPeople "%CER_PATH%"
    goto :fail
)
echo       完成 - 已装入 本地计算机\受信任人
echo.

rem ---------------------------------------------------------------- 安装 MSIX
rem  先试 ForceUpdateFromAnyVersion 直接覆盖（保留用户数据）；
rem  失败再卸旧版重装兜底。同版本号换内容时 MSIX 会报 0x80073CFB，
rem  所以我们发布时用递增的 Version（见 AppxManifest.xml）来避免走兜底。
echo [2/2] 安装应用...
powershell -NoProfile -ExecutionPolicy Bypass -Command ^
    "$ErrorActionPreference='Stop'; $msix='%MSIX_PATH%'; $name='%PKG_NAME%';" ^
    "try { Add-AppxPackage -Path $msix -ForceUpdateFromAnyVersion -ErrorAction Stop; Write-Host '      安装成功'; exit 0 }" ^
    "catch {" ^
    "  Write-Host ('      覆盖安装未完成：' + $_.Exception.Message) -ForegroundColor Yellow;" ^
    "  Write-Host '      清除旧版本后重试（应用的登录状态会重置）...';" ^
    "  try { Get-AppxPackage -Name $name -ErrorAction SilentlyContinue | Remove-AppxPackage -ErrorAction Stop } catch {};" ^
    "  try { Add-AppxPackage -Path $msix -ErrorAction Stop; Write-Host '      安装成功'; exit 0 }" ^
    "  catch { Write-Host ('      安装失败：' + $_.Exception.Message) -ForegroundColor Red; exit 1 } }"
if not "%errorlevel%"=="0" (
    echo.
    echo [错误] 安装失败。常见原因：
    echo        - 证书未导入成功（确认 [1/2] 显示"完成"）
    echo        - 系统未开启"开发者模式"，或组策略禁止侧载
    echo        - Bili-rs 仍在运行，先完全退出再试
    goto :fail
)
echo.

echo.
echo ============================================================
echo    安装完成！请从开始菜单打开 Bili-rs。
echo    本窗口 5 秒后自动关闭。
echo ============================================================
timeout /t 5 /nobreak >nul
exit /b 0

:fail
echo.
echo ============================================================
echo    安装未完成，请按上面提示排查。
echo ============================================================
echo.
pause
exit /b 1
