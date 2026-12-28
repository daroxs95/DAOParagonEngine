@echo off
setlocal
pushd "%~dp0" || exit /b 1
if not exist ".\companion-host.exe" (
    echo Put this file next to companion-host.exe and paragon.exe in the dist folder.
    pause
    exit /b 1
)
".\companion-host.exe" --pair
set "result=%errorlevel%"
popd
exit /b %result%
