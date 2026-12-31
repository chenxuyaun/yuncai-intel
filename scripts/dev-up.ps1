#Requires -Version 5.1
<#
.SYNOPSIS
One-click local startup for yuncai-intel (Docker data plane + 4 Rust services).
Never prints API keys or .env secrets.
#>
param(
    [switch]$Build
)

$ErrorActionPreference = 'Stop'
$Root = Split-Path -Parent $PSScriptRoot
Set-Location $Root

Write-Host "[1/4] 检查 Docker 引擎..." -ForegroundColor Cyan
docker info --format "{{.ServerVersion}}" 2>$null | Out-Null
if ($LASTEXITCODE -ne 0) {
    Write-Host "Docker Desktop 未启动，请先打开 Docker Desktop 等待就绪后再运行本脚本。" -ForegroundColor Red
    exit 1
}

Write-Host "[2/4] 启动数据底座 (PG18 / NATS / SeaweedFS)..." -ForegroundColor Cyan
docker compose up -d | Out-Null
for ($i = 0; $i -lt 30; $i++) {
    docker exec yuncai-intel-pg18 pg_isready -U intel -d yuncai_intel 2>$null | Out-Null
    if ($LASTEXITCODE -eq 0) { break }
    Start-Sleep -Seconds 1
}
if ($LASTEXITCODE -ne 0) {
    Write-Host "PostgreSQL 18 在 30 秒内未就绪，请运行 scripts/doctor.ps1 排查。" -ForegroundColor Red
    exit 1
}

$Bins = @('intel-ingestor', 'intel-decomposer', 'intel-orchestrator', 'intel-gateway')
$NeedBuild = $Build.IsPresent
foreach ($b in $Bins) {
    if (-not (Test-Path (Join-Path $Root "target\debug\$b.exe"))) { $NeedBuild = $true }
}
if ($NeedBuild) {
    Write-Host "[3/4] 单线程安全编译 Rust 后端 (-j 1)..." -ForegroundColor Cyan
    cargo build -j 1 --bin intel-ingestor --bin intel-decomposer --bin intel-orchestrator --bin intel-gateway
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
} else {
    Write-Host "[3/4] 复用已编译的 4 个后端二进制（如需重编请加 -Build）..." -ForegroundColor Cyan
}

if (-not (Test-Path (Join-Path $Root 'web\dist\index.html'))) {
    Write-Host "检测到未构建前端，正在执行 web npm run build..." -ForegroundColor Yellow
    Push-Location (Join-Path $Root 'web')
    npm run build
    Pop-Location
}

# Load .env silently into child process environment (never echoed)
if (Test-Path (Join-Path $Root '.env')) {
    Get-Content (Join-Path $Root '.env') | Where-Object { $_ -and $_ -notmatch '^\s*#' -and $_ -match '=' } | ForEach-Object {
        $k, $v = $_ -split '=', 2
        [Environment]::SetEnvironmentVariable($k.Trim(), $v.Trim(), 'Process')
    }
}
[Environment]::SetEnvironmentVariable('NATS_MONITOR_URL', 'http://127.0.0.1:8222', 'Process')

Write-Host "[4/4] 启动 4 个本地后端服务..." -ForegroundColor Cyan
$LogDir = Join-Path $Root '.runlogs'
New-Item -ItemType Directory -Force -Path $LogDir | Out-Null
foreach ($b in $Bins) {
    $existing = Get-Process -Name $b -ErrorAction SilentlyContinue
    if ($existing) {
        Write-Host "  - $b 已在运行 (PID $($existing[0].Id))，跳过重复启动" -ForegroundColor DarkGray
        continue
    }
    $exe = Join-Path $Root "target\debug\$b.exe"
    Start-Process -FilePath $exe -WorkingDirectory $Root -WindowStyle Hidden `
        -RedirectStandardOutput (Join-Path $LogDir "$b.out.log") `
        -RedirectStandardError (Join-Path $LogDir "$b.err.log") | Out-Null
    Start-Sleep -Milliseconds 700
}

for ($i = 0; $i -lt 15; $i++) {
    try {
        $h = Invoke-RestMethod -Uri 'http://127.0.0.1:8088/api/v1/health' -TimeoutSec 2
        if ($h.ok) {
            Write-Host ""
            Write-Host "云说本地服务已就绪 -> http://127.0.0.1:8088" -ForegroundColor Green
            Write-Host "  PG18=$($h.postgres_connected) | 主力写作模型=$($h.deepseek_configured) | 配图模型=$($h.muse2api_configured) | 禁自动群发=$($h.freepublish_blocked)" -ForegroundColor Gray
            exit 0
        }
    } catch {}
    Start-Sleep -Seconds 1
}

Write-Host "网关在 15 秒内未响应，请查看 .runlogs\intel-gateway.err.log 或运行 scripts/doctor.ps1。" -ForegroundColor Yellow
exit 1
