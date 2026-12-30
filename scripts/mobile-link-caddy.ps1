# mobile-link-caddy.ps1 —— 打印（并可选写入）手机入口的 Caddy 反代配置（B5 自签 https）
#
# 为什么需要：手机浏览器只在安全上下文（https / localhost）里允许 MediaRecorder 录音。
#   宿主本身不做 TLS 终结（rustls 不是依赖），所以 https 由 Caddy 顶着：
#     https://<lan_ip>:8443  →  http://127.0.0.1:8725
#
# 前置：先跑 scripts\mobile_tls.ps1 生成 .rsi\tls\mobile-cert.pem / mobile-key.pem
#
# 用法：  powershell -NoProfile -ExecutionPolicy Bypass -File scripts\mobile-link-caddy.ps1
# 参数：  -LanIp 192.168.1.9   覆盖自动探测的局域网 IP
#         -Port 8725          手机窄监听器端口（默认 8725）
#         -HttpsPort 8443     Caddy 监听端口
#         -Write              真的追加写进 Caddyfile（默认只打印到屏幕）

param(
  [string]$LanIp = "",
  [int]$Port = 8725,
  [int]$HttpsPort = 8443,
  [switch]$Write
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$cert = Join-Path $root ".rsi\tls\mobile-cert.pem"
$key  = Join-Path $root ".rsi\tls\mobile-key.pem"

if (-not $LanIp) {
  try {
    $LanIp = (Get-NetIPAddress -AddressFamily IPv4 -PrefixOrigin Dhcp,Manual |
      Where-Object { $_.IPAddress -notlike "127.*" -and $_.IPAddress -notlike "169.254.*" } |
      Select-Object -First 1 -ExpandProperty IPAddress)
  } catch { $LanIp = "127.0.0.1" }
}
if (-not $LanIp) { $LanIp = "127.0.0.1" }

if (-not (Test-Path $cert) -or -not (Test-Path $key)) {
  Write-Output "CERT_MISSING 先跑： powershell -NoProfile -ExecutionPolicy Bypass -File scripts\mobile_tls.ps1"
  exit 1
}

$fp = (Get-FileHash $cert -Algorithm SHA256).Hash
$block = @"
# ── rsi-agent 手机入口（由 scripts\mobile-link-caddy.ps1 生成）──────────────
# 手机访问： https://${LanIp}:${HttpsPort}/m#token=<token>
# 反代目标： http://127.0.0.1:${Port}   （宿主窄监听器，只认白名单 Host）
https://${LanIp}:${HttpsPort} {
	tls "$($cert.Replace('\','/'))" "$($key.Replace('\','/'))"
	reverse_proxy 127.0.0.1:${Port} {
		header_up Host {upstream_hostport}
	}
}
"@

Write-Output "CERT_FINGERPRINT_SHA256 $fp"
Write-Output "HTTPS_URL https://${LanIp}:${HttpsPort}/m"
Write-Output "----- CADDYFILE BLOCK -----"
Write-Output $block
Write-Output "---------------------------"

if ($Write) {
  $caddyfile = Join-Path $root "Caddyfile"
  if (-not (Test-Path $caddyfile)) { Set-Content -Path $caddyfile -Value "" -Encoding utf8 }
  Add-Content -Path $caddyfile -Value $block -Encoding utf8
  Write-Output "WROTE $caddyfile（重复执行会追加重复块，请自行去重）"
  Write-Output "启动： caddy run --config `"$caddyfile`""
} else {
  Write-Output "未写入（加 -Write 才追加到 Caddyfile）"
}
Write-Output "提示： 手机首次访问会告警自签证书，比对上面的指纹后继续；Host 若被改写请把域名加进「设置 → 手机入口 → host_allowlist」"
