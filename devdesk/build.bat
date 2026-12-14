@echo off
setlocal

set "RUSTUP_HOME=D:\toolchain\rustup"
set "CARGO_HOME=D:\toolchain\cargo"
set "TMP=D:\toolchain\tmp"
set "TEMP=D:\toolchain\tmp"
set "PATH=D:\toolchain\cargo\bin;%PATH%"

cd /d "%~dp0"

echo [1/3] Building release...
cargo build --release
if errorlevel 1 goto fail

echo [2/3] Copying binary...
if not exist release mkdir release
copy /y "target\release\devdesk.exe" "release\devdesk.exe" >nul
if errorlevel 1 goto fail

echo [3/3] Packing zip...
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0pack.ps1"
if errorlevel 1 goto fail

echo.
echo Done. Output is in the release folder.
exit /b 0

:fail
echo.
echo BUILD FAILED.
exit /b 1
