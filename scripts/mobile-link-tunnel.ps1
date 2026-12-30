# mobile-link-tunnel.ps1 —— 一键拉起 Cloudflare 隧道拿到 https 入口（B 期，非同 Wi-Fi 也能用）
#
# 为什么需要：宿主窄监听器不内置 TLS；手机在本机 Wi-Fi 外要访问且要能录音，
#   就需要一个 https 入口。宿主自己会拉 cloudflared（POST /api/mobile/tunnel/start），
#   从日志里抓到 *.trycloudflare.com 域名并写回 tunnel_hostname / host_allowlist。
#   本脚本只是那个接口的命令行包装，方便不用开面板时直接用。
#
# 前置： winget install Cloudflare.cloudflared
#       宿主（rsi-agent-host）已启动，桌面 API 可访问（默认 http://127.0.0.1:8720）
#
# 用法：  powershell -NoProfile -ExecutionPolicy Bypass -File scripts\mobile-link-tunnel.ps1
# 参数：  -HostApi http://127.0.0.1:8720   桌面 API 基址
#         -Stop                        改为停止隧道（POST /api/mobile/tunnel/stop）

param(
  [string]$HostApi = "http://127.0.0.1:8720",
  [switch]$Stop
)

$ErrorActionPreference = "Stop"
$base = $HostApi.TrimEnd('/')

function Invoke-Api([string]$method, [string]$path) {
  $uri = "$base$path"
  try {
    $r = Invoke-RestMethod -Method $method -Uri $uri -TimeoutSec 60 -ContentType "application/json" -Body "{}"
    return $r
  } catch {
    Write-Output "API_FAIL $method $uri :: $($_.Exception.Message)"
    Write-Output "提示： 先启动宿主（rsi-agent-host），并确认 -HostApi 指对了端口"
    exit 1
  }
}

if ($Stop) {
  $st = Invoke-Api "POST" "/api/mobile/tunnel/stop"
} else {
  $st = Invoke-Api "POST" "/api/mobile/tunnel/start"
}

$hostName = $st.tunnel_hostname
$running  = $st.tunnel_running
Write-Output "TUNNEL_RUNNING $running"
if ($hostName) {
  Write-Output "TUNNEL_HOST $hostName"
  Write-Output "OPEN_ON_PHONE https://$hostName/m  （地址里带 #token=<token>，从「设置 → 手机入口」复制完整链接）"
} else {
  Write-Output "TUNNEL_HOST (空)  可能原因：未装 cloudflared / 网络不通 / 30s 内没拿到域名"
  Write-Output "安装： winget install Cloudflare.cloudflared"
}
