@echo off
rem Build helper: sets up the MSVC environment (VS 2022 BuildTools) then builds.
call "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat" >nul 2>&1
if errorlevel 1 (
    echo vcvars64.bat failed - is VS Build Tools 2022 installed? >&2
    exit /b 1
)
cd /d C:\git\vramViewer
set PATH=C:\Users\void\.cargo\bin;%PATH%
cargo build --release %*
