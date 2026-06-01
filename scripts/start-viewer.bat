@echo off
:: Start the 06-3D-Nav web viewer locally (Windows).
::
:: Verifies dependencies, serves crates\viz\web\ over HTTP, and opens
:: the page in your default browser.
::
::   Required:   one static HTTP server (python or npx)
::   Suggested:  cargo (to build new bakes via `nav` CLI)
::
:: Port override:    set NAV_VIEWER_PORT=9000 && start-viewer.bat
:: No-build mode:    set NAV_VIEWER_SKIP_BUILD=1 && start-viewer.bat
:: Skip browser:     set NAV_VIEWER_NO_OPEN=1 && start-viewer.bat

setlocal enabledelayedexpansion

set "SCRIPT_DIR=%~dp0"
:: Strip trailing backslash
if "%SCRIPT_DIR:~-1%"=="\" set "SCRIPT_DIR=%SCRIPT_DIR:~0,-1%"
set "REPO_ROOT=%SCRIPT_DIR%\.."
set "WEB_DIR=%REPO_ROOT%\crates\viz\web"
if "%NAV_VIEWER_PORT%"=="" set "NAV_VIEWER_PORT=8067"

echo [viewer] 06-3D-Nav -- dependency check

:: -- 0a. Verify install-deps has run --------------------------------
where python >nul 2>nul
if %errorlevel%==0 goto py_ok
where py >nul 2>nul
if %errorlevel%==0 goto py_ok
where npx >nul 2>nul
if %errorlevel%==0 goto py_ok
echo [viewer] ERROR: no static HTTP server available.
echo          run scripts\install-deps.bat first, then re-run this script.
exit /b 1
:py_ok

:: -- 0b. Resolve NAV_DATA_DIR via env, config, or GUI picker --------
set "CFG_DIR=%USERPROFILE%\.06-3d-nav"
set "CFG_FILE=%CFG_DIR%\config"

if "%NAV_DATA_DIR%"=="" if exist "%CFG_FILE%" (
    for /f "tokens=2 delims==" %%v in ('findstr /b "NAV_DATA_DIR=" "%CFG_FILE%"') do set "NAV_DATA_DIR=%%v"
)

if not "%NAV_DATA_DIR%"=="" if exist "%NAV_DATA_DIR%\." goto have_data_dir

echo          data dir  --  not set; opening folder picker...

:: PowerShell folder browser dialog
for /f "delims=" %%p in ('powershell -NoProfile -Command ^
    "Add-Type -AssemblyName System.Windows.Forms; ^
     $f = New-Object System.Windows.Forms.FolderBrowserDialog; ^
     $f.Description = '06-3D-Nav: select WoW TBC Data folder (containing common.MPQ, expansion.MPQ, patch.MPQ)'; ^
     $f.ShowNewFolderButton = $false; ^
     if ($f.ShowDialog() -eq 'OK') { $f.SelectedPath } else { '' }" ') do (
    set "PICKED=%%p"
)

if "%PICKED%"=="" (
    echo          no folder picked.
    echo          set it later with: scripts\set-data-dir.bat C:\path\to\Data
    echo          or run with: set NAV_DATA_DIR=C:\path\to\Data ^&^& %~nx0
    goto skip_data_save
)

if not exist "%PICKED%\." (
    echo          ERROR: %PICKED% is not a directory
    goto skip_data_save
)

set "NAV_DATA_DIR=%PICKED%"
if not exist "%CFG_DIR%" mkdir "%CFG_DIR%"
(
    echo # 06-3D-Nav configuration.
    echo NAV_DATA_DIR=%NAV_DATA_DIR%
) > "%CFG_FILE%"
echo          data dir  OK  %NAV_DATA_DIR%  ^(saved to %CFG_FILE%^)
goto skip_data_save

:have_data_dir
echo          data dir  OK  %NAV_DATA_DIR%

:skip_data_save

:: -- 1. Web dir presence --------------------------------------------
if not exist "%WEB_DIR%\viewer.html" (
    echo [viewer] ERROR: missing %WEB_DIR%
    echo          did you extract the project correctly?
    exit /b 1
)
echo          web dir   OK  %WEB_DIR%

:: -- 2. Pick a static HTTP server -----------------------------------
set "SERVER_OK=0"
where python >nul 2>nul
if %errorlevel%==0 (
    for /f "tokens=2" %%v in ('python --version 2^>^&1') do set "PYVER=%%v"
    echo          python    OK  v!PYVER!
    set "SERVER_KIND=python"
    set "SERVER_OK=1"
    goto have_server
)
where py >nul 2>nul
if %errorlevel%==0 (
    echo          py        OK  (Windows Python launcher)
    set "SERVER_KIND=py"
    set "SERVER_OK=1"
    goto have_server
)
where npx >nul 2>nul
if %errorlevel%==0 (
    echo          npx       OK  (will run http-server)
    set "SERVER_KIND=npx"
    set "SERVER_OK=1"
    goto have_server
)
echo          ERROR: no HTTP server found.
echo.
echo   Install one of:
echo     - Python 3       https://www.python.org/downloads/
echo     - Node.js (npx)  https://nodejs.org
echo.
echo   Or serve %WEB_DIR%\viewer.html via any other static host.
exit /b 1

:have_server

:: -- 3. Optional: cargo ---------------------------------------------
where cargo >nul 2>nul
if %errorlevel%==0 (
    for /f "tokens=2" %%v in ('cargo --version 2^>^&1') do set "CARGOVER=%%v"
    echo          cargo     OK  v!CARGOVER! (bakes available)
    if not "%NAV_VIEWER_SKIP_BUILD%"=="1" (
        if exist "%REPO_ROOT%\Cargo.toml" (
            echo          cargo check...
            pushd "%REPO_ROOT%"
            cargo check --workspace --quiet
            popd
        )
    )
) else (
    echo          cargo     --  (not found; viewer still runs, but you won't be able to bake new artifacts)
)

:: -- 4. Manifest check ----------------------------------------------
if exist "%WEB_DIR%\manifest.json" (
    for /f %%c in ('findstr /c:"\"id\":" "%WEB_DIR%\manifest.json" ^| find /c /v ""') do set "MAPCOUNT=%%c"
    echo          manifest  OK  (!MAPCOUNT! maps^)
) else (
    echo          manifest  --  no manifest.json in %WEB_DIR%
    echo                       copy manifest.example.json -^> manifest.json and edit paths
)

set "URL=http://localhost:%NAV_VIEWER_PORT%/viewer.html"
echo [viewer] starting on port %NAV_VIEWER_PORT%

pushd "%WEB_DIR%"
if "%NAV_VIEWER_NO_OPEN%"=="1" (
    set "OPEN_CMD=rem"
) else (
    set "OPEN_CMD=start """ "%URL%""
)

if "%SERVER_KIND%"=="python" (
    start "" cmd /c %OPEN_CMD% & python -m http.server %NAV_VIEWER_PORT% --bind 127.0.0.1
) else if "%SERVER_KIND%"=="py" (
    start "" cmd /c %OPEN_CMD% & py -3 -m http.server %NAV_VIEWER_PORT% --bind 127.0.0.1
) else (
    start "" cmd /c %OPEN_CMD% & npx --yes http-server -p %NAV_VIEWER_PORT% -c-1
)
popd

endlocal
