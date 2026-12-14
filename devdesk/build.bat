@echo off
setlocal

set "RUSTUP_HOME=D:\toolchain\rustup"
set "CARGO_HOME=D:\toolchain\cargo"
set "TMP=D:\toolchain\tmp"
set "TEMP=D:\toolchain\tmp"
set "PATH=D:\toolchain\cargo\bin;%PATH%"

cd /d "%~dp0"

echo [1/4] Building release...
cargo build --release
if errorlevel 1 goto fail

echo [2/4] Copying binary...
if not exist release mkdir release
copy /y "target\release\devdesk.exe" "release\devdesk.exe" >nul
if errorlevel 1 goto fail

echo [3/4] Copying WebView2Loader.dll...
if not exist "release\WebView2Loader.dll" (
  if exist "vendor\WebView2Loader.dll" (
    copy /y "vendor\WebView2Loader.dll" "release\WebView2Loader.dll" >nul
  ) else (
    echo WARNING: vendor\WebView2Loader.dll not found.
    echo Get it from Microsoft.Web.WebView2 NuGet package: build\native\x64\WebView2Loader.dll
  )
)

echo [4/4] Packing zip...
node pack.js
if errorlevel 1 goto fail

echo.
echo Done. Output is in the release folder.
exit /b 0

:fail
echo.
echo BUILD FAILED.
exit /b 1
