@echo off
setlocal EnableDelayedExpansion
rem Build helper: locates the MSVC toolchain (any VS 2022 edition / install)
rem and builds this crate in release mode. Portable: no user names, no repo paths.
cd /d "%~dp0"

rem Use this user's cargo if it isn't already on PATH.
if not defined CARGO set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
where cargo >nul 2>&1
if errorlevel 1 for /d %%U in ("%SystemDrive%\Users\*") do if exist "%%~fU\.cargo\bin\cargo.exe" set "PATH=%%~fU\.cargo\bin;%PATH%"

set "VCVARS="

rem --- 1) Preferred: vswhere (covers custom install locations/editions) ---
set "VSWHERE=C:\Program Files (x86)\Microsoft Visual Studio\Installer\vswhere.exe"
if not exist "%VSWHERE%" if defined ProgramFiles set "VSWHERE=%ProgramFiles%\Microsoft Visual Studio\Installer\vswhere.exe"
if exist "%VSWHERE%" (
    for /f "usebackq delims=" %%i in (`"%VSWHERE%" -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath`) do set "VSROOT=%%i"
)
if defined VSROOT if exist "!VSROOT!\VC\Auxiliary\Build\vcvars64.bat" set "VCVARS=!VSROOT!\VC\Auxiliary\Build\vcvars64.bat"

rem --- 2) Fallback: scan standard locations of every 2022 edition ---
if not defined VCVARS for %%P in ("C:\Program Files (x86)" "C:\Program Files") do for %%E in ("BuildTools" "Community" "Professional" "Enterprise") do (
    if not defined VCVARS if exist "%%~P\Microsoft Visual Studio\2022\%%~E\VC\Auxiliary\Build\vcvars64.bat" set "VCVARS=%%~P\Microsoft Visual Studio\2022\%%~E\VC\Auxiliary\Build\vcvars64.bat"
)

if not defined VCVARS (
    echo Could not find the MSVC toolchain. Install "Desktop development with C++" -^>
    echo   Visual Studio 2022 Build Tools: https://visualstudio.microsoft.com/visual-cpp-build-tools/ >&2
    exit /b 1
)

call "!VCVARS!" >nul 2>&1
if errorlevel 1 (
    echo vcvars64.bat failed: "!VCVARS!" >&2
    exit /b 1
)
where cargo >nul 2>&1
if errorlevel 1 (
    echo cargo not found on PATH - install Rust via https://rustup.rs >&2
    exit /b 1
)
cargo build --release %*
