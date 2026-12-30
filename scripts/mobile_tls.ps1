# mobile_tls.ps1 —— 为手机窄监听器生成自签证书（B5 / mobile.tls.mode=selfsigned）
#
# 为什么需要：手机浏览器只有在安全上下文（https 或 localhost）里才允许
#   MediaRecorder（录音）、crypto.subtle 等能力；纯 http://192.168.x.x 下录音会被拒。
# 本脚本只做一件事：在 .rsi/tls/ 生成一张带 SAN（局域网 IP + localhost）的自签证书，
#   并把指纹打印出来供手机首次访问时比对。
#
# 用法：  powershell -NoProfile -ExecutionPolicy Bypass -File scripts\mobile_tls.ps1
# 参数：  -LanIp 192.168.1.9   覆盖自动探测的局域网 IP
#         -Force              已存在也重新生成
#
# 注意：宿主当前不内置 TLS 终结（rustls 不是依赖）；本脚本产出证书与配置位，
#   真正的 https 监听由反向代理（caddy/nginx）或后续 B 期实现承接——
#   详见 outputs/1230-手机远端入口方案.md 的「TLS 边界」一节。

param(
  [string]$LanIp = "",
  [switch]$Force
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$tlsDir = Join-Path $root ".rsi\tls"
$cert = Join-Path $tlsDir "mobile-cert.pem"
$key = Join-Path $tlsDir "mobile-key.pem"

if (-not $LanIp) {
  try {
    $LanIp = (Get-NetIPAddress -AddressFamily IPv4 -PrefixOrigin Dhcp,Manual |
      Where-Object { $_.IPAddress -notlike "127.*" -and $_.IPAddress -notlike "169.254.*" } |
      Select-Object -First 1 -ExpandProperty IPAddress)
  } catch { $LanIp = "127.0.0.1" }
}
if (-not $LanIp) { $LanIp = "127.0.0.1" }

if ((Test-Path $cert) -and (Test-Path $key) -and -not $Force) {
  $fp = (Get-FileHash $cert -Algorithm SHA256).Hash
  Write-Output "TLS_CERT_EXISTS $cert"
  Write-Output "SAN_IP $LanIp"
  Write-Output "FINGERPRINT_SHA256 $fp"
  exit 0
}

New-Item -ItemType Directory -Force -Path $tlsDir | Out-Null

$openssl = Get-Command openssl -ErrorAction SilentlyContinue
if ($openssl) {
  $san = "subjectAltName=IP:$LanIp,IP:127.0.0.1,DNS:localhost"
  & openssl req -x509 -newkey rsa:2048 -nodes -keyout $key -out $cert -days 3650 `
    -subj "/CN=rsi-agent-mobile" -addext $san 2>$null
} else {
  # 无 openssl 时退回 Windows 证书库导出（DER → PEM）。
  $c = New-SelfSignedCertificate -DnsName "localhost" -FriendlyName "rsi-agent-mobile" `
    -CertStoreLocation "cert:\CurrentUser\My" -NotAfter (Get-Date).AddYears(10)
  $der = Join-Path $tlsDir "mobile-cert.der"
  Export-Certificate -Cert $c -FilePath $der | Out-Null
  $bytes = [IO.File]::ReadAllBytes($der)
  $b64 = [Convert]::ToBase64String($bytes, "InsertLineBreaks")
  Set-Content -Path $cert -Value "-----BEGIN CERTIFICATE-----`n$b64`n-----END CERTIFICATE-----" -Encoding ascii
  Write-Output "KEY_EXPORT_NOTE 私钥在 CurrentUser\My 证书库里（无 openssl 时无法导出 PEM 私钥）"
}

$fp = (Get-FileHash $cert -Algorithm SHA256).Hash
Write-Output "TLS_CERT_WRITTEN $cert"
Write-Output "TLS_KEY_WRITTEN $key"
Write-Output "SAN_IP $LanIp"
Write-Output "FINGERPRINT_SHA256 $fp"
Write-Output "NEXT 把 .rsi/mobile-config.json 的 tls_mode 置为 selfsigned（或桌面面板切换），反向代理指向 https://$LanIp:8725"
