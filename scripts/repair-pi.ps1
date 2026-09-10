param(
    [string]$KitRoot = "H:\BXAI",
    [ValidateSet("china", "global")]
    [string]$Network = "china",
    [switch]$ShutdownWhenDone
)

$ErrorActionPreference = "Stop"
$manifestPath = Join-Path $KitRoot "config\tool-manifest.json"
$node = Join-Path $KitRoot "apps\node\node.exe"
$npm = Join-Path $KitRoot "apps\node\npm.cmd"
$staging = Join-Path $env:TEMP "portable-ai-dev-kit\pi-local"
$destination = Join-Path $KitRoot "tools\pi"
$packageName = "@earendil-works/pi-coding-agent@0.80.7"
$required = Join-Path $staging "node_modules\@earendil-works\pi-coding-agent\dist\utils\child-process.js"
$entry = Join-Path $staging "node_modules\.bin\pi.cmd"
$registry = if ($Network -eq "china") { "https://registry.npmmirror.com/" } else { "https://registry.npmjs.org/" }

if (-not (Test-Path -LiteralPath $node) -or -not (Test-Path -LiteralPath $npm)) {
    throw "Portable Node/npm not found: $node"
}

if (-not (Test-Path -LiteralPath $manifestPath)) {
    throw "Missing config/tool-manifest.json: $manifestPath"
}

if (-not (Test-Path -LiteralPath $required) -or -not (Test-Path -LiteralPath $entry)) {
    if (Test-Path -LiteralPath $staging) {
        Remove-Item -LiteralPath $staging -Recurse -Force
    }
    New-Item -ItemType Directory -Path $staging -Force | Out-Null
    $cache = Join-Path $env:TEMP "portable-ai-dev-kit\npm-cache"
    New-Item -ItemType Directory -Path $cache -Force | Out-Null

    Write-Host "Installing $packageName in a local temporary directory ..." -ForegroundColor Cyan
    $env:NPM_CONFIG_CACHE = $cache
    & $npm install --prefix $staging $packageName --no-fund --no-audit --omit=optional --ignore-scripts --prefer-offline --fetch-retries 1 --fetch-timeout 30000 --fetch-retry-mintimeout 1000 --fetch-retry-maxtimeout 5000 --registry $registry
    if ($LASTEXITCODE -ne 0) {
        throw "npm install failed with exit code: $LASTEXITCODE"
    }
}

if (-not (Test-Path -LiteralPath $required) -or -not (Test-Path -LiteralPath $entry)) {
    throw "The local staging directory is missing a Pi file: $required"
}

Write-Host "Copying the complete Pi install to $destination ..." -ForegroundColor Cyan
New-Item -ItemType Directory -Path $destination -Force | Out-Null
robocopy $staging $destination /E /XJ /COPY:DAT /DCOPY:DAT /R:0 /W:0 /ETA /TEE
$robocopyCode = $LASTEXITCODE
if ($robocopyCode -ge 8) {
    throw "Copying Pi to the portable drive failed; robocopy exit code: $robocopyCode"
}

$targetRequired = Join-Path $destination "node_modules\@earendil-works\pi-coding-agent\dist\utils\child-process.js"
$targetEntry = Join-Path $destination "node_modules\.bin\pi.cmd"
if (-not (Test-Path -LiteralPath $targetRequired) -or -not (Test-Path -LiteralPath $targetEntry)) {
    throw "The copied install is still missing a Pi file: $targetRequired"
}

Write-Host "Verifying the Pi entry point ..." -ForegroundColor Cyan
& $targetEntry --version
if ($LASTEXITCODE -ne 0) {
    throw "Pi files were copied, but pi --version failed with exit code: $LASTEXITCODE"
}

Write-Host "Pi repair completed." -ForegroundColor Green
if ($ShutdownWhenDone) {
    shutdown.exe /s /f /t 0
}
