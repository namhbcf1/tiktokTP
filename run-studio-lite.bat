@echo off
setlocal
cd /d "%~dp0"
if exist "%~dp0tiktokTP.exe" (
    start "" "%~dp0tiktokTP.exe"
) else if exist "%~dp0target\release\tiktokTP.exe" (
    start "" "%~dp0target\release\tiktokTP.exe"
) else (
    echo Khong tim thay tiktokTP.exe. Hay build hoac chay Chay-tiktokTP.bat o thu muc cha.
    pause
)
