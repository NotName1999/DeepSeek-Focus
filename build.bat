@echo off
setlocal
pushd "%~dp0" || exit /b 1
set "interactive="
set "offline="
set "result=0"
if not "%~3"=="" goto usage
if /i "%~2"=="--offline" set "offline=-Offline"
if not "%~2"=="" if not defined offline goto usage
if /i "%~1"=="debug" goto debug
if /i "%~1"=="release" goto release
if /i "%~1"=="both" goto both
if not "%~1"=="" goto usage
set "interactive=1"
echo DeepSeek Focus - Windows x64
echo   1. Debug
echo   2. Release
echo   3. Debug + Release
echo   0. Exit
choice /c 1230 /n /m "Select: "
if errorlevel 4 goto done
if errorlevel 3 goto both
if errorlevel 2 goto release
if errorlevel 1 goto debug
goto done

:both
call :build Debug
if errorlevel 1 goto failed
:release
call :build Release
if errorlevel 1 goto failed
goto done
:debug
call :build Debug
if errorlevel 1 goto failed
goto done

:build
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0script\bundle-focus.ps1" -BuildOnly %1 %offline%
exit /b %errorlevel%

:usage
echo Usage: build.bat [debug^|release^|both] [--offline]
set "result=2"
goto done
:failed
echo Build failed. Check the errors above.
set "result=1"
:done
popd
if defined interactive pause
exit /b %result%
