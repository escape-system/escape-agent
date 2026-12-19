$ErrorActionPreference = "Stop"

# Builds the Escape Agent web app and installs it at web/dist.
# Source lives in ui/app (decoupled from upstream opencode).

$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$root = Split-Path -Parent $here
$upstream = if ($env:ESCAPE_UI_DIR) { $env:ESCAPE_UI_DIR } else { Join-Path $root "ui/app" }

if (-not (Get-Command bun -ErrorAction SilentlyContinue)) {
    Write-Error "bun is required to build the web app (docs/13-ui.md)"
    exit 1
}

if (-not (Test-Path (Join-Path $upstream "packages/app/package.json"))) {
    Write-Error "app workspace not found at $upstream/packages/app; set ESCAPE_UI_DIR or restore ui/app"
    exit 1
}

if (-not (Test-Path (Join-Path $upstream "bun.lock"))) {
    Write-Error "bun.lock not found at $upstream/bun.lock; the web app workspace must be installed from a committed lockfile"
    exit 1
}

Write-Host "building web app from $upstream"
Push-Location $upstream
try {
    bun install --frozen-lockfile --ignore-scripts
    if ($LASTEXITCODE -ne 0) { throw "bun install failed (exit $LASTEXITCODE)" }
    bun run --filter "@escape/app" build
    if ($LASTEXITCODE -ne 0) { throw "vite build failed (exit $LASTEXITCODE)" }
}
finally {
    Pop-Location
}

$appDist = Join-Path $upstream "packages/app/dist"
if (-not (Test-Path $appDist)) {
    Write-Error "build produced no output at $appDist"
    exit 1
}

$dist = Join-Path $root "web/dist"
if (Test-Path $dist) { Remove-Item -Recurse -Force $dist }
New-Item -ItemType Directory -Force -Path $dist | Out-Null
Copy-Item -Path (Join-Path $appDist "*") -Destination $dist -Recurse -Force

# ghostty-web's terminal renderer loads `ghostty-vt.wasm` at runtime from the
# document root (`/ghostty-vt.wasm`); the app build does not copy it into dist.
$wasm = Get-ChildItem -Path (Join-Path $upstream "node_modules") -Recurse -Filter "ghostty-vt.wasm" -File -ErrorAction SilentlyContinue |
    Select-Object -First 1
if (-not $wasm) {
    Write-Error "ghostty-vt.wasm not found under $upstream/node_modules; terminal will not work"
    exit 1
}
Copy-Item -Path $wasm.FullName -Destination (Join-Path $dist "ghostty-vt.wasm") -Force
Write-Host "shipped terminal WASM: ghostty-vt.wasm ($((Get-Item (Join-Path $dist 'ghostty-vt.wasm')).Length) bytes)"

bun (Join-Path $root "ui/verify-dist.mjs")
if ($LASTEXITCODE -ne 0) { throw "dist verification failed (exit $LASTEXITCODE)" }

node (Join-Path $root "ui/perf/check-dist-budget.mjs") --dist $dist
if ($LASTEXITCODE -ne 0) { throw "bundle budget check failed (exit $LASTEXITCODE)" }

Write-Host "web app written to $dist"
