#Requires -Version 5.1
<#
.SYNOPSIS
Read-only environment & runtime health doctor for yuncai-intel.
Never prints secret values or API keys.
#>
$Root = Split-Path -Parent $PSScriptRoot
Write-Host "=== 云说本地运行自检 (yuncai-intel) ===" -ForegroundColor Cyan

# 1. Disk check
Get-PSDrive -PSProvider FileSystem | Where-Object { $_.Name -in @('C', 'D') } | ForEach-Object {
    $free = [math]::Round($_.Free / 1GB, 1)
    $color = if ($free -lt 10) { 'Red' } elseif ($free -lt 20) { 'Yellow' } else { 'Green' }
    Write-Host ("  磁盘 {0}: 剩余 {1} GB" -f $_.Name, $free) -ForegroundColor $color
}

# 2. Docker & containers
$dockerVer = docker info --format "{{.ServerVersion}}" 2>$null
if ($LASTEXITCODE -eq 0 -and $dockerVer) {
    Write-Host "  Docker 引擎: 正常 (v$dockerVer)" -ForegroundColor Green
    $ps = docker ps --filter "name=yuncai-intel" --format "    - {{.Names}}: {{.Status}}" 2>$null
    if ($ps) { $ps | ForEach-Object { Write-Host $_ -ForegroundColor Gray } }
    else { Write-Host "  容器未启动，请运行 docker compose up -d" -ForegroundColor Yellow }
} else {
    Write-Host "  Docker 引擎: 未启动" -ForegroundColor Red
}

# 3. Gateway health
try {
    $h = Invoke-RestMethod -Uri 'http://127.0.0.1:8088/api/v1/health' -TimeoutSec 3
    Write-Host "  本地网关 (127.0.0.1:8088): 在线 (ok=$($h.ok))" -ForegroundColor Green
    Write-Host "    PG18=$($h.postgres_connected) | 写作模型=$($h.deepseek_configured) | 配图模型=$($h.muse2api_configured) | 禁群发=$($h.freepublish_blocked)" -ForegroundColor Gray
} catch {
    Write-Host "  本地网关 (127.0.0.1:8088): 未响应（运行 scripts\dev-up.ps1 启动）" -ForegroundColor Yellow
}

# 4. Frontend build check
$distIdx = Join-Path $Root 'web\dist\index.html'
if (Test-Path $distIdx) {
    Write-Host "  前端产物 (web/dist): 已构建" -ForegroundColor Green
} else {
    Write-Host "  前端产物 (web/dist): 缺失（请在 web 目录运行 npm run build）" -ForegroundColor Yellow
}
