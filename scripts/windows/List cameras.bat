@echo off
setlocal
title NicoChess cameras
cd /d "%~dp0"

rem Shows the camera (number 0 unless you give another one) with its picture formats and controls.
set CAMERA=%~1
if "%CAMERA%"=="" set CAMERA=0

rem The report is also saved in the data folder (camera-report.txt), next to the calibration: send that file along with
rem the report of a camera that cannot be used.
set DATA=%LOCALAPPDATA%\NicoChess
if not exist "%DATA%" mkdir "%DATA%"

"%~dp0nicochess.exe" --probe --device %CAMERA% --calibration "%DATA%\calibration.json"

echo.
echo To look at another camera:  List cameras.bat 1
pause
