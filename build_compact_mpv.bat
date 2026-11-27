@echo off
setlocal
if not defined MSYS2_ROOT set "MSYS2_ROOT=C:\msys64"
if not exist "%MSYS2_ROOT%\usr\bin\bash.exe" (
    echo Set MSYS2_ROOT to the MSYS2 installation directory.
    exit /b 1
)
set "PROFILE=d3d11"
set "OUTPUT=dist"
set "MSYSTEM=MINGW64"
if /i "%~1"=="opengl-lto" set "PROFILE=opengl-lto"
if /i "%~1"=="d3d11-lto" (
    set "PROFILE=d3d11-lto"
    set "MSYSTEM=CLANG64"
)
if /i "%~1"=="d3d11-lto-gcc" (
    set "PROFILE=d3d11-lto-gcc"
    set "OUTPUT=dist\d3d11-lto-gcc"
)
if not "%~1"=="" if /i not "%~1"=="%PROFILE%" goto usage
if not "%~2"=="" goto usage
if "%MPV_ENABLE_VVC%"=="1" set "OUTPUT=%OUTPUT%\vvc"
set "CHERE_INVOKING=1"
pushd "%~dp0" || exit /b 1
"%MSYS2_ROOT%\usr\bin\bash.exe" -lc "bash scripts/build_compact_mpv.sh %PROFILE%"
set "RESULT=%ERRORLEVEL%"
if not "%RESULT%"=="0" goto done
if not exist "%OUTPUT%\libmpv-2.dll" (
    echo Built DLL not found: %OUTPUT%\libmpv-2.dll
    set "RESULT=1"
    goto done
)
powershell -NoProfile -ExecutionPolicy Bypass -Command "Compress-Archive -LiteralPath '%OUTPUT%\libmpv-2.dll','libmpv\src\mpv\LICENSE.GPL','libmpv\src\mpv\Copyright' -DestinationPath '%OUTPUT%\libmpv-2.zip' -Force"
set "RESULT=%ERRORLEVEL%"

:done
popd
exit /b %RESULT%

:usage
echo Usage: %~nx0 [opengl-lto^|d3d11^|d3d11-lto^|d3d11-lto-gcc]
exit /b 2
